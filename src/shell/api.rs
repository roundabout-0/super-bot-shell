use std::fmt;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

use super::config::ShellConfig;
use super::context::ShellHandle;
use super::notices::ShellNotice;
use super::registry::ModuleSummary;

#[derive(Debug)]
pub enum ApiError {
    Bind(std::io::Error),
    MissingSecret,
    InvalidSecret,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bind(err) => write!(f, "failed to bind API server: {err}"),
            Self::MissingSecret => write!(f, "API_SECRET is missing while API_ENABLED=true"),
            Self::InvalidSecret => write!(
                f,
                "API_SECRET must be non-empty and must not contain whitespace or control characters"
            ),
        }
    }
}

impl std::error::Error for ApiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bind(err) => Some(err),
            Self::MissingSecret | Self::InvalidSecret => None,
        }
    }
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

#[derive(Serialize)]
struct ModulesResponse {
    modules: Vec<ModuleSummary>,
}

#[derive(Serialize)]
struct NoticesResponse {
    notices: Vec<ShellNotice>,
}

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
}

pub async fn start_api_server(
    config: &ShellConfig,
    shell: ShellHandle,
    module_routes: Vec<(&'static str, Router)>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<Option<JoinHandle<()>>, ApiError> {
    if !config.api_enabled {
        tracing::info!("HTTP API gateway disabled (API_ENABLED=false)");
        return Ok(None);
    }

    let secret = config
        .api_secret
        .as_deref()
        .ok_or(ApiError::MissingSecret)?;

    if secret.is_empty()
        || secret
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(ApiError::InvalidSecret);
    }

    if !config.api_bind.ip().is_loopback() {
        tracing::warn!(
            addr = %config.api_bind,
            "API_BIND is non-loopback; ensure TLS, rate limiting, and firewalling sit in front of this server"
        );
    }
    if secret.len() < 32 || secret.starts_with("replace_with_") {
        tracing::warn!(
            "API_SECRET appears short or like a placeholder; generate a 64-char random hex secret"
        );
    }

    let expected_secret: Arc<str> = Arc::from(secret);
    let app = build_router(shell, module_routes, expected_secret, &config.cors_origins);

    let listener = TcpListener::bind(config.api_bind)
        .await
        .map_err(ApiError::Bind)?;

    tracing::info!(addr = %config.api_bind, base_path = "/api/v1", "Dashboard API server listening");

    let handle = tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async move {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
            tracing::info!("Dashboard API server shutting down");
        });

        if let Err(err) = server.await {
            tracing::error!(error = %err, "Dashboard API server exited with error");
        }
    });

    Ok(Some(handle))
}

fn build_router(
    shell: ShellHandle,
    module_routes: Vec<(&'static str, Router)>,
    expected_secret: Arc<str>,
    cors_origins: &[String],
) -> Router {
    let mut protected = Router::new()
        .route("/modules", get(list_modules))
        .route("/notices", get(list_notices))
        .with_state(shell);

    for (module_id, router) in module_routes {
        let mount_path = format!("/{module_id}");
        tracing::info!(prefix = %format!("/api/v1{mount_path}"), "Mounted module API routes");
        protected = protected.nest(&mount_path, router);
    }

    let protected = protected.layer(middleware::from_fn_with_state(
        expected_secret,
        require_bearer_auth,
    ));

    let v1 = Router::new()
        .route("/health", get(health_check))
        .merge(protected);

    let mut app = Router::new()
        .nest("/api/v1", v1)
        .layer(middleware::from_fn(add_security_headers))
        .layer(TraceLayer::new_for_http());

    if let Some(cors) = build_cors_layer(cors_origins) {
        app = app.layer(cors);
    }

    app
}

async fn add_security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn health_check() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

async fn list_modules(State(shell): State<ShellHandle>) -> Json<ModulesResponse> {
    Json(ModulesResponse {
        modules: shell.modules().to_vec(),
    })
}

async fn list_notices(State(shell): State<ShellHandle>) -> Json<NoticesResponse> {
    Json(NoticesResponse {
        notices: shell.notices(),
    })
}

async fn require_bearer_auth(
    State(expected): State<Arc<str>>,
    req: Request,
    next: Next,
) -> Response {
    let mut auth_headers = req.headers().get_all(header::AUTHORIZATION).iter();
    let authorized = match (auth_headers.next(), auth_headers.next()) {
        (Some(val), None) => val
            .to_str()
            .ok()
            .and_then(|raw| raw.strip_prefix("Bearer "))
            .filter(|tok| !tok.is_empty() && !tok.bytes().any(|b| b.is_ascii_whitespace()))
            .is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes())),
        _ => false,
    };

    if authorized {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(ErrorBody {
                error: "unauthorized",
            }),
        )
            .into_response()
    }
}

fn constant_time_eq(candidate: &[u8], expected: &[u8]) -> bool {
    let mut diff = usize::from(candidate.len() != expected.len());
    if !expected.is_empty() {
        for (i, &byte) in candidate.iter().enumerate() {
            let exp = expected[i % expected.len()];
            diff |= usize::from(byte ^ exp);
        }
    }
    std::hint::black_box(diff) == 0
}

fn build_cors_layer(origins: &[String]) -> Option<CorsLayer> {
    if origins.is_empty() {
        return None;
    }

    let base = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            HeaderName::from_static("x-admin-id"),
        ]);

    if origins.iter().any(|o| o.eq_ignore_ascii_case("null")) {
        tracing::warn!("CORS_ORIGINS contains 'null' origin — avoid in production");
    }

    if origins.iter().any(|o| o == "*") {
        if origins.len() > 1 {
            tracing::warn!(
                "CORS_ORIGINS contains '*' alongside explicit origins; '*' takes precedence"
            );
        }
        return Some(base.allow_origin(Any));
    }

    let parsed: Vec<HeaderValue> = origins
        .iter()
        .filter_map(|o| match o.parse::<HeaderValue>() {
            Ok(val) => Some(val),
            Err(err) => {
                tracing::warn!(origin = %o, error = %err, "Ignoring invalid CORS_ORIGINS entry");
                None
            }
        })
        .collect();

    if parsed.is_empty() {
        None
    } else {
        Some(base.allow_origin(parsed))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::net::SocketAddr;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::broadcast;

    use super::*;
    use crate::shell::gateway::ShellEvent;
    use crate::shell::notices::{NoticeBoard, NoticeLevel};
    use crate::shell::rest::RestPool;
    use crate::shell::storage::StoragePools;

    #[test]
    fn constant_time_eq_works_correctly() {
        assert!(constant_time_eq(b"secret_123", b"secret_123"));
        assert!(!constant_time_eq(b"secret_123", b"secret_124"));
        assert!(!constant_time_eq(b"secret_123", b"secret_12"));
        assert!(!constant_time_eq(b"secret_123secret_123", b"secret_123"));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(!constant_time_eq(b"a", b""));
        assert!(constant_time_eq(b"", b""));
    }

    #[tokio::test]
    async fn start_api_server_rejects_empty_or_whitespace_secret() {
        let db_path = std::env::temp_dir().join(format!(
            "super_bot_api_secret_test_{}.db",
            std::process::id()
        ));
        for bad in ["", "secret with space", "secret\tkey", "secret\nkey"] {
            let cfg = ShellConfig {
                guild_name: "Test".into(),
                database_url: None,
                pg_max_connections: 1,
                extra_pg: BTreeMap::new(),
                redis_url: None,
                extra_redis: BTreeMap::new(),
                sqlite_path: db_path.clone(),
                extra_sqlite: BTreeMap::new(),
                shards: None,
                bot_shards: BTreeMap::new(),
                rest_proxy_url: None,
                bot_rest_proxies: BTreeMap::new(),
                api_enabled: true,
                api_bind: "127.0.0.1:0".parse().unwrap(),
                api_secret: Some(bad.into()),
                cors_origins: vec![],
                modules_dir: None,
                broadcast_capacity: 64,
            };
            let storage = StoragePools::init(&cfg).await.unwrap();
            let (event_tx, _) = broadcast::channel::<ShellEvent>(64);
            let (_sd_tx, sd_rx) = watch::channel(false);
            let shell = ShellHandle::new(
                RestPool::default(),
                Arc::new(HashMap::new()),
                Arc::new(HashMap::new()),
                Arc::new(HashMap::new()),
                Arc::new(std::sync::RwLock::new(HashMap::new())),
                event_tx,
                storage.clone(),
                sd_rx.clone(),
                Arc::new(vec![]),
                Arc::new(vec![]),
                NoticeBoard::new(),
                Arc::from("Test"),
            );

            let err = start_api_server(&cfg, shell, vec![], sd_rx)
                .await
                .unwrap_err();
            assert!(matches!(err, ApiError::InvalidSecret));
            storage.close().await;
        }
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", db_path.display()));
    }

    async fn send_raw_http(addr: SocketAddr, req_str: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(req_str.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn api_auth_and_routes_work_end_to_end() {
        let db_path =
            std::env::temp_dir().join(format!("super_bot_api_test_{}.db", std::process::id()));
        let cfg = ShellConfig {
            guild_name: "Test".into(),
            database_url: None,
            pg_max_connections: 1,
            extra_pg: BTreeMap::new(),
            redis_url: None,
            extra_redis: BTreeMap::new(),
            sqlite_path: db_path.clone(),
            extra_sqlite: BTreeMap::new(),
            shards: None,
            bot_shards: BTreeMap::new(),
            rest_proxy_url: None,
            bot_rest_proxies: BTreeMap::new(),
            api_enabled: true,
            api_bind: "127.0.0.1:0".parse().unwrap(),
            api_secret: Some("top_secret_token".into()),
            cors_origins: vec![],
            modules_dir: None,
            broadcast_capacity: 64,
        };

        let storage = StoragePools::init(&cfg).await.unwrap();
        let (event_tx, _) = broadcast::channel::<ShellEvent>(64);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let notices = NoticeBoard::new();
        notices.emit("test", NoticeLevel::Info, "Hello", "Msg", "None");

        let shell = ShellHandle::new(
            RestPool::default(),
            Arc::new(HashMap::new()),
            Arc::new(HashMap::new()),
            Arc::new(HashMap::new()),
            Arc::new(std::sync::RwLock::new(HashMap::new())),
            event_tx,
            storage.clone(),
            shutdown_rx.clone(),
            Arc::new(vec![]),
            Arc::new(vec![]),
            notices,
            Arc::from("Test"),
        );

        let app = build_router(shell, vec![], Arc::from("top_secret_token"), &[]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let mut sd = shutdown_rx;
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    while !*sd.borrow() {
                        if sd.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
        });

        // 1. Public health endpoint returns 200 with security headers
        let health_res = send_raw_http(
            addr,
            "GET /api/v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(health_res.starts_with("HTTP/1.1 200"));
        assert!(health_res.contains("\"ok\""));
        assert!(health_res
            .to_ascii_lowercase()
            .contains("x-content-type-options: nosniff"));
        assert!(health_res
            .to_ascii_lowercase()
            .contains("cache-control: no-store"));

        // 2. Protected endpoint without header returns 401
        let unauth_res = send_raw_http(
            addr,
            "GET /api/v1/modules HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(unauth_res.starts_with("HTTP/1.1 401"));

        // 3. Protected endpoint with wrong token returns 401
        let wrong_res = send_raw_http(
            addr,
            "GET /api/v1/modules HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer wrong\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(wrong_res.starts_with("HTTP/1.1 401"));

        // 4. Duplicate Authorization header returns 401
        let dup_res = send_raw_http(
            addr,
            "GET /api/v1/modules HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer top_secret_token\r\nAuthorization: Bearer top_secret_token\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(dup_res.starts_with("HTTP/1.1 401"));

        // 5. Protected endpoint with extra leading space in Bearer token returns 401
        let space_res = send_raw_http(
            addr,
            "GET /api/v1/modules HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer  top_secret_token\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(space_res.starts_with("HTTP/1.1 401"));

        // 6. Protected endpoint with valid Bearer token returns 200
        let ok_res = send_raw_http(
            addr,
            "GET /api/v1/notices HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer top_secret_token\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(ok_res.starts_with("HTTP/1.1 200"));
        assert!(ok_res.contains("Hello"));

        let _ = shutdown_tx.send(true);
        let _ = server_task.await;
        storage.close().await;
        drop(storage);

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", db_path.display()));
    }
}
