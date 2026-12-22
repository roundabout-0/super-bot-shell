use std::future::Future;
use std::sync::Arc;

use deadpool_redis::Pool as RedisPool;
use sqlx::PgPool;
use tokio::sync::{broadcast, watch};
use twilight_cache_inmemory::InMemoryCache;
use twilight_gateway::MessageSender;
use twilight_http::Client;
use twilight_model::id::{
    marker::{GuildMarker, UserMarker},
    Id,
};

use super::gateway::{
    BotCaches, BotSenders, ShardRoutingMap, ShardSnapshot, ShardStatusMap, ShellEvent,
};
use super::notices::{NoticeBoard, NoticeLevel, ShellNotice};
use super::registry::{CommandSummary, ModuleSummary};
use super::rest::{RestPool, ShellHttpError};
use super::storage::{SqliteClient, StoragePools};

/// Thread-safe, zero-cost-clonable interface handed to every module.
#[derive(Clone)]
pub struct ShellHandle {
    rest: RestPool,
    caches: BotCaches,
    senders: BotSenders,
    shard_routing: ShardRoutingMap,
    shard_statuses: ShardStatusMap,
    event_tx: broadcast::Sender<ShellEvent>,
    storage: StoragePools,
    shutdown_rx: watch::Receiver<bool>,
    modules: Arc<Vec<ModuleSummary>>,
    commands: Arc<Vec<CommandSummary>>,
    notices: NoticeBoard,
    guild_name: Arc<str>,
}

impl ShellHandle {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        rest: RestPool,
        caches: BotCaches,
        senders: BotSenders,
        shard_routing: ShardRoutingMap,
        shard_statuses: ShardStatusMap,
        event_tx: broadcast::Sender<ShellEvent>,
        storage: StoragePools,
        shutdown_rx: watch::Receiver<bool>,
        modules: Arc<Vec<ModuleSummary>>,
        commands: Arc<Vec<CommandSummary>>,
        notices: NoticeBoard,
        guild_name: Arc<str>,
    ) -> Self {
        Self {
            rest,
            caches,
            senders,
            shard_routing,
            shard_statuses,
            event_tx,
            storage,
            shutdown_rx,
            modules,
            commands,
            notices,
            guild_name,
        }
    }

    /// Subscribes to the zero-copy Gateway event broadcast bus (`{ bot_id, Arc<Event> }`).
    pub fn subscribe(&self) -> broadcast::Receiver<ShellEvent> {
        self.event_tx.subscribe()
    }

    /// Returns a shutdown watch receiver. Modules should exit cleanly when this flips to `true`.
    pub fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.shutdown_rx.clone()
    }

    pub fn is_shutting_down(&self) -> bool {
        *self.shutdown_rx.borrow()
    }

    /// Direct access to a BotID's Twilight HTTP client (automatically rate-limited by Twilight).
    pub fn http(&self, bot_id: Id<UserMarker>) -> Option<Arc<Client>> {
        self.rest.http(bot_id)
    }

    /// Executes a REST call once under the shared-IP anti-ban circuit breaker (no automatic retries).
    /// Safe for non-idempotent `POST` calls; use `execute_idempotent` for retryable `GET`/`PUT`/`DELETE`.
    pub async fn execute<F, Fut, T>(
        &self,
        bot_id: Id<UserMarker>,
        op: F,
    ) -> Result<T, ShellHttpError>
    where
        F: FnMut(Arc<Client>) -> Fut,
        Fut: Future<Output = Result<T, twilight_http::Error>>,
    {
        self.rest.execute(bot_id, op).await
    }

    /// Like `execute`, but retries transient 5xx/timeouts (up to 3 total attempts).
    /// Only use for idempotent operations (`GET`, `PUT`, `DELETE`).
    #[allow(dead_code)]
    pub async fn execute_idempotent<F, Fut, T>(
        &self,
        bot_id: Id<UserMarker>,
        op: F,
    ) -> Result<T, ShellHttpError>
    where
        F: FnMut(Arc<Client>) -> Fut,
        Fut: Future<Output = Result<T, twilight_http::Error>>,
    {
        self.rest.execute_idempotent(bot_id, op).await
    }

    /// Read-only access to the isolated `InMemoryCache` for a specific BotID.
    pub fn cache(&self, bot_id: Id<UserMarker>) -> Option<Arc<InMemoryCache>> {
        self.caches.get(&bot_id).map(Arc::clone)
    }

    /// Gateway shard `MessageSender` for sending guild-scoped commands (e.g. voice state updates
    /// or member chunks). Computes `(guild_id >> 22) % total_shards` and returns `None` if that
    /// shard is not hosted on this node. When `guild_id` is `None`, returns shard `0` (or `None`
    /// if shard `0` is not hosted on this node).
    pub fn shard_sender(
        &self,
        bot_id: Id<UserMarker>,
        guild_id: Option<Id<GuildMarker>>,
    ) -> Option<&MessageSender> {
        let (total_shards, by_shard) = self.shard_routing.get(&bot_id)?;
        let shard_num = route_shard_number(*total_shards, guild_id)?;
        by_shard.get(&shard_num)
    }

    /// Returns all Gateway shard `MessageSender`s for `bot_id` (empty slice if bot has no shards).
    #[allow(dead_code)]
    pub fn shard_senders(&self, bot_id: Id<UserMarker>) -> &[MessageSender] {
        self.senders.get(&bot_id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Live shard health snapshots (state, latency_ms, guilds_on_shard, last_event_unix)
    /// sorted by `(bot_id, shard_id)`. Modules can expose this on their own API/commands.
    #[allow(dead_code)]
    pub fn shard_statuses(&self) -> Vec<ShardSnapshot> {
        let guard = self
            .shard_statuses
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<ShardSnapshot> = guard.values().cloned().collect();
        list.sort_by(|a, b| {
            a.bot_id
                .cmp(&b.bot_id)
                .then_with(|| a.shard_id.cmp(&b.shard_id))
        });
        list
    }

    /// Shared default PostgreSQL pool (`DATABASE_URL`).
    pub fn pg(&self) -> Option<&PgPool> {
        self.storage.pg.as_ref()
    }

    /// Named PostgreSQL pool (`DATABASE_URL_<NAME>`, case-insensitive).
    #[allow(dead_code)]
    pub fn pg_named(&self, name: &str) -> Option<&PgPool> {
        self.storage.pg_named(name)
    }

    /// Shared default Redis pool (`REDIS_URL`).
    pub fn redis(&self) -> Option<&RedisPool> {
        self.storage.redis.as_ref()
    }

    /// Named Redis pool (`REDIS_URL_<NAME>`, case-insensitive).
    #[allow(dead_code)]
    pub fn redis_named(&self, name: &str) -> Option<&RedisPool> {
        self.storage.redis_named(name)
    }

    /// Shared default async-safe SQLite WAL worker handle (`SQLITE_PATH`).
    pub fn sqlite(&self) -> &SqliteClient {
        &self.storage.sqlite
    }

    /// Named SQLite WAL worker handle (`SQLITE_PATH_<NAME>`, case-insensitive).
    #[allow(dead_code)]
    pub fn sqlite_named(&self, name: &str) -> Option<&SqliteClient> {
        self.storage.sqlite_named(name)
    }

    /// Introspection metadata of all active modules loaded in this shell instance.
    pub fn modules(&self) -> &[ModuleSummary] {
        &self.modules
    }

    /// Introspection metadata of all commands declared by active modules.
    pub fn commands(&self) -> &[CommandSummary] {
        &self.commands
    }

    /// Emits a runtime stress signal (prints descriptive console banner + exposes via `/api/v1/notices`).
    pub fn emit_notice(
        &self,
        source: impl Into<String>,
        level: NoticeLevel,
        title: impl Into<String>,
        message: impl Into<String>,
        recommendation: impl Into<String>,
    ) {
        self.notices
            .emit(source, level, title, message, recommendation);
    }

    /// Returns all active runtime stress signals / notices.
    pub fn notices(&self) -> Vec<ShellNotice> {
        self.notices.list()
    }

    /// Global server/guild display name from root `.env` (`GUILD_NAME`).
    pub fn guild_name(&self) -> &str {
        &self.guild_name
    }
}

fn route_shard_number(total_shards: u32, guild_id: Option<Id<GuildMarker>>) -> Option<u32> {
    let total = u64::from(total_shards.max(1));
    match guild_id {
        Some(gid) => u32::try_from((gid.get() >> 22) % total).ok(),
        None => Some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_shard_number_uses_total_shards_not_local_len() {
        // Guild whose (id >> 22) == 12: must map to shard 12 when total_shards == 20
        let gid_12 = Id::new(12_u64 << 22);
        assert_eq!(route_shard_number(20, Some(gid_12)), Some(12));

        // Guild whose (id >> 22) == 5: must map to shard 5 (NOT 5 % 10 on a 10..20/20 slice)
        let gid_5 = Id::new(5_u64 << 22);
        assert_eq!(route_shard_number(20, Some(gid_5)), Some(5));

        // None always targets global shard 0
        assert_eq!(route_shard_number(20, None), Some(0));
    }
}
