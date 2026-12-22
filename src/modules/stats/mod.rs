//! Live shell metrics in Discord — the "show everything" demo module.
//!
//! Provides:
//!   • `/stats` slash command — posts a rich embed with live shell telemetry
//!   • `!stats` prefix alias — same embed, prefix-triggered
//!   • A "🔄 Refresh" button — re-renders the embed in place
//!   • `GET /api/v1/stats/overview` — JSON telemetry for dashboards
//!
//! The embed surfaces:
//!   • shard health — per-shard guild count, latency, connection state
//!   • event throughput — total events + per-minute rate
//!   • local cache footprint — channels + roles for the current guild
//!   • SQLite WAL latency — a real write + read roundtrip measured live
//!   • PostgreSQL / Redis connection status
//!   • loaded modules + declared commands
//!   • NoticeBoard stress signals — colors the embed blue / yellow / red
//!
//! Copy this module into your own server and point `.env` at your bot.
//! It's a real end-to-end exercise of every service the shell exposes:
//! event bus, REST, cache, SQLite, sub-second latency measurement, and
//! Discord interaction responses with components.
//!
//! Optional `.env` keys:
//!   DEV_GUILD_ID      — scope `/stats` to a single guild (instant sync)
//!   COMMAND_PREFIX    — override the `!` prefix (defaults to "!")
//!
//! Read along with docs/SHELL_GUIDE.md:
//!   • Ch. 3 — ShellModule contract, boot lifecycle, gateway rules
//!   • Ch. 4 — ShellHandle API, Twilight 0.18 quirks, DashMap safety
//!   • Ch. 5 — SQLite WAL & persistence
//!   • Ch. 7 — Axum routes, Next.js dashboard integration
//!   • Ch. 9 — the 10 golden invariants

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{oneshot, Semaphore};
use twilight_cache_inmemory::ResourceType;
use twilight_gateway::{Event, EventTypeFlags, Intents};
use twilight_model::application::command::Command;
use twilight_model::application::interaction::{Interaction, InteractionData, InteractionType};
use twilight_model::channel::message::component::{ActionRow, Button, ButtonStyle};
use twilight_model::channel::message::embed::{EmbedField, EmbedFooter};
use twilight_model::channel::message::{Component, Embed};
use twilight_model::channel::Message;
use twilight_model::http::interaction::{
    InteractionResponse, InteractionResponseData, InteractionResponseType,
};
use twilight_model::id::{
    marker::{ChannelMarker, GuildMarker, UserMarker},
    Id,
};
use twilight_model::user::User;

use crate::shell::config::ModuleEnv;
use crate::shell::context::ShellHandle;
use crate::shell::gateway::ShardSnapshot;
use crate::shell::module::{
    BotDeclaration, BoxFuture, CommandDescriptor, ModuleError, ModuleManifest, ShellModule,
};
use crate::shell::notices::NoticeLevel;

// Embed border colors — Discord Blurple / amber / red.
const COLOR_HEALTHY: u32 = 0x5865F2;
const COLOR_WARN: u32 = 0xE67E22;
const COLOR_CRITICAL: u32 = 0xED4245;

// Shared between `routes()` (for /overview) and `start()` (event loop).
// Created once in `create()` and cloned as an Arc handle — constructing two
// separate instances in routes() and start() is the #1 beginner bug.
// See Ch. 3 — "Sharing State Between routes() and start()".
const MAX_CONCURRENT_REQUESTS: usize = 4;
const MAX_QUERY_HISTORY_ROWS: i64 = 1_000;

#[derive(Clone)]
struct StatsState {
    started_at: Instant,
    events_seen: Arc<AtomicU64>,
    in_flight: Arc<Semaphore>,
}

impl StatsState {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            events_seen: Arc::new(AtomicU64::new(0)),
            in_flight: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
        }
    }
}

// build.rs discovers this at compile time when it sees mod.rs under a
// non-underscore folder. See Ch. 2 — "How build.rs Auto-Discovery Works".
pub fn create() -> Box<dyn ShellModule> {
    Box::new(StatsModule {
        state: StatsState::new(),
    })
}

pub struct StatsModule {
    state: StatsState,
}

// JSON response for GET /api/v1/stats/overview. Everything the embed shows
// is also available here for dashboards — flatter, machine-readable.
#[derive(Serialize)]
struct StatsApiOverview {
    module_id: &'static str,
    uptime_secs: u64,
    events_seen: u64,
    os: &'static str,
    arch: &'static str,
    cpu_threads: usize,
    rss_mb: Option<f64>,
    postgres_connected: bool,
    redis_connected: bool,
    loaded_modules: usize,
    declared_commands: usize,
    active_notices: usize,
    shards: Vec<ShardSnapshot>,
}

impl ShellModule for StatsModule {
    // Called once at boot, synchronously. Returning Err fails the *whole*
    // shell — everything below is essential for a healthy startup.
    // See Ch. 3 — "Boot Lifecycle" step 2.
    fn manifest(&self, env: &ModuleEnv) -> Result<ModuleManifest, ModuleError> {
        let bot_id: Id<UserMarker> = env.parse_id("BOT_ID")?;
        let token = env.require("BOT_TOKEN")?.to_owned();

        Ok(ModuleManifest {
            // MUST match folder name (case-sensitive). Here the folder
            // is `stats/`, so id is `"stats"`.
            id: "stats",
            name: "Live Shell Stats",
            version: "0.1.0",
            bots: vec![BotDeclaration {
                bot_id,
                token,
                // MESSAGE_CONTENT is privileged — enable it in Developer
                // Portal or `!stats` receives empty content. INTERACTION_CREATE
                // covers the `/stats` slash command and the Refresh button.
                intents: Intents::GUILDS | Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT,
                // Pre-decode filter — skip JSON parse for events we don't
                // care about. Cheaper than decode-then-drop.
                event_types: EventTypeFlags::MESSAGE_CREATE | EventTypeFlags::INTERACTION_CREATE,
                // GUILD + CHANNEL + ROLE — the embed reads channel and role
                // counts from the cache. Adding MEMBER here would balloon
                // memory at scale; this module doesn't need it.
                cache_resources: ResourceType::GUILD | ResourceType::CHANNEL | ResourceType::ROLE,
            }],
        })
    }

    // Metadata only — the shell doesn't dispatch anything based on this.
    // `supports_slash: true` because slash_commands() below actually
    // registers one. See Ch. 3 — "Why CommandDescriptor Exists".
    fn commands(&self) -> Vec<CommandDescriptor> {
        vec![CommandDescriptor {
            name: "stats",
            description: "Display live bot, shard, cache, and shell telemetry",
            supports_slash: true,
            supports_prefix: true,
            default_allow: true,
        }]
    }

    // Discord only knows about `/stats` if we register it here. Tuple
    // format: (bot_id, guild_id, Command).
    //
    //   None        → global command (up to 1h to propagate)
    //   Some(gid)   → guild-scoped (instant — what DEV_GUILD_ID does)
    //
    // See Ch. 3 — "Boot Validation Rules" (DuplicateSlashCommand).
    fn slash_commands(
        &self,
        env: &ModuleEnv,
    ) -> Vec<(Id<UserMarker>, Option<Id<GuildMarker>>, Command)> {
        let Ok(bot_id) = env.parse_id::<UserMarker>("BOT_ID") else {
            return Vec::new();
        };
        // DEV_GUILD_ID is optional. If set but invalid, skip registering rather than
        // accidentally publishing /stats globally.
        let dev_guild_id = match env.get("DEV_GUILD_ID") {
            Some(_) => match env.parse_id::<GuildMarker>("DEV_GUILD_ID") {
                Ok(id) => Some(id),
                Err(err) => {
                    tracing::error!(
                        error = %err,
                        "Invalid DEV_GUILD_ID for stats module; skipping /stats registration to avoid accidental global publish"
                    );
                    return Vec::new();
                }
            },
            None => None,
        };

        // Twilight 0.18's Command struct has ~15 fields (a few deprecated,
        // a couple newer, `nsfw` is Option<bool>, no Default impl).
        // Deserializing a minimal JSON payload is the future-proof way
        // to construct it — same wire shape Discord itself uses.
        // See Ch. 2 — "Optional Crates Modules Often Add" for the
        // twilight-util CommandBuilder alternative.
        let cmd: Command = match serde_json::from_value(serde_json::json!({
            "name": "stats",
            "description": "Display live bot, shard, cache, and shell telemetry",
            "type": 1,        // ChatInput
            "version": "1"
        })) {
            Ok(c) => c,
            Err(err) => {
                tracing::error!(error = %err, "Failed building /stats command");
                return Vec::new();
            }
        };

        vec![(bot_id, dev_guild_id, cmd)]
    }

    // HTTP route under /api/v1/stats/*. Bearer auth is applied by the shell
    // automatically — no auth code here. See Ch. 7.
    fn routes(&self, shell: ShellHandle, _env: ModuleEnv) -> Option<Router> {
        // Clone the shared state handle into the router's state. This is
        // the same StatsState instance that start() mutates — one source
        // of truth across API and event loop.
        let router = Router::new()
            .route("/overview", get(api_overview))
            .with_state((shell, self.state.clone()));
        Some(router)
    }

    // The main event loop. Spawned as its own Tokio task after routes().
    // Returning Err stops *this module only* (Critical notice); other
    // modules and bots stay online. See Ch. 3 — step 5.
    fn start(
        &self,
        shell: ShellHandle,
        env: ModuleEnv,
    ) -> BoxFuture<'static, Result<(), ModuleError>> {
        let state = self.state.clone();

        Box::pin(async move {
            let bot_id: Id<UserMarker> = env.parse_id("BOT_ID")?;
            // COMMAND_PREFIX defaults to "!" when missing or blank.
            let prefix = env.get("COMMAND_PREFIX").unwrap_or("!").to_owned();

            // Create the stats_queries table BEFORE subscribing — otherwise
            // an incoming `!stats` could race against a non-existent table.
            // shell.sqlite().call() dispatches to the dedicated SQLite
            // worker thread (Ch. 5 §3).
            shell
                            .sqlite()
                            .call(|conn| {
                                conn.execute_batch(
                                    "CREATE TABLE IF NOT EXISTS stats_queries (
                                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                                        guild_id INTEGER NOT NULL,
                                        user_id INTEGER NOT NULL,
                                        source TEXT NOT NULL,
                                        queried_at INTEGER NOT NULL
                                    );
                                    CREATE INDEX IF NOT EXISTS idx_stats_queries_time ON stats_queries(queried_at);
                                    CREATE TABLE IF NOT EXISTS stats_meta (
                                        id INTEGER PRIMARY KEY CHECK (id = 1),
                                        total_queries INTEGER NOT NULL
                                    );
                                    INSERT OR IGNORE INTO stats_meta (id, total_queries)
                                        SELECT 1, COUNT(*) FROM stats_queries;",
                                )
                            })
                            .await?;

            let mut rx = shell.subscribe();
            let mut shutdown = shell.shutdown_signal();

            loop {
                // INVARIANT #10: pre-check before awaiting — `changed()`
                // doesn't fire if shutdown is already true on entry.
                if *shutdown.borrow() {
                    break;
                }

                tokio::select! {
                                    res = shutdown.changed() => {
                                        match res {
                                            Ok(()) if !*shutdown.borrow() => {}
                                            _ => break,
                                        }
                                    }
                                    msg = rx.recv() => {
                                        match msg {
                                            Ok(ev) => {
                                                if ev.bot_id != bot_id {
                                                    continue;
                                                }

                                                // Atomic relaxed increment — we only need
                                                // approximate counts for a dashboard.
                                                state.events_seen.fetch_add(1, Ordering::Relaxed);

                                                // INVARIANT #4: filter synchronously here —
                                                // any I/O goes into a spawn below. Never
                                                // .await inside rx.recv().
                                                match ev.event.as_ref() {
                                                    Event::MessageCreate(m) => {
                                                        if !m.author.bot && is_stats_prefix(&m.content, &prefix) {
                                                            let Ok(permit) = Arc::clone(&state.in_flight).try_acquire_owned() else {
                                                                tracing::debug!(module = "stats", "Dropping !stats request; concurrency cap reached");
                                                                continue;
                                                            };
                                                            let shell_bg = shell.clone();
                                                            let state_bg = state.clone();
                                                            let msg_owned = m.message.clone();
                                                            tokio::spawn(async move {
                                                                let _permit = permit;
                                                                handle_prefix(shell_bg, state_bg, bot_id, msg_owned).await;
                                                            });
                                                        }
                                                    }
                                                    Event::InteractionCreate(ic) => {
                                                        let is_ours = match (ic.0.kind, &ic.0.data) {
                                                            (
                                                                InteractionType::ApplicationCommand,
                                                                Some(InteractionData::ApplicationCommand(d)),
                                                            ) => d.name == "stats",
                                                            (
                                                                InteractionType::MessageComponent,
                                                                Some(InteractionData::MessageComponent(c)),
                                                            ) => c.custom_id.starts_with("stats:refresh:"),
                                                            _ => false,
                                                        };
                                                        if is_ours {
                                                            let Ok(permit) = Arc::clone(&state.in_flight).try_acquire_owned() else {
                                                                tracing::debug!(module = "stats", "Dropping /stats interaction; concurrency cap reached");
                                                                continue;
                                                            };
                                                            let shell_bg = shell.clone();
                                                            let state_bg = state.clone();
                                                            let interaction = ic.0.clone();
                                                            tokio::spawn(async move {
                                                                let _permit = permit;
                                                                handle_interaction(
                                                                    shell_bg,
                                                                    state_bg,
                                                                    bot_id,
                                                                    interaction,
                                                                )
                                                                .await;
                                                            });
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                            }
                            // INVARIANT #5: never panic on lag. Log + continue.
                            Err(RecvError::Lagged(missed)) => {
                                tracing::warn!(module = "stats", missed, "Stats event listener lagged");
                            }
                            Err(RecvError::Closed) => break,
                        }
                    }
                }
            }

            Ok(())
        })
    }
}

// JSON telemetry endpoint. Every field the embed shows is here — but flat
// and machine-readable instead of Discord-formatted.
async fn api_overview(
    State((shell, state)): State<(ShellHandle, StatsState)>,
) -> Json<StatsApiOverview> {
    Json(StatsApiOverview {
        module_id: "stats",
        uptime_secs: state.started_at.elapsed().as_secs(),
        events_seen: state.events_seen.load(Ordering::Relaxed),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        cpu_threads: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
        // On non-Linux this is None → serializes as null.
        rss_mb: tokio::task::spawn_blocking(read_process_rss_mb)
            .await
            .ok()
            .flatten(),
        postgres_connected: shell.pg().is_some(),
        redis_connected: shell.redis().is_some(),
        loaded_modules: shell.modules().len(),
        declared_commands: shell.commands().len(),
        active_notices: shell.notices().len(),
        shards: shell.shard_statuses(),
    })
}

// Handle `!stats` — replies to the user's message with the embed.
async fn handle_prefix(
    shell: ShellHandle,
    state: StatsState,
    bot_id: Id<UserMarker>,
    msg: Message,
) {
    let channel_id: Id<ChannelMarker> = msg.channel_id;
    let reply_to = msg.id;

    let (embed, row) = build_stats_payload(
        &shell,
        &state,
        bot_id,
        msg.guild_id,
        msg.author.clone(),
        "prefix",
    )
    .await;

    // shell.execute() runs once under the shared-IP anti-ban circuit breaker
    // (no retries for non-idempotent POST). `.reply(reply_to)` creates a reply
    // referencing the original message; `.fail_if_not_exists(false)`
    // makes the reply go through even if the original was deleted.
    let res = shell
        .execute(bot_id, |http| {
            let embeds = [embed.clone()];
            let comps = [row.clone()];
            async move {
                http.create_message(channel_id)
                    .reply(reply_to)
                    .fail_if_not_exists(false)
                    .embeds(&embeds)
                    .components(&comps)
                    .await
            }
        })
        .await;

    if let Err(err) = res {
        tracing::error!(%bot_id, %channel_id, error = %err, "Failed sending !stats embed");
    }
}

// Handle `/stats` slash command AND the Refresh button click.
async fn handle_interaction(
    shell: ShellHandle,
    state: StatsState,
    bot_id: Id<UserMarker>,
    interaction: Interaction,
) {
    // Resolve the invoking user from either source:
    //   - Guild interactions: user lives at `interaction.member.user`
    //   - DM interactions:    user lives at `interaction.user`
    // Whichever is present, take it — `.or()` falls through.
    let requester = interaction
        .member
        .as_ref()
        .and_then(|m| m.user.as_ref())
        .or(interaction.user.as_ref())
        .cloned();

    let Some(requester) = requester else {
        return;
    };

    // Interaction responses MUST go through the direct HTTP client —
    // they have a hard 3-second Discord deadline and MUST NOT go through
    // shell.execute's retry loop. Ch. 4 §4.
    let Some(http) = shell.http(bot_id) else {
        return;
    };

    // Refresh button → edit the existing message. Slash command → post
    // a new message. Ch. 7 for the Axum side of things.
    let is_refresh = interaction.kind == InteractionType::MessageComponent;
    let source = if is_refresh { "refresh" } else { "slash" };

    let client = http.interaction(interaction.application_id);
    let (tx, mut rx) = oneshot::channel();
    let shell_bg = shell.clone();
    let state_bg = state.clone();
    let guild_id = interaction.guild_id;

    tokio::spawn(async move {
        let payload =
            build_stats_payload(&shell_bg, &state_bg, bot_id, guild_id, requester, source).await;
        let _ = tx.send(payload);
    });

    tokio::select! {
        res = &mut rx => {
            let Ok((embed, row)) = res else {
                tracing::error!(%bot_id, "Stats payload task dropped before replying");
                return;
            };
            let resp_kind = if is_refresh {
                InteractionResponseType::UpdateMessage
            } else {
                InteractionResponseType::ChannelMessageWithSource
            };
            let response = InteractionResponse {
                kind: resp_kind,
                data: Some(InteractionResponseData {
                    embeds: Some(vec![embed]),
                    components: Some(vec![row]),
                    ..Default::default()
                }),
            };
            if let Err(err) = client
                .create_response(interaction.id, &interaction.token, &response)
                .await
            {
                tracing::error!(%bot_id, error = %err, "Failed responding to /stats interaction");
            }
        }
        _ = tokio::time::sleep(Duration::from_millis(1500)) => {
            let defer_kind = if is_refresh {
                InteractionResponseType::DeferredUpdateMessage
            } else {
                InteractionResponseType::DeferredChannelMessageWithSource
            };
            let defer_resp = InteractionResponse {
                kind: defer_kind,
                data: None,
            };
            if let Err(err) = client
                .create_response(interaction.id, &interaction.token, &defer_resp)
                .await
            {
                tracing::error!(%bot_id, error = %err, "Failed deferring /stats interaction");
                return;
            }
            let Ok((embed, row)) = rx.await else {
                tracing::error!(%bot_id, "Stats payload task dropped after deferring");
                return;
            };
            let embeds = [embed];
            let comps = [row];
            if let Err(err) = client
                .update_response(&interaction.token)
                .embeds(Some(&embeds))
                .components(Some(&comps))
                .await
            {
                tracing::error!(%bot_id, error = %err, "Failed updating deferred /stats interaction");
            }
        }
    }
}

// The workhorse: builds the embed + the Refresh button row.
async fn build_stats_payload(
    shell: &ShellHandle,
    state: &StatsState,
    bot_id: Id<UserMarker>,
    guild_id: Option<Id<GuildMarker>>,
    requester: User,
    source: &'static str,
) -> (Embed, Component) {
    // Compute uptime + events-per-minute since the module started.
    let uptime = state.started_at.elapsed();
    let uptime_str = format_duration(uptime);
    let events_total = state.events_seen.load(Ordering::Relaxed);
    let mins = (uptime.as_secs_f64() / 60.0).max(1.0 / 60.0);
    let events_per_min = events_total as f64 / mins;

    let requester_id = requester.id; // keep the old name usable below

    // ── Live SQLite roundtrip measurement ─────────────────────────────
    // One INSERT + one SELECT, timed end-to-end. This measures the real
    // WAL worker latency for the deployment — useful for spotting a
    // slow disk before it becomes a production problem.
    let sqlite_start = Instant::now();
    // Guild ID 0 marks "not in a guild" (DM). No valid guild has ID 0.
    let gid_i64 = guild_id.map(|g| g.get() as i64).unwrap_or(0);
    let uid_i64 = requester_id.get() as i64;

    // Pull username + avatar from cache for the embed's footer.
    // Falls back to the numeric ID if the user isn't cached.
    let username = requester
        .global_name
        .clone()
        .unwrap_or_else(|| requester.name.clone());
    let avatar_url = avatar_url_for(&requester);

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Execute the write + read in ONE call so the latency measurement
    // covers both. Inside the closure, `conn` is `&rusqlite::Connection`
    // — all params are Send+Copy and `source` is `&'static str`, so the
    // closure satisfies `Send + 'static`. Ch. 5 §3.
    let sqlite_stats = shell
            .sqlite()
            .call(move |conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "INSERT INTO stats_queries (guild_id, user_id, source, queried_at) VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![gid_i64, uid_i64, source, now_unix],
                )?;
                tx.execute(
                    "UPDATE stats_meta SET total_queries = total_queries + 1 WHERE id = 1",
                    [],
                )?;
                tx.execute(
                    "DELETE FROM stats_queries WHERE id <= (SELECT COALESCE(MAX(id), 0) - ?1 FROM stats_queries)",
                    [MAX_QUERY_HISTORY_ROWS],
                )?;
                let total_queries: i64 =
                    tx.query_row("SELECT total_queries FROM stats_meta WHERE id = 1", [], |r| r.get(0))?;
                tx.commit()?;
                Ok(total_queries)
            })
            .await;

    let sqlite_ms = sqlite_start.elapsed().as_secs_f64() * 1000.0;
    let sqlite_line = match sqlite_stats {
        Ok(total) => format!(
            "`{sqlite_ms:.2} ms` · `{}` queries executed",
            format_number(u64::try_from(total).unwrap_or(0))
        ),
        Err(err) => {
            tracing::error!(%bot_id, error = %err, "SQLite roundtrip failed in stats module");
            "`Unavailable`".to_owned()
        }
    };

    // ── Shard health for this bot on this node ─────────────────────────
    // shard_statuses() returns all shards known to this process. Filter
    // to our bot in case the shell hosts multiple bots. Ch. 4 table.
    let shards: Vec<ShardSnapshot> = shell
        .shard_statuses()
        .into_iter()
        .filter(|s| s.bot_id == bot_id.to_string())
        .collect();

    let (shard_str, ping_str, guilds_str) = if shards.len() == 1 {
        let s = &shards[0];
        let ping = s
            .latency_ms
            .map(|ms| format!("`{ms} ms`"))
            .unwrap_or_else(|| "`measuring...`".to_owned());
        (
            format!("`{}/{}` ({})", s.shard_id + 1, s.total_shards, s.state),
            ping,
            format!("`{}` guilds", format_number(s.guilds_on_shard as u64)),
        )
    } else if shards.len() > 1 {
        let total_guilds: usize = shards.iter().map(|sh| sh.guilds_on_shard).sum();
        let active_cnt = shards.iter().filter(|sh| sh.state == "active").count();
        let (sum_ms, ping_cnt) = shards
            .iter()
            .filter_map(|sh| sh.latency_ms)
            .fold((0_u64, 0_u64), |(s, c), ms| (s.saturating_add(ms), c + 1));
        let ping = match sum_ms.checked_div(ping_cnt) {
            Some(avg) => format!("`{avg} ms` avg"),
            None => "`measuring...`".to_owned(),
        };
        (
            format!(
                "`{}/{}` local ({active_cnt} active)",
                shards.len(),
                shards[0].total_shards
            ),
            ping,
            format!("`{}` guilds", format_number(total_guilds as u64)),
        )
    } else {
        // No shards hosted on this node — e.g. SHARDS_<BOT_ID>=none or invalid token.
        (
            "`0/0` (offline/disabled)".to_owned(),
            "`N/A`".to_owned(),
            "`0` guilds".to_owned(),
        )
    };

    // ── Cache lookup — safe guard scoping ──────────────────────────────
    // The subtle part: cache.guild(gid) returns a DashMap Reference
    // (holds a shard read-lock). Calling ANOTHER cache.* method while
    // holding that Reference would deadlock. The pattern below:
    //   1. get() → map() → let the Reference drop (all synchronous)
    //   2. then get the next one
    // Each cache call is its own statement; guards drop at each `;`.
    // Ch. 4 §2 — "Reading InMemoryCache Safely".
    let (guild_label, cache_line) = match guild_id {
        Some(gid) => {
            let (name, ch_cnt, role_cnt) = {
                if let Some(cache) = shell.cache(bot_id) {
                    let name = cache
                        .guild(gid)
                        .map(|g| g.name().to_owned()) // Reference<CachedGuild> → String, guard drops
                        .unwrap_or_else(|| format!("Guild {gid}"));
                    let ch = cache.guild_channels(gid).map(|s| s.len()).unwrap_or(0);
                    let rl = cache.guild_roles(gid).map(|s| s.len()).unwrap_or(0);
                    (name, ch, rl)
                } else {
                    (format!("Guild {gid}"), 0, 0)
                }
            };
            (
                name,
                format!("`{ch_cnt}` channels · `{role_cnt}` roles in memory"),
            )
        }
        None => (shell.guild_name().to_owned(), "`DM context`".to_owned()),
    };

    // ── NoticeBoard stress signals ────────────────────────────────────
    // Color the embed based on the worst active notice: red for Critical,
    // amber for Warn, blue for healthy. Ch. 4 §5.
    let notices = shell.notices();
    let crit_cnt = notices
        .iter()
        .filter(|n| n.level == NoticeLevel::Critical)
        .count();
    let warn_cnt = notices
        .iter()
        .filter(|n| n.level == NoticeLevel::Warn)
        .count();

    let (embed_color, status_header) = if crit_cnt > 0 {
        (
            COLOR_CRITICAL,
            format!("🚨 System Stressed — {crit_cnt} Critical, {warn_cnt} Warn"),
        )
    } else if warn_cnt > 0 {
        (
            COLOR_WARN,
            format!("⚠️ System Degraded — {warn_cnt} Warning(s)"),
        )
    } else {
        (COLOR_HEALTHY, "✅ System Fully Operational".to_owned())
    };

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let rss_mb = tokio::task::spawn_blocking(read_process_rss_mb)
        .await
        .ok()
        .flatten();
    let host_info = match rss_mb {
        Some(rss) => format!(
            "`{} / {}` ({threads} CPUs) · **RAM:** `{rss:.1} MB`",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        None => format!(
            "`{} / {}` ({threads} CPUs)",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    };

    let pg_badge = if shell.pg().is_some() {
        "`Connected`"
    } else {
        "`Disabled`"
    };
    let redis_badge = if shell.redis().is_some() {
        "`Connected`"
    } else {
        "`Disabled`"
    };

    let loaded_mods: Vec<String> = shell
        .modules()
        .iter()
        .map(|m| format!("`{}` *(v{})*", m.id, m.version))
        .collect();
    let mods_text = if loaded_mods.is_empty() {
        "> *None*".to_owned()
    } else {
        format!("> {}", loaded_mods.join("  •  "))
    };

    // Discord markdown — `###` is h3, `>` is a blockquote. Line-continuation
    // `\` at end-of-line removes both the newline and leading whitespace,
    // so the `>` starts at column 0 of each line.
    let mods_text = truncate_chars(&mods_text, 1024);
    let description = truncate_chars(
        &format!(
            "### {status_header}\n\
                 > **Uptime:** `{uptime_str}` · **Server:** {guild_label}\n\
                 > **Host:** {host_info}"
        ),
        4096,
    );

    // Single-column embed — every field is `inline: false` so they stack
    // vertically on every screen size. Simpler than guessing widths.
    let embed = Embed {
        author: None,
        color: Some(embed_color),
        description: Some(description),
        fields: vec![
            EmbedField {
                inline: false,
                name: "📡 Discord Gateway".to_owned(),
                value: format!(
                    "• **Shard Status:** {shard_str}\n\
                     • **Heartbeat Ping:** {ping_str}\n\
                     • **Guilds on Shard:** {guilds_str}"
                ),
            },
            EmbedField {
                inline: false,
                name: "⚡ Event Pipeline & Cache".to_owned(),
                value: format!(
                    "• **Events Received:** `{}` total\n\
                     • **Processing Velocity:** `{events_per_min:.1} events / min`\n\
                     • **Local Cache:** {cache_line}",
                    format_number(events_total)
                ),
            },
            EmbedField {
                inline: false,
                name: "🗄️ Persistence & Storage".to_owned(),
                value: format!(
                    "• **SQLite WAL Latency:** {sqlite_line}\n\
                     • **PostgreSQL Database:** {pg_badge}\n\
                     • **Redis Cache Cluster:** {redis_badge}"
                ),
            },
            EmbedField {
                inline: false,
                name: "🛡️ Shell Registry".to_owned(),
                value: format!(
                    "• **Loaded Modules:** `{}`\n\
                     • **Declared Commands:** `{}`\n\
                     • **Active Alerts / Notices:** `{}`",
                    shell.modules().len(),
                    shell.commands().len(),
                    notices.len()
                ),
            },
            EmbedField {
                inline: false,
                name: "🧩 Active Modules".to_owned(),
                value: mods_text,
            },
        ],
        flags: None,
        footer: Some(EmbedFooter {
            icon_url: avatar_url,
            proxy_icon_url: None,
            text: truncate_chars(
                &format!("Requested by @{} • super-bot-shell v0.1.0", username),
                2048,
            ),
        }),
        image: None,
        kind: "rich".to_owned(),
        provider: None,
        thumbnail: None,
        timestamp: None,
        title: Some("⚡ super_bot — Shell Status!".to_owned()),
        url: None,
        video: None,
    };

    // Refresh button. custom_id is namespaced `stats:refresh:<uid>` so
    // multiple instances of this module (or different modules entirely)
    // can coexist without colliding. Ch. 3 — multi-module collision
    // warning. The uid suffix is regenerated on each refresh, so the
    // button always reflects the *current* requester.
    let row = Component::ActionRow(ActionRow {
        id: None,
        components: vec![Component::Button(Button {
            custom_id: Some(format!("stats:refresh:{}", requester_id)),
            disabled: false,
            emoji: None,
            id: None,
            label: Some("🔄 Refresh".to_owned()),
            sku_id: None,
            style: ButtonStyle::Secondary,
            url: None,
        })],
    });

    (embed, row)
}

// Match exact `<prefix>stats` (case-insensitive, ignoring outer whitespace).
fn is_stats_prefix(content: &str, prefix: &str) -> bool {
    let trimmed = content.trim();
    let Some(rest) = trimmed.strip_prefix(prefix) else {
        return false;
    };
    rest.trim().eq_ignore_ascii_case("stats")
}

// "3d 02h 15m 07s" for uptimes over a day, "02h 15m 07s" otherwise.
fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem_secs = secs % 60;

    if days > 0 {
        format!("{days}d {hours:02}h {mins:02}m {rem_secs:02}s")
    } else {
        format!("{hours:02}h {mins:02}m {rem_secs:02}s")
    }
}

// "1234567" → "1,234,567". Handles 0 correctly.
fn format_number(val: u64) -> String {
    let s = val.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    let offset = s.len() % 3;

    for (i, c) in s.chars().enumerate() {
        if i > 0 && (i == offset || (i > offset && (i - offset).is_multiple_of(3))) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn avatar_url_for(user: &User) -> Option<String> {
    match &user.avatar {
        Some(hash) => Some(format!(
            "https://cdn.discordapp.com/avatars/{}/{}.png?size=64",
            user.id, hash
        )),
        None => Some(format!(
            "https://cdn.discordapp.com/embed/avatars/{}.png",
            (user.id.get() >> 22) % 6
        )),
    }
}

// Read VmRSS from /proc/self/status on Linux. Returns None on other
// platforms — the embed and JSON both handle None gracefully. If you
// need cross-platform RSS, add a `sysinfo` crate dependency.
fn read_process_rss_mb() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let kb: f64 = rest.split_whitespace().next()?.parse::<f64>().ok()?;
                return Some(kb / 1024.0);
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_stats_prefix_matches_exact_command_case_insensitive() {
        assert!(is_stats_prefix("!stats", "!"));
        assert!(is_stats_prefix("  !STATS  ", "!"));
        assert!(!is_stats_prefix("!stats extra", "!"));
        assert!(!is_stats_prefix("?stats", "!"));
    }

    #[test]
    fn truncate_chars_respects_utf8_boundaries() {
        assert_eq!(truncate_chars("hello", 10), "hello");
        assert_eq!(truncate_chars("héllo world", 6), "héllo…");
        assert_eq!(truncate_chars("abc", 0), "");
    }
}
