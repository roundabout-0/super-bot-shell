use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use deadpool_redis::{Config as RedisConfig, Pool as RedisPool, Runtime};
use rusqlite::Connection;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tokio::sync::{mpsc, oneshot};

use super::config::ShellConfig;

#[derive(Debug)]
pub enum StorageError {
    Postgres(sqlx::Error),
    RedisConfig(deadpool_redis::CreatePoolError),
    Sqlite(rusqlite::Error),
    SqliteTaskPanicked(String),
    SqliteWorkerClosed,
    Io(std::io::Error),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Postgres(err) => write!(f, "postgres error: {err}"),
            Self::RedisConfig(err) => write!(f, "redis pool config error: {err}"),
            Self::Sqlite(err) => write!(f, "sqlite error: {err}"),
            Self::SqliteTaskPanicked(msg) => write!(f, "sqlite closure panicked: {msg}"),
            Self::SqliteWorkerClosed => write!(f, "sqlite worker thread is closed"),
            Self::Io(err) => write!(f, "storage I/O error: {err}"),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Postgres(err) => Some(err),
            Self::RedisConfig(err) => Some(err),
            Self::Sqlite(err) => Some(err),
            Self::Io(err) => Some(err),
            Self::SqliteWorkerClosed | Self::SqliteTaskPanicked(_) => None,
        }
    }
}

impl From<sqlx::Error> for StorageError {
    fn from(value: sqlx::Error) -> Self {
        Self::Postgres(value)
    }
}

impl From<deadpool_redis::CreatePoolError> for StorageError {
    fn from(value: deadpool_redis::CreatePoolError) -> Self {
        Self::RedisConfig(value)
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}

impl From<std::io::Error> for StorageError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

type SqliteJob = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

const SQLITE_QUEUE_CAPACITY: usize = 1024;
const STORAGE_CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Async-safe handle to a single dedicated WAL-mode SQLite worker thread.
/// Eliminates Tokio runtime blocking and SQLITE_BUSY write contention.
#[derive(Clone)]
pub struct SqliteClient {
    tx: mpsc::Sender<SqliteJob>,
}

impl SqliteClient {
    fn start(path: &Path, thread_name: String) -> Result<Self, StorageError> {
        ensure_parent_dir(path)?;

        let conn = Connection::open(path)?;
        // Set busy_timeout BEFORE journal_mode = WAL, which requires an exclusive lock.
        conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            tracing::warn!(
                path = %path.display(),
                journal_mode = %mode,
                "SQLite did not enter WAL mode"
            );
        }
        conn.execute_batch(
            "
                    PRAGMA synchronous = NORMAL;
                    PRAGMA foreign_keys = ON;
                    ",
        )?;

        let (tx, mut rx) = mpsc::channel::<SqliteJob>(SQLITE_QUEUE_CAPACITY);

        std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let mut conn = conn;
                while let Some(job) = rx.blocking_recv() {
                    job(&mut conn);
                }
                tracing::debug!("SQLite worker thread shut down cleanly");
            })?;

        Ok(Self { tx })
    }

    /// Runs a synchronous SQLite closure off the Tokio async runtime.
    /// Any uncommitted transaction left open when the closure returns or panics is rolled back
    /// automatically. Closures should avoid mutating session-level PRAGMAs or `ATTACH` state.
    pub async fn call<F, R>(&self, f: F) -> Result<R, StorageError>
    where
        F: FnOnce(&mut Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        let job: SqliteJob = Box::new(move |conn| {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(conn))) {
                Ok(Ok(val)) => {
                    rollback_if_open(conn, "closure returned Ok with open transaction");
                    Ok(val)
                }
                Ok(Err(err)) => {
                    rollback_if_open(conn, "closure returned Err with open transaction");
                    Err(StorageError::Sqlite(err))
                }
                Err(payload) => {
                    let msg = panic_payload_message(payload.as_ref());
                    tracing::error!(
                        panic = %msg,
                        "SQLite closure panicked"
                    );
                    rollback_if_open(conn, "closure panicked");
                    Err(StorageError::SqliteTaskPanicked(msg))
                }
            };
            let _ = reply_tx.send(res);
        });

        self.tx
            .send(job)
            .await
            .map_err(|_| StorageError::SqliteWorkerClosed)?;

        reply_rx
            .await
            .map_err(|_| StorageError::SqliteWorkerClosed)?
    }

    /// Flushes WAL transactions into the main database file cleanly before process exit.
    /// Logs a warning if another connection held a lock (`busy != 0`).
    pub async fn flush(&self) -> Result<(), StorageError> {
        let (busy, log_frames, checkpointed) = self
            .call(|conn| {
                conn.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
            })
            .await?;

        if busy != 0 {
            tracing::warn!(
                busy,
                log_frames,
                checkpointed,
                "SQLite WAL checkpoint could not truncate because another connection held a lock"
            );
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct StoragePools {
    pub pg: Option<PgPool>,
    pub pg_named: HashMap<String, PgPool>,
    pub redis: Option<RedisPool>,
    pub redis_named: HashMap<String, RedisPool>,
    pub sqlite: SqliteClient,
    pub sqlite_named: HashMap<String, SqliteClient>,
    unique_sqlite_workers: Vec<(String, SqliteClient)>,
}

impl StoragePools {
    pub async fn init(config: &ShellConfig) -> Result<Self, StorageError> {
        // 1. Default & named PostgreSQL pools
        let pg = match &config.database_url {
            Some(url) => {
                let pool = PgPoolOptions::new()
                    .max_connections(config.pg_max_connections)
                    .connect(url)
                    .await?;
                tracing::info!(
                    max_connections = config.pg_max_connections,
                    "PostgreSQL pool connected"
                );
                Some(pool)
            }
            None => {
                tracing::warn!("DATABASE_URL not set; default PostgreSQL pool disabled");
                None
            }
        };

        let mut pg_named = HashMap::with_capacity(config.extra_pg.len());
        for (name, (url, max_conns)) in &config.extra_pg {
            let pool = PgPoolOptions::new()
                .max_connections(*max_conns)
                .connect(url)
                .await?;
            tracing::info!(
                name = %name,
                max_connections = *max_conns,
                "Named PostgreSQL pool connected"
            );
            pg_named.insert(name.clone(), pool);
        }

        // 2. Default & named Redis pools
        let redis = match &config.redis_url {
            Some(url) => {
                let cfg = RedisConfig::from_url(url);
                let pool = cfg.create_pool(Some(Runtime::Tokio1))?;
                tracing::info!("Redis pool initialized");
                Some(pool)
            }
            None => {
                tracing::warn!("REDIS_URL not set; default Redis pool disabled");
                None
            }
        };

        let mut redis_named = HashMap::with_capacity(config.extra_redis.len());
        for (name, url) in &config.extra_redis {
            let cfg = RedisConfig::from_url(url);
            let pool = cfg.create_pool(Some(Runtime::Tokio1))?;
            tracing::info!(name = %name, "Named Redis pool initialized");
            redis_named.insert(name.clone(), pool);
        }

        // 3. Default & named SQLite WAL workers (deduplicated by canonical path)
        let mut opened_by_path: HashMap<PathBuf, SqliteClient> = HashMap::new();
        let mut unique_sqlite_workers: Vec<(String, SqliteClient)> = Vec::new();

        ensure_parent_dir(&config.sqlite_path)?;
        let default_key = canonical_sqlite_key(&config.sqlite_path);
        let sqlite = SqliteClient::start(&config.sqlite_path, "sqlite-worker-default".into())?;
        opened_by_path.insert(default_key, sqlite.clone());
        unique_sqlite_workers.push(("default".to_owned(), sqlite.clone()));
        tracing::info!(path = %config.sqlite_path.display(), "SQLite WAL worker initialized");

        let mut sqlite_named = HashMap::with_capacity(config.extra_sqlite.len());
        for (name, path) in &config.extra_sqlite {
            ensure_parent_dir(path)?;
            let key = canonical_sqlite_key(path);
            let client = if let Some(existing) = opened_by_path.get(&key) {
                tracing::info!(
                    name = %name,
                    path = %path.display(),
                    "Reusing existing SQLite WAL worker for shared path"
                );
                existing.clone()
            } else {
                let thread_name = format!("sqlite-worker-{name}");
                let created = SqliteClient::start(path, thread_name)?;
                opened_by_path.insert(key, created.clone());
                unique_sqlite_workers.push((name.clone(), created.clone()));
                tracing::info!(name = %name, path = %path.display(), "Named SQLite WAL worker initialized");
                created
            };
            sqlite_named.insert(name.clone(), client);
        }

        Ok(Self {
            pg,
            pg_named,
            redis,
            redis_named,
            sqlite,
            sqlite_named,
            unique_sqlite_workers,
        })
    }

    #[allow(dead_code)]
    pub fn pg_named(&self, name: &str) -> Option<&PgPool> {
        let key = name.trim().to_ascii_lowercase();
        if key == "default" {
            return self.pg.as_ref();
        }
        self.pg_named.get(&key)
    }

    #[allow(dead_code)]
    pub fn redis_named(&self, name: &str) -> Option<&RedisPool> {
        let key = name.trim().to_ascii_lowercase();
        if key == "default" {
            return self.redis.as_ref();
        }
        self.redis_named.get(&key)
    }

    #[allow(dead_code)]
    pub fn sqlite_named(&self, name: &str) -> Option<&SqliteClient> {
        let key = name.trim().to_ascii_lowercase();
        if key == "default" {
            return Some(&self.sqlite);
        }
        self.sqlite_named.get(&key)
    }

    pub async fn close(&self) {
        for (name, worker) in &self.unique_sqlite_workers {
            match tokio::time::timeout(STORAGE_CLOSE_TIMEOUT, worker.flush()).await {
                Ok(Ok(())) => tracing::info!(name = %name, "SQLite WAL flushed cleanly"),
                Ok(Err(err)) => {
                    tracing::warn!(name = %name, error = %err, "Failed to checkpoint SQLite WAL on shutdown");
                }
                Err(_) => {
                    tracing::warn!(
                        name = %name,
                        timeout_secs = STORAGE_CLOSE_TIMEOUT.as_secs(),
                        "Timed out checkpointing SQLite WAL on shutdown"
                    );
                }
            }
        }

        if let Some(pg) = &self.pg {
            if tokio::time::timeout(STORAGE_CLOSE_TIMEOUT, pg.close())
                .await
                .is_err()
            {
                tracing::warn!(
                    timeout_secs = STORAGE_CLOSE_TIMEOUT.as_secs(),
                    "Timed out closing default PostgreSQL pool on shutdown"
                );
            } else {
                tracing::info!("Default PostgreSQL pool closed");
            }
        }

        for (name, pool) in &self.pg_named {
            if tokio::time::timeout(STORAGE_CLOSE_TIMEOUT, pool.close())
                .await
                .is_err()
            {
                tracing::warn!(
                    name = %name,
                    timeout_secs = STORAGE_CLOSE_TIMEOUT.as_secs(),
                    "Timed out closing named PostgreSQL pool on shutdown"
                );
            } else {
                tracing::info!(name = %name, "Named PostgreSQL pool closed");
            }
        }

        if let Some(redis) = &self.redis {
            redis.close();
            tracing::info!("Default Redis pool closed");
        }

        for (name, pool) in &self.redis_named {
            pool.close();
            tracing::info!(name = %name, "Named Redis pool closed");
        }
    }
}

fn ensure_parent_dir(path: &Path) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

fn canonical_sqlite_key(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let Some(parent) = path.parent() {
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent_dir) {
            if let Some(file_name) = path.file_name() {
                #[cfg(windows)]
                let file_name = file_name.to_string_lossy().to_ascii_lowercase();
                return canon_parent.join(file_name);
            }
        }
    }
    path.to_path_buf()
}

fn rollback_if_open(conn: &Connection, reason: &str) {
    if !conn.is_autocommit() {
        tracing::error!(
            reason,
            "SQLite worker rolling back uncommitted transaction left open by closure"
        );
        if let Err(rb_err) = conn.execute_batch("ROLLBACK;") {
            tracing::error!(
                reason,
                error = %rb_err,
                "Failed rolling back uncommitted SQLite transaction"
            );
        }
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn unique_test_dir(prefix: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("{prefix}_{}_{nanos}_{n}", std::process::id()))
    }

    #[test]
    fn storage_error_exposes_source() {
        let err = StorageError::from(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ));
        assert!(err.source().is_some());
        assert!(StorageError::SqliteWorkerClosed.source().is_none());
    }

    #[test]
    fn canonical_sqlite_key_deduplicates_aliased_paths() {
        let base = unique_test_dir("super_bot_storage_key_test");
        let _guard = TempDirGuard(base.clone());
        let p1 = base.join("shared.db");
        let p2 = base.join("sub").join("..").join("shared.db");

        ensure_parent_dir(&p1).unwrap();
        let _ = std::fs::create_dir_all(base.join("sub"));

        assert_eq!(canonical_sqlite_key(&p1), canonical_sqlite_key(&p2));

        #[cfg(windows)]
        {
            let upper = base.join("SHARED.DB");
            assert_eq!(canonical_sqlite_key(&p1), canonical_sqlite_key(&upper));
        }
    }
    #[tokio::test]
    async fn sqlite_closure_panic_does_not_kill_worker_or_commit_tx() {
        let base = unique_test_dir("super_bot_sqlite_panic_test");
        let _guard = TempDirGuard(base.clone());
        let db_path = base.join("panic.db");
        let client = SqliteClient::start(&db_path, "sqlite-panic-test".into()).unwrap();

        client
            .call(|conn| conn.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY);"))
            .await
            .unwrap();

        let err = client
            .call(|conn| -> rusqlite::Result<()> {
                conn.execute_batch("BEGIN; INSERT INTO items (id) VALUES (1);")?;
                panic!("boom inside sqlite closure");
            })
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::SqliteTaskPanicked(ref m) if m.contains("boom")));

        // Worker must still be alive and the uncommitted row must be rolled back.
        let count: i64 = client
            .call(|conn| conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(count, 0);

        drop(client);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn storage_close_times_out_when_sqlite_worker_is_stalled() {
        let base = unique_test_dir("super_bot_sqlite_close_timeout_test");
        let _guard = TempDirGuard(base.clone());
        let db_path = base.join("stalled.db");
        let client = SqliteClient::start(&db_path, "sqlite-stalled-test".into()).unwrap();

        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (entered_tx, entered_rx) = oneshot::channel::<()>();
        let worker_client = client.clone();
        let blocker = tokio::spawn(async move {
            let _ = worker_client
                .call(move |_conn| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                    Ok(())
                })
                .await;
        });
        entered_rx.await.unwrap();

        let pools = StoragePools {
            pg: None,
            pg_named: HashMap::new(),
            redis: None,
            redis_named: HashMap::new(),
            sqlite: client.clone(),
            sqlite_named: HashMap::new(),
            unique_sqlite_workers: vec![("default".to_owned(), client.clone())],
        };

        let start = std::time::Instant::now();
        pools.close().await;
        let elapsed = start.elapsed();

        assert!(elapsed >= STORAGE_CLOSE_TIMEOUT - Duration::from_millis(100));
        assert!(elapsed < STORAGE_CLOSE_TIMEOUT + Duration::from_secs(2));

        let _ = release_tx.send(());
        let _ = blocker.await;
        drop(client);
        drop(pools);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn sqlite_left_open_transaction_on_normal_return_is_rolled_back() {
        let base = unique_test_dir("super_bot_sqlite_tx_leak_test");
        let _guard = TempDirGuard(base.clone());
        let db_path = base.join("tx_leak.db");
        let client = SqliteClient::start(&db_path, "sqlite-tx-leak-test".into()).unwrap();

        client
            .call(|conn| conn.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY);"))
            .await
            .unwrap();

        // Simulate a buggy closure that leaves a raw BEGIN transaction open on Ok(()).
        client
            .call(|conn| conn.execute_batch("BEGIN; INSERT INTO items (id) VALUES (42);"))
            .await
            .unwrap();

        let (autocommit, count): (bool, i64) = client
            .call(|conn| {
                let c: i64 = conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))?;
                Ok((conn.is_autocommit(), c))
            })
            .await
            .unwrap();

        assert!(autocommit);
        assert_eq!(count, 0);

        drop(client);
        let _ = std::fs::remove_dir_all(&base);
    }
}
