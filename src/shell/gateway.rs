use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use twilight_cache_inmemory::{InMemoryCache, ResourceType};
use twilight_gateway::{
    queue::InMemoryQueue, CloseFrame, Config, ConfigBuilder, Event, EventTypeFlags, MessageSender,
    Shard, ShardId, ShardState, StreamExt as _,
};
use twilight_http::error::ErrorType;
use twilight_model::application::command::Command;
use twilight_model::id::{
    marker::{ApplicationMarker, GuildMarker, UserMarker},
    Id,
};

use super::config::{ShardSlice, ShellConfig};
use super::notices::{NoticeBoard, NoticeLevel};
use super::registry::{BotRegistry, MergedBotConfig};
use super::rest::RestPool;

const SHARD_WARN_GUILD_THRESHOLD: usize = 2000;
const SHARD_WARN_RESET_THRESHOLD: usize = 1800;

/// Zero-copy Discord Gateway event broadcast to all modules.
#[derive(Clone, Debug)]
pub struct ShellEvent {
    pub bot_id: Id<UserMarker>,
    pub event: Arc<Event>,
}

/// Live telemetry snapshot for an active Gateway shard on this shell instance.
#[derive(Clone, Debug, Serialize)]
pub struct ShardSnapshot {
    pub bot_id: String,
    pub shard_id: u32,
    pub total_shards: u32,
    pub state: String,
    pub latency_ms: Option<u64>,
    pub guilds_on_shard: usize,
    pub last_event_unix: u64,
}

pub type BotCaches = Arc<HashMap<Id<UserMarker>, Arc<InMemoryCache>>>;
pub type BotSenders = Arc<HashMap<Id<UserMarker>, Vec<MessageSender>>>;
pub(crate) type ShardRoutingMap = Arc<HashMap<Id<UserMarker>, (u32, HashMap<u32, MessageSender>)>>;
pub type ShardStatusMap = Arc<RwLock<HashMap<(Id<UserMarker>, u32), ShardSnapshot>>>;

type BotSlashMap = Arc<HashMap<Option<Id<GuildMarker>>, Vec<Command>>>;

#[derive(Default)]
struct SlashSyncState {
    in_flight: bool,
    /// Scopes that succeeded or hit a permanent error (400/401/403/404) and should not be re-PUT.
    finished: HashSet<Option<Id<GuildMarker>>>,
}

impl SlashSyncState {
    fn try_begin(&mut self, batches: &HashMap<Option<Id<GuildMarker>>, Vec<Command>>) -> bool {
        if self.in_flight || batches.keys().all(|scope| self.finished.contains(scope)) {
            return false;
        }
        self.in_flight = true;
        true
    }
}

struct InFlightGuard {
    state: Arc<Mutex<SlashSyncState>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.in_flight = false;
    }
}

struct SlashSyncContext {
    rest: RestPool,
    batches: Option<BotSlashMap>,
    sync_state: Arc<Mutex<SlashSyncState>>,
}

struct ShardLoopParams {
    bot_id: Id<UserMarker>,
    shard: Shard,
    wanted_flags: EventTypeFlags,
    cache: Arc<InMemoryCache>,
    event_tx: broadcast::Sender<ShellEvent>,
    shutdown: watch::Receiver<bool>,
    sync_ctx: SlashSyncContext,
    notices: NoticeBoard,
    statuses: ShardStatusMap,
}

pub struct GatewayRuntime {
    pub caches: BotCaches,
    pub senders: BotSenders,
    pub(crate) routing: ShardRoutingMap,
    pub statuses: ShardStatusMap,
    pub event_tx: broadcast::Sender<ShellEvent>,
}

impl GatewayRuntime {
    /// Initializes one lean `InMemoryCache` per unique BotID and spawns all configured Gateway shards.
    pub async fn start(
        registry: &BotRegistry,
        rest: &RestPool,
        config: &ShellConfig,
        notices: &NoticeBoard,
        broadcast_capacity: usize,
        shutdown_rx: watch::Receiver<bool>,
    ) -> (Self, Vec<JoinHandle<()>>) {
        let (event_tx, _) = broadcast::channel::<ShellEvent>(broadcast_capacity);
        let mut caches = HashMap::with_capacity(registry.bots().len());
        let mut senders = HashMap::with_capacity(registry.bots().len());
        let mut routing = HashMap::with_capacity(registry.bots().len());
        let statuses: ShardStatusMap = Arc::new(RwLock::new(HashMap::new()));
        let mut handles = Vec::new();

        for (bot_id, cfg) in registry.bots() {
            let cache = Arc::new(
                InMemoryCache::builder()
                    .resource_types(cfg.cache_resources)
                    .build(),
            );
            caches.insert(*bot_id, Arc::clone(&cache));

            let slice = config.shard_slice_for(*bot_id);
            let mut shards = build_shards(*bot_id, cfg, rest, slice, notices).await;
            if shards.is_empty() {
                continue;
            }
            shards.sort_by_key(|s| s.id().number());

            let total_shards = shards[0].id().total();
            let by_shard_id: HashMap<u32, MessageSender> = shards
                .iter()
                .map(|s| (s.id().number(), s.sender()))
                .collect();
            routing.insert(*bot_id, (total_shards, by_shard_id));

            let bot_senders: Vec<MessageSender> = shards.iter().map(Shard::sender).collect();
            senders.insert(*bot_id, bot_senders);

            let wanted_flags = compute_event_flags(cfg);
            let bot_batches = registry
                .slash_batches()
                .get(bot_id)
                .map(|m| Arc::new(m.clone()));
            let sync_state = Arc::new(Mutex::new(SlashSyncState::default()));

            tracing::info!(
                %bot_id,
                local_shards = shards.len(),
                total_shards,
                used_by = ?cfg.used_by,
                "Starting Discord gateway shards"
            );

            for shard in shards {
                let sid = shard.id();
                record_snapshot(&statuses, *bot_id, &shard, 0, unix_now_secs());

                let params = ShardLoopParams {
                    bot_id: *bot_id,
                    shard,
                    wanted_flags,
                    cache: Arc::clone(&cache),
                    event_tx: event_tx.clone(),
                    shutdown: shutdown_rx.clone(),
                    sync_ctx: SlashSyncContext {
                        rest: rest.clone(),
                        batches: bot_batches.clone(),
                        sync_state: Arc::clone(&sync_state),
                    },
                    notices: notices.clone(),
                    statuses: Arc::clone(&statuses),
                };

                let handle = tokio::spawn(run_shard_loop(params));
                handles.push(handle);
                tracing::debug!(%bot_id, shard_id = %sid, "Spawned shard task");
            }
        }

        (
            Self {
                caches: Arc::new(caches),
                senders: Arc::new(senders),
                routing: Arc::new(routing),
                statuses,
                event_tx,
            },
            handles,
        )
    }
}

async fn build_shards(
    bot_id: Id<UserMarker>,
    cfg: &MergedBotConfig,
    rest: &RestPool,
    slice: Option<ShardSlice>,
    notices: &NoticeBoard,
) -> Vec<Shard> {
    if matches!(slice, Some(ShardSlice::None)) {
        tracing::info!(
            %bot_id,
            "Gateway shards disabled for bot on this node (SHARDS=none)"
        );
        return Vec::new();
    }

    let Some(http) = rest.http(bot_id) else {
        tracing::error!(
            %bot_id,
            "Skipping gateway shard startup because no REST client was initialized for this bot"
        );
        return Vec::new();
    };

    let mut config = Config::new(cfg.token.clone(), cfg.intents);
    let mut recommended: Option<(u32, u16)> = None;
    let mut session_limit_info: Option<(u32, u32, Duration)> = None;

    match http.gateway().authed().await {
        Ok(resp) => match resp.model().await {
            Ok(info) => {
                let limit = &info.session_start_limit;
                let total = limit.total.max(1);
                let remaining = limit.remaining.min(total);
                let reset_after = Duration::from_millis(limit.reset_after);
                let max_concurrency = limit.max_concurrency.max(1);

                // Share one queue honoring Discord's real max_concurrency across all shards.
                let queue = InMemoryQueue::new(max_concurrency, remaining, reset_after, total);
                config = ConfigBuilder::new(cfg.token.clone(), cfg.intents)
                    .queue(queue)
                    .build();

                recommended = Some((info.shards.max(1), max_concurrency));
                session_limit_info = Some((remaining, total, reset_after));
            }
            Err(err) => {
                tracing::warn!(
                    %bot_id,
                    error = %err,
                    "Failed to decode Discord /gateway/bot response; falling back"
                );
            }
        },
        Err(err) => {
            let is_unauthorized = match err.kind() {
                ErrorType::Unauthorized => true,
                ErrorType::Response { status, .. } => status.get() == 401,
                _ => false,
            };

            if is_unauthorized {
                notices.emit(
                        "shell::gateway",
                        NoticeLevel::Critical,
                        format!("Invalid Token for Bot {bot_id}"),
                        format!(
                            "Discord rejected BOT_TOKEN for bot {bot_id} (used by {:?}) with 401 Unauthorized.",
                            cfg.used_by
                        ),
                        "Verify BOT_TOKEN in the declaring module's .env and restart the shell.",
                    );
                return Vec::new();
            }

            tracing::warn!(
                %bot_id,
                error = %err,
                "Could not fetch recommended gateway shard count; falling back"
            );
        }
    }

    let shards: Vec<Shard> = match slice {
        Some(ShardSlice::None) => Vec::new(),
        Some(ShardSlice::Range { start, end, total }) => {
            let rec_total = recommended.map(|(s, _)| s);
            let total_shards = match total.or(rec_total) {
                Some(t) => t.max(1),
                None => {
                    notices.emit(
                        "shell::gateway",
                        NoticeLevel::Critical,
                        format!("Cannot Resolve Total Shards (Bot {bot_id})"),
                        format!(
                            "SHARDS={start}..{end} omitted '/total' and Discord /gateway/bot was unreachable. Refusing to guess total_shards={end} to avoid missing guilds."
                        ),
                        "Set an explicit total (e.g. SHARDS=0..8/16) in root .env or wait for Discord API recovery and restart.",
                    );
                    return Vec::new();
                }
            };

            if let (Some(forced_total), Some(rec)) = (total, rec_total) {
                if forced_total < rec {
                    notices.emit(
                        "shell::gateway",
                        NoticeLevel::Warn,
                        format!("Under-Sharded Config (Bot {bot_id})"),
                        format!(
                            "Configured total shards ({forced_total}) is below Discord's recommended count ({rec})."
                        ),
                        "Increase total shard count in SHARDS / SHARDS_<BOT_ID> to prevent session disconnects.",
                    );
                }
            }

            let shard_ids = select_shard_ids_for_range(start, end, total_shards);
            if shard_ids.is_empty() {
                notices.emit(
                    "shell::gateway",
                    NoticeLevel::Critical,
                    format!("Empty Shard Range (Bot {bot_id})"),
                    format!(
                        "Configured shard range {start}..{end} yielded 0 valid shards for total_shards={total_shards}."
                    ),
                    "Check SHARDS / SHARDS_<BOT_ID> so that 0 <= start < end <= total.",
                );
                return Vec::new();
            }

            if shard_ids.len() < (end.saturating_sub(start)) as usize {
                notices.emit(
                    "shell::gateway",
                    NoticeLevel::Warn,
                    format!("Clamped Shard Range (Bot {bot_id})"),
                    format!(
                        "Configured shard range {start}..{end} exceeded total_shards={total_shards}."
                    ),
                    "Ensure SHARDS end index is <= total shards.",
                );
            }

            shard_ids
                .into_iter()
                .map(|sid| Shard::with_config(sid, config.clone()))
                .collect()
        }
        None | Some(ShardSlice::All) => {
            if let Some((total_shards, buckets)) = recommended {
                let mut shards = Vec::with_capacity(total_shards as usize);
                for bucket_id in 0..buckets {
                    for shard_id in twilight_gateway::bucket(bucket_id, buckets, total_shards) {
                        shards.push(Shard::with_config(shard_id, config.clone()));
                    }
                }
                if !shards.is_empty() {
                    return shards;
                }
            }
            notices.emit(
                "shell::gateway",
                NoticeLevel::Warn,
                format!("Gateway Shard Count Fallback (Bot {bot_id})"),
                "Could not determine recommended shard count from Discord /gateway/bot; falling back to 1 shard.",
                "Verify outbound connectivity to Discord. Bots in >2,500 guilds will fail with close code 4011 until restarted with an explicit SHARDS range.",
            );
            vec![Shard::with_config(ShardId::ONE, config)]
        }
    };

    if let (Some((remaining, total, reset_after)), false) = (session_limit_info, shards.is_empty())
    {
        let local_count = u32::try_from(shards.len()).unwrap_or(u32::MAX);
        if remaining == 0 {
            notices.emit(
                            "shell::gateway",
                            NoticeLevel::Critical,
                            format!("Gateway Session Start Limit Exhausted (Bot {bot_id})"),
                            format!(
                                "Discord reports 0/{total} remaining IDENTIFY sessions; resets in {}s. Shards will wait until reset.",
                                reset_after.as_secs()
                            ),
                            "Avoid restarting this bot until the session_start_limit window resets.",
                        );
        } else if remaining < local_count {
            notices.emit(
                            "shell::gateway",
                            NoticeLevel::Warn,
                            format!("Low Gateway Session Start Limit (Bot {bot_id})"),
                            format!(
                                "Only {remaining}/{total} IDENTIFY sessions remain for {local_count} local shard(s); resets in {}s.",
                                reset_after.as_secs()
                            ),
                            "Avoid unnecessary restarts until the session_start_limit window resets.",
                        );
        }
    }

    shards
}

fn select_shard_ids_for_range(start: u32, end: u32, total_shards: u32) -> Vec<ShardId> {
    let clamped_end = end.min(total_shards);
    if start >= clamped_end {
        return Vec::new();
    }
    (start..clamped_end)
        .filter_map(|idx| ShardId::new_checked(idx, total_shards))
        .collect()
}

/// Ensures essential lifecycle & cache-sync events are decoded when a bot caches resources.
fn compute_event_flags(cfg: &MergedBotConfig) -> EventTypeFlags {
    let mut flags = cfg.event_types | EventTypeFlags::READY | EventTypeFlags::RESUMED;

    if !cfg.cache_resources.is_empty() {
        flags |= EventTypeFlags::GUILD_CREATE
            | EventTypeFlags::GUILD_UPDATE
            | EventTypeFlags::GUILD_DELETE;
    }
    if cfg.cache_resources.contains(ResourceType::VOICE_STATE) {
        flags |= EventTypeFlags::VOICE_STATE_UPDATE;
    }
    if cfg.cache_resources.contains(ResourceType::CHANNEL) {
        flags |= EventTypeFlags::CHANNEL_CREATE
            | EventTypeFlags::CHANNEL_UPDATE
            | EventTypeFlags::CHANNEL_DELETE;
    }
    if cfg.cache_resources.contains(ResourceType::ROLE) {
        flags |=
            EventTypeFlags::ROLE_CREATE | EventTypeFlags::ROLE_UPDATE | EventTypeFlags::ROLE_DELETE;
    }
    if cfg.cache_resources.contains(ResourceType::MEMBER) {
        flags |= EventTypeFlags::MEMBER_ADD
            | EventTypeFlags::MEMBER_UPDATE
            | EventTypeFlags::MEMBER_REMOVE
            | EventTypeFlags::MEMBER_CHUNK;
    }
    if cfg.cache_resources.contains(ResourceType::MESSAGE) {
        flags |= EventTypeFlags::MESSAGE_CREATE
            | EventTypeFlags::MESSAGE_UPDATE
            | EventTypeFlags::MESSAGE_DELETE
            | EventTypeFlags::MESSAGE_DELETE_BULK;
    }
    if cfg.cache_resources.contains(ResourceType::PRESENCE) {
        flags |= EventTypeFlags::PRESENCE_UPDATE;
    }

    flags
}

async fn run_shard_loop(mut params: ShardLoopParams) {
    let shard_id = params.shard.id();
    let bot_id = params.bot_id;
    let mut shard_guilds: HashSet<Id<GuildMarker>> = HashSet::new();
    let mut warned_overload = false;
    let mut last_status_write = Instant::now();
    let mut last_error_status_write: Option<Instant> = None;
    let mut last_event_unix = unix_now_secs();
    let mut stream_ended = false;

    loop {
        if *params.shutdown.borrow() {
            break;
        }

        tokio::select! {
        res = params.shutdown.changed() => {
            match res {
                Ok(()) if !*params.shutdown.borrow() => {}
                _ => break,
            }
        }
        maybe_item = params.shard.next_event(params.wanted_flags) => {
            match maybe_item {
                Some(Ok(event)) => {
                    // CRITICAL ORDER: update per-bot cache BEFORE broadcasting to modules.
                    params.cache.update(&event);
                    last_event_unix = unix_now_secs();

                    let mut force_status_update = false;

                    match &event {
                        Event::Ready(ready) => {
                            shard_guilds.clear();
                            for g in &ready.guilds {
                                shard_guilds.insert(g.id);
                            }
                            force_status_update = true;

                            // Only the node hosting Shard 0 syncs global/guild slash commands
                                                            if shard_id.number() == 0 {
                                                                if let Some(batches) = &params.sync_ctx.batches {
                                                                    let should_spawn = params
                                                                        .sync_ctx
                                                                        .sync_state
                                                                        .lock()
                                                                        .unwrap_or_else(|e| e.into_inner())
                                                                        .try_begin(batches);
                                                                    if should_spawn {
                                                                        let rest_clone = params.sync_ctx.rest.clone();
                                                                        let batches_clone = Arc::clone(batches);
                                                                        let sync_state = Arc::clone(&params.sync_ctx.sync_state);
                                                                        let notices_clone = params.notices.clone();
                                                                        let shutdown_clone = params.shutdown.clone();
                                                                        let app_id = ready.application.id;
                                                                        tokio::spawn(async move {
                                                                            let _guard = InFlightGuard {
                                                                                state: Arc::clone(&sync_state),
                                                                            };
                                                                            sync_bot_slash_commands(
                                                                                rest_clone,
                                                                                bot_id,
                                                                                app_id,
                                                                                batches_clone,
                                                                                sync_state,
                                                                                notices_clone,
                                                                                shutdown_clone,
                                                                            )
                                                                            .await;
                                                                        });
                                                                    }
                                                                }
                                                            }
                        }
                        Event::Resumed => {
                            force_status_update = true;
                        }
                        Event::GuildCreate(g) => {
                            shard_guilds.insert(g.id());
                            force_status_update = true;
                        }
                        Event::GuildDelete(g) => {
                                                        // `unavailable == Some(true)` means a temporary outage, not removal.
                                                        if g.unavailable != Some(true) {
                                                            shard_guilds.remove(&g.id);
                                                        }
                                                        force_status_update = true;
                                                    }
                        Event::GatewayClose(_) => {
                            tracing::debug!(%bot_id, %shard_id, "Shard received GatewayClose");
                            force_status_update = true;
                        }
                        _ => {}
                    }

                    if !warned_overload && shard_guilds.len() >= SHARD_WARN_GUILD_THRESHOLD {
                        warned_overload = true;
                        params.notices.emit(
                            "shell::gateway",
                            NoticeLevel::Warn,
                            format!("Shard {shard_id} Approaching Limit (Bot {bot_id})"),
                            format!(
                                "Shard {shard_id} is currently handling {} guilds (Discord hard cutoff is 2,500 guilds per shard).",
                                shard_guilds.len()
                            ),
                            "Increase shard count or distribute shards across multiple VPSes via SHARDS_<BOT_ID>.",
                        );
                    } else if warned_overload && shard_guilds.len() <= SHARD_WARN_RESET_THRESHOLD {
                        warned_overload = false;
                    }

                    if force_status_update || last_status_write.elapsed() >= Duration::from_secs(2) {
                        last_status_write = Instant::now();
                        record_snapshot(
                            &params.statuses,
                            bot_id,
                            &params.shard,
                            shard_guilds.len(),
                            last_event_unix,
                        );
                    }

                    let _ = params.event_tx.send(ShellEvent {
                        bot_id,
                        event: Arc::new(event),
                    });
                }
                Some(Err(err)) => {
                    tracing::warn!(%bot_id, %shard_id, error = %err, "Shard receive error");
                    let should_write = last_error_status_write
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
                    if should_write {
                        last_error_status_write = Some(Instant::now());
                        record_snapshot(
                            &params.statuses,
                            bot_id,
                            &params.shard,
                            shard_guilds.len(),
                            last_event_unix,
                        );
                    }
                }
                None => {
                                        stream_ended = true;
                                        if !*params.shutdown.borrow() {
                                            params.notices.emit(
                                                "shell::gateway",
                                                NoticeLevel::Critical,
                                                format!("Shard {shard_id} Terminated (Bot {bot_id})"),
                                                "Discord gateway stream ended unexpectedly before shell shutdown.",
                                                "Check BOT_TOKEN and ensure required Privileged Gateway Intents are enabled in the Discord Developer Portal.",
                                            );
                                        }
                                        break;
                                    }
                                }
                            }
                        }
    }

    if !stream_ended {
        tracing::info!(%bot_id, %shard_id, "Closing gateway shard cleanly");
        params.shard.close(CloseFrame::NORMAL);

        let drain = async {
            while let Some(item) = params.shard.next_event(EventTypeFlags::empty()).await {
                if let Err(err) = item {
                    tracing::debug!(%bot_id, %shard_id, error = %err, "Frame while closing shard");
                    break;
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(2), drain)
            .await
            .is_err()
        {
            tracing::warn!(%bot_id, %shard_id, "Timed out draining gateway shard close frame");
        }
    }
    record_snapshot(
        &params.statuses,
        bot_id,
        &params.shard,
        shard_guilds.len(),
        last_event_unix,
    );
}

fn format_shard_state(state: ShardState) -> String {
    match state {
        ShardState::Active => "active".to_owned(),
        ShardState::Disconnected { .. } => "disconnected".to_owned(),
        other => {
            let dbg = format!("{other:?}");
            let ident = dbg.split([' ', '{', '(']).next().unwrap_or("unknown");
            let mut out = String::with_capacity(ident.len() + 2);
            for (i, ch) in ident.chars().enumerate() {
                if ch.is_ascii_uppercase() {
                    if i > 0 {
                        out.push('_');
                    }
                    out.push(ch.to_ascii_lowercase());
                } else {
                    out.push(ch);
                }
            }
            if out.is_empty() {
                "unknown".to_owned()
            } else {
                out
            }
        }
    }
}
fn record_snapshot(
    statuses: &ShardStatusMap,
    bot_id: Id<UserMarker>,
    shard: &Shard,
    guilds_on_shard: usize,
    last_event_unix: u64,
) {
    let sid = shard.id();
    let latency_ms = shard
        .latency()
        .average()
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

    let snap = ShardSnapshot {
        bot_id: bot_id.to_string(),
        shard_id: sid.number(),
        total_shards: sid.total(),
        state: format_shard_state(shard.state()),
        latency_ms,
        guilds_on_shard,
        last_event_unix,
    };

    let mut guard = statuses.write().unwrap_or_else(|e| e.into_inner());
    guard.insert((bot_id, sid.number()), snap);
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_permanent_sync_status(code: u16) -> bool {
    matches!(code, 400 | 401 | 403 | 404)
}

fn is_permanent_sync_error(err: &super::rest::ShellHttpError) -> bool {
    match err {
        super::rest::ShellHttpError::UnknownBot(_) => true,
        super::rest::ShellHttpError::CircuitOpen { .. } => false,
        super::rest::ShellHttpError::Twilight(tw_err) => match tw_err.kind() {
            ErrorType::Unauthorized => true,
            ErrorType::Response { status, .. } => is_permanent_sync_status(status.get()),
            _ => false,
        },
    }
}

async fn sync_bot_slash_commands(
    rest: RestPool,
    bot_id: Id<UserMarker>,
    app_id: Id<ApplicationMarker>,
    batches: BotSlashMap,
    sync_state: Arc<Mutex<SlashSyncState>>,
    notices: NoticeBoard,
    shutdown: watch::Receiver<bool>,
) {
    for (guild_opt, cmds) in batches.iter() {
        if *shutdown.borrow() {
            tracing::debug!(%bot_id, "Stopping slash command sync due to shell shutdown");
            break;
        }

        let already_done = sync_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finished
            .contains(guild_opt);
        if already_done {
            continue;
        }

        let count = cmds.len();
        let res = match *guild_opt {
            Some(guild_id) => {
                rest.execute_idempotent(bot_id, |http| {
                    let slice = cmds.clone();
                    async move {
                        http.interaction(app_id)
                            .set_guild_commands(guild_id, &slice)
                            .await
                    }
                })
                .await
            }
            None => {
                rest.execute_idempotent(bot_id, |http| {
                    let slice = cmds.clone();
                    async move { http.interaction(app_id).set_global_commands(&slice).await }
                })
                .await
            }
        };

        match res {
            Ok(_) => {
                sync_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .finished
                    .insert(*guild_opt);
                tracing::info!(%bot_id, guild_id = ?guild_opt, count, "Synced slash commands");
            }
            Err(err) => {
                let permanent = is_permanent_sync_error(&err);
                if permanent {
                    sync_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .finished
                        .insert(*guild_opt);
                }

                let recommendation = if permanent {
                    "Permanent error; this scope will not be retried until restart. Fix the bot token, guild access, command schema, or applications.commands scope."
                } else {
                    "The shell will retry this scope automatically on the next READY event."
                };

                tracing::error!(%bot_id, guild_id = ?guild_opt, permanent, error = %err, "Failed syncing slash commands");
                notices.emit(
                    "shell::gateway",
                    NoticeLevel::Warn,
                    format!("Slash Command Sync Failed (Bot {bot_id})"),
                    format!(
                        "Failed syncing {count} slash command(s) for scope {guild_opt:?}: {err}"
                    ),
                    recommendation,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use twilight_gateway::Intents;

    use super::*;

    fn dummy_cfg(event_types: EventTypeFlags, cache_resources: ResourceType) -> MergedBotConfig {
        MergedBotConfig {
            bot_id: Id::new(1),
            token: "dummy".to_owned(),
            intents: Intents::GUILDS,
            event_types,
            cache_resources,
            used_by: vec!["test".to_owned()],
        }
    }

    #[test]
    fn empty_cache_skips_heavy_guild_events() {
        let cfg = dummy_cfg(EventTypeFlags::INTERACTION_CREATE, ResourceType::empty());
        let flags = compute_event_flags(&cfg);
        assert!(flags.contains(EventTypeFlags::READY | EventTypeFlags::RESUMED));
        assert!(flags.contains(EventTypeFlags::INTERACTION_CREATE));
        assert!(!flags.contains(EventTypeFlags::GUILD_CREATE));
        assert!(!flags.contains(EventTypeFlags::MESSAGE_CREATE));
    }

    #[test]
    fn cache_resources_automatically_include_sync_events() {
        let cfg = dummy_cfg(
            EventTypeFlags::empty(),
            ResourceType::GUILD | ResourceType::ROLE | ResourceType::VOICE_STATE,
        );
        let flags = compute_event_flags(&cfg);
        assert!(flags.contains(EventTypeFlags::GUILD_CREATE | EventTypeFlags::GUILD_DELETE));
        assert!(flags.contains(EventTypeFlags::ROLE_CREATE | EventTypeFlags::ROLE_DELETE));
        assert!(flags.contains(EventTypeFlags::VOICE_STATE_UPDATE));
        assert!(!flags.contains(EventTypeFlags::MESSAGE_CREATE));
        assert!(!flags.contains(EventTypeFlags::PRESENCE_UPDATE));
    }

    #[test]
    fn select_shard_ids_respects_range_and_clamps() {
        let ids = select_shard_ids_for_range(2, 5, 10);
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0].number(), 2);
        assert_eq!(ids[2].number(), 4);
        assert_eq!(ids[0].total(), 10);

        let clamped = select_shard_ids_for_range(8, 15, 10);
        assert_eq!(clamped.len(), 2);
        assert_eq!(clamped[0].number(), 8);
        assert_eq!(clamped[1].number(), 9);
    }

    #[test]
    fn slash_sync_state_skips_finished_scopes_and_resets_in_flight_on_drop() {
        let g1 = Some(Id::new(10));
        let g2 = Some(Id::new(20));
        let mut batches = HashMap::new();
        batches.insert(g1, Vec::new());
        batches.insert(g2, Vec::new());

        let state = Arc::new(Mutex::new(SlashSyncState::default()));

        assert!(state.lock().unwrap().try_begin(&batches));
        assert!(!state.lock().unwrap().try_begin(&batches));

        // Dropping guard simulates panic or abort unwinding the task.
        let guard = InFlightGuard {
            state: Arc::clone(&state),
        };
        drop(guard);
        assert!(!state.lock().unwrap().in_flight);

        // Partial completion: g1 finished, g2 still pending -> retry allowed.
        state.lock().unwrap().finished.insert(g1);
        assert!(state.lock().unwrap().try_begin(&batches));
        state.lock().unwrap().in_flight = false;

        // All scopes finished -> no further retries.
        state.lock().unwrap().finished.insert(g2);
        assert!(!state.lock().unwrap().try_begin(&batches));

        assert!(is_permanent_sync_status(400));
        assert!(is_permanent_sync_status(403));
        assert!(!is_permanent_sync_status(429));
        assert!(!is_permanent_sync_status(500));
    }
}
