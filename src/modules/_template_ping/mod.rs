// A minimal working module. Copy the folder, change two things, run it.
//
//   cp -r src/modules/_template_ping src/modules/my_ping_mod
//   # edit manifest.id below -> "my_ping_mod"
//   cp .env.example .env   # fill in BOT_ID, BOT_TOKEN, LOG_CHANNEL_ID
//
// Then `cargo run --release`. Type `!ping` in a channel the bot can see,
// or pick `/ping` from Discord's slash command menu. Either way the bot
// replies "Pong!".
//
// Heads up on the slash command: Discord takes up to an hour to propagate
// *global* slash commands. While iterating, switch the tuple in
// slash_commands() from `None` to `Some(guild_id)` — guild commands show
// up instantly (see the comment there).
//
// This file walks through the basics:
//   - declaring your module & its bot (manifest)
//   - listening to the event bus (start)
//   - registering a slash command (slash_commands)
//   - handling the /ping interaction
//   - mounting a small HTTP route (routes)
//
// The full handbook lives at docs/SHELL_GUIDE.md — the comments below
// point you at the chapter that goes deeper on each piece.

use std::num::NonZeroU64;

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use twilight_cache_inmemory::ResourceType;
use twilight_gateway::{Event, EventTypeFlags, Intents};
use twilight_model::application::command::Command;
use twilight_model::application::interaction::{InteractionData, InteractionType};
use twilight_model::http::interaction::{
    InteractionResponse, InteractionResponseData, InteractionResponseType,
};
use twilight_model::id::{
    marker::{ChannelMarker, GuildMarker, UserMarker},
    Id,
};

use crate::shell::config::ModuleEnv;
use crate::shell::context::ShellHandle;
use crate::shell::module::{
    BotDeclaration, BoxFuture, CommandDescriptor, ModuleError, ModuleManifest, ShellModule,
};

// build.rs discovers this function at compile time. Folders that start
// with `_` (like `_template_ping`) are skipped, which is why this template
// stays dormant until you copy it to `src/modules/<name>/`.
// See Ch. 2, "How build.rs Auto-Discovery Works".
pub fn create() -> Box<dyn ShellModule> {
    Box::new(TemplateModule)
}

pub struct TemplateModule;

// Response shape for GET /guilds/{guild_id} below.
// `guild_id` is a String on purpose — Discord snowflakes exceed JS's
// 2^53-1 Number safety limit. Serializing them as numbers works fine
// for curl but silently corrupts the value in a Next.js / React client.
// See Ch. 7, "Mandatory Axum 0.8 Module Rules" #4.
#[derive(Serialize)]
struct GuildStatus {
    guild_id: String,
    cached_channels: usize,
}

impl ShellModule for TemplateModule {
    // Called once at boot, synchronously. Everything returned here tells
    // the shell which Discord bot to connect, which events to receive,
    // and what to keep in the in-memory cache. Returning Err fails the
    // *whole* shell — not just this module. See Ch. 3, "Boot Lifecycle".
    fn manifest(&self, env: &ModuleEnv) -> Result<ModuleManifest, ModuleError> {
        let bot_id: Id<UserMarker> = env.parse_id("BOT_ID")?;
        let token = env.require("BOT_TOKEN")?.to_owned();
        // Validate required module config at boot so routes() never mounts for a broken module.
        let _: Id<ChannelMarker> = env.parse_id("LOG_CHANNEL_ID")?;

        Ok(ModuleManifest {
            // Must exactly match the folder name. While you're still
            // working under `_template_ping`, build.rs ignores this
            // whole folder so the mismatch doesn't matter — but the
            // moment you copy to `src/modules/my_ping_mod/`, this needs
            // to be `"my_ping_mod"` or boot fails with IdMismatch.
            // See Ch. 3, "Boot Validation Rules".
            id: "template_mod",
            name: "Ping Template",
            version: "0.1.0",
            bots: vec![BotDeclaration {
                bot_id,
                token,
                // MESSAGE_CONTENT is a privileged intent — you have to
                // flip it on in Discord's Developer Portal (Bot ->
                // Privileged Gateway Intents), otherwise MESSAGE_CREATE
                // arrives with an empty content field and `!ping` never
                // matches. INTERACTION_CREATE is not intent-gated — it
                // just needs to be in event_types below.
                intents: Intents::GUILDS | Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT,
                // Pre-decode filter: skip JSON parsing entirely for events
                // we don't care about. Cheaper than decode-then-drop.
                // We need INTERACTION_CREATE in addition to MESSAGE_CREATE
                // because slash commands arrive as InteractionCreate events,
                // not MessageCreate.
                // See Ch. 3, "Pre-Decode Event Filtering".
                event_types: EventTypeFlags::MESSAGE_CREATE | EventTypeFlags::INTERACTION_CREATE,
                // What the in-memory cache keeps for this bot. GUILD +
                // CHANNEL is the minimum the HTTP route below needs.
                // Add MEMBER or ROLE only when you actually read them —
                // every ResourceType adds RAM per guild, and MEMBER at
                // scale is the classic OOM killer.
                cache_resources: ResourceType::GUILD | ResourceType::CHANNEL,
            }],
        })
    }

    // Metadata only — the shell doesn't dispatch anything based on this.
    // `!ping` is matched by hand in start() below. This descriptor feeds
    // /help modules, dashboards (`GET /api/v1/modules`), and any future
    // permission layer. `supports_slash: true` because we actually
    // register a slash command in slash_commands() below — metadata and
    // reality are in sync.
    fn commands(&self) -> Vec<CommandDescriptor> {
        vec![CommandDescriptor {
            name: "ping",
            description: "Check if the bot is alive",
            supports_slash: true,
            supports_prefix: true,
            default_allow: true,
        }]
    }

    // Discord only knows about `/ping` if you register it here. The shell
    // sends PUT /commands on the first READY event per bot, using what
    // this function returns. Tuple format: (bot_id, guild_id, Command).
    //
    //   guild_id = None        -> global command (visible in every guild
    //                             the bot is in; up to 1 hour to propagate)
    //   guild_id = Some(gid)   -> guild-scoped (visible in that guild
    //                             instantly — what you want for dev)
    //
    // Since `/ping` is the whole template, we use `None` (global). For
    // faster iteration, add a DEV_GUILD_ID to your .env and switch the
    // tuple below to `Some(dev_guild_id)`.
    //
    // See Ch. 3, "Boot Validation Rules" (DuplicateSlashCommand) — two
    // modules can't register the same slash command name per (bot, guild).
    fn slash_commands(
        &self,
        env: &ModuleEnv,
    ) -> Vec<(Id<UserMarker>, Option<Id<GuildMarker>>, Command)> {
        let Ok(bot_id) = env.parse_id("BOT_ID") else {
            return Vec::new();
        };

        // Twilight 0.18's Command struct has ~15 fields — a few are
        // deprecated (`dm_permission`), a couple are newer (`contexts`,
        // `integration_types`), `nsfw` is `Option<bool>` rather than
        // `bool`, and there's no `Default` impl to fill in the gaps.
        // Constructing it by hand means tracking all of those across
        // Twilight upgrades.
        //
        // serde_json is already a dependency, so we deserialize a
        // minimal JSON payload instead — the same wire shape Discord
        // itself uses. If this starts failing after a Twilight upgrade,
        // the missing field is named in the error message.
        //
        // For bigger modules with multiple commands, `cargo add
        // twilight-util@0.18 --features builder` gives you a
        // CommandBuilder with named setters — see Ch. 2, "Optional
        // Crates Modules Often Add".
        let ping: Command = serde_json::from_value(serde_json::json!({
            "name": "ping",
            "description": "Check if the bot is alive",
            "type": 1,     // ChatInput == CommandType::ChatInput
            "version": "1"
        }))
        .expect("valid /ping Command JSON");

        vec![(bot_id, None, ping)]
    }

    // Optional HTTP route under /api/v1/<module_id>/*. The shell mounts
    // it with Bearer auth automatically — you don't add auth yourself.
    // Handlers can use any of the ShellHandle getters (cache, pg, redis,
    // sqlite, ...). See Ch. 7 for the full guide.
    fn routes(&self, shell: ShellHandle, env: ModuleEnv) -> Option<Router> {
        // BOT_ID was validated in manifest() (which runs first), so this
        // is guaranteed to parse. The `.ok()?` is belt-and-suspenders.
        let bot_id: Id<UserMarker> = env.parse_id("BOT_ID").ok()?;

        // Axum 0.8 uses `/{param}`, not `/:param`. `.with_state(...)`
        // must be the last call — it finalizes the router type to
        // Router<()>, which is what routes() returns. See Ch. 7.
        let router = Router::new()
            .route("/guilds/{guild_id}", get(get_guild_status))
            .with_state((shell, bot_id));

        Some(router)
    }

    // The main loop. Spawned as its own Tokio task after routes(). Err
    // here stops *this module only* (Critical notice on the NoticeBoard);
    // other modules and bots stay online. Ok(()) early is fine for a
    // setup-only module that doesn't listen for events.
    // See Ch. 3, "Boot Lifecycle" step 5.
    fn start(
        &self,
        shell: ShellHandle,
        env: ModuleEnv,
    ) -> BoxFuture<'static, Result<(), ModuleError>> {
        Box::pin(async move {
            let my_bot_id: Id<UserMarker> = env.parse_id("BOT_ID")?;

            // Used only as a tracing correlation field on error logs —
            // the bot does NOT send to this channel. If you'd like error
            // reports in Discord, add `http.create_message(log_channel_id)`
            // in the error branches below.
            let log_channel_id: Id<ChannelMarker> = env.parse_id("LOG_CHANNEL_ID")?;

            // Subscribe before anything else — events that arrive while
            // we're still setting up won't be missed. ShellEvent is
            // { bot_id, event: Arc<Event> }, zero-copy across subscribers.
            let mut rx = shell.subscribe();
            let mut shutdown = shell.shutdown_signal();

            loop {
                // INVARIANT #10: check the flag before awaiting. If
                // shutdown is already `true` when you enter, `.changed()`
                // never fires — this pre-check catches that case.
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
                                // Filter synchronously (nanoseconds) —
                                // INVARIANT #4: never .await inside
                                // rx.recv(). Any I/O must be spawned or
                                // pushed to a PriorityDispatcher, or you
                                // stall the whole bus for every module.
                                if ev.bot_id != my_bot_id {
                                    continue;
                                }

                                // Event::MessageCreate(m) — m: &MessageCreate
                                // which Derefs to Message, so m.content,
                                // m.author, m.channel_id all work directly.
                                // The inner field is m.message, NOT m.0.
                                // See Ch. 4 §6, Twilight 0.18 Quirks #1.
                                match ev.event.as_ref() {
                                    Event::MessageCreate(m) => {
                                        // Standard Discord bot hygiene:
                                        // don't reply to other bots (or to
                                        // ourselves if some module ever
                                        // emits "!ping").
                                        if m.author.bot {
                                            continue;
                                        }
                                        if m.content != "!ping" {
                                            continue;
                                        }

                                        // Fire off the reply in a spawn so
                                        // we're back to rx.recv() before
                                        // the HTTP round-trip starts. For
                                        // a fast POST like this, plain
                                        // tokio::spawn is fine — for slow
                                        // work (image render, external API)
                                        // use a PriorityDispatcher so
                                        // shutdown can drain it. See Ch. 6.
                                        let shell_bg = shell.clone();
                                        let reply_channel = m.channel_id;
                                        tokio::spawn(async move {
                                            let res = shell_bg
                                                .execute(my_bot_id, |http| async move {
                                                    http.create_message(reply_channel)
                                                        .content("Pong!")
                                                        .await
                                                })
                                                .await;

                                            if let Err(err) = res {
                                                tracing::error!(
                                                    error = %err,
                                                    %log_channel_id,
                                                    "!ping reply failed"
                                                );
                                            }
                                        });
                                    }

                                    Event::InteractionCreate(ic) => {
                                        let interaction = &ic.0;

                                        // In Twilight 0.18, autocomplete and
                                        // slash command execution BOTH carry
                                        // InteractionData::ApplicationCommand —
                                        // there is no `Autocomplete` data
                                        // variant. Distinguish via
                                        // interaction.kind. Without this check
                                        // an autocomplete callback would land
                                        // in the /ping handler and reply with
                                        // "Pong!", which Discord rejects.
                                        // See Ch. 4 §6, Quirks #4.
                                        if interaction.kind
                                            != InteractionType::ApplicationCommand
                                        {
                                            continue;
                                        }

                                        let Some(InteractionData::ApplicationCommand(data)) =
                                            &interaction.data
                                        else {
                                            continue;
                                        };

                                        // data.name is the command name —
                                        // compare to `/ping` we registered
                                        // in slash_commands(). For multiple
                                        // commands, this is your dispatch
                                        // point: if/else or a match on
                                        // data.name.as_str().
                                        if data.name.as_str() != "ping" {
                                            continue;
                                        }

                                        // Need an HTTP client to respond.
                                                                                // `shell.http()` returns the direct
                                                                                // Twilight client — correct for
                                                                                // interaction responses, which have
                                                                                // a hard 3-second deadline and should
                                                                                // bypass the circuit breaker. See Ch. 4 §4.
                                        let Some(http) = shell.http(my_bot_id) else {
                                            continue;
                                        };

                                        // Extract everything we need before
                                        // the spawn. `data` is borrowed from
                                        // `interaction`, so we can't carry
                                        // the borrow across a spawn boundary
                                        // — copy out what we need first.
                                        let app_id = interaction.application_id;
                                        let inter_id = interaction.id;
                                        let token = interaction.token.clone();
                                        let http_bg = http.clone();

                                        // For a fast reply like "Pong!" we
                                        // can respond inline (spawned, of
                                        // course). For anything that does
                                        // I/O — a DB lookup, external API —
                                        // use the 1.5s auto-defer pattern
                                        // instead: respond with DEFERRED,
                                        // then follow up with update_response
                                        // once the work finishes. See Ch. 4 §6,
                                        // "1.5s Auto-Defer Pattern".
                                        tokio::spawn(async move {
                                            // InteractionClient wants a
                                            // local binding — chaining
                                            // `.update_response()` on the
                                            // return value errors out. See
                                            // Ch. 4 §6, Quirks #5.
                                            let client = http_bg.interaction(app_id);

                                            let response = InteractionResponse {
                                                kind: InteractionResponseType::ChannelMessageWithSource,
                                                data: Some(InteractionResponseData {
                                                    content: Some("Pong!".to_owned()),
                                                    ..Default::default()
                                                }),
                                            };

                                            if let Err(err) = client
                                                .create_response(inter_id, &token, &response)
                                                .await
                                            {
                                                tracing::error!(
                                                    error = %err,
                                                    "failed to reply to /ping"
                                                );
                                            }
                                        });
                                    }

                                    // Everything else we asked for in
                                    // event_types but don't care about in
                                    // this template (e.g. GUILD_CREATE
                                    // from cache sync). Ignore silently.
                                    _ => {}
                                }
                            }

                            // INVARIANT #5: never panic on lag. The bus
                            // drops the oldest events for a slow receiver
                            // and reports how many were missed. Log + go.
                            Err(RecvError::Lagged(missed)) => {
                                tracing::warn!(missed, "event listener lagged");
                            }

                            // The shell dropped the sender — clean exit.
                            Err(RecvError::Closed) => break,
                        }
                    }
                }
            }

            // Any per-module state that needs flushing goes here. Keep it
            // short — the shell's 10-second shutdown window covers this
            // plus every other module's drain. Aim for under 3s. Ch. 8 §1.
            Ok(())
        })
    }
}

// GET /api/v1/template_mod/guilds/{guild_id} — the shell mounts this under
// the module_id prefix automatically, so we don't include it here.
//
// Path<NonZeroU64> rejects `0` with a 400 before the handler even runs.
// Discord guild IDs are always non-zero, and Id::new(0) would panic —
// this is the idiomatic way to guard against it. See Ch. 7.
async fn get_guild_status(
    State((shell, bot_id)): State<(ShellHandle, Id<UserMarker>)>,
    Path(guild_id): Path<NonZeroU64>,
) -> Json<GuildStatus> {
    let gid = Id::new(guild_id.get());

    // Cache lookup — the guard situation is subtle:
    //   shell.cache(bot_id)    -> Option<Arc<InMemoryCache>>
    //   c.guild_channels(gid)  -> Option<Reference<...>>  <- DashMap guard!
    //   .map(|set| set.len())  -> Option<usize>           <- guard dropped here
    //   .unwrap_or(0)          -> usize
    // No .await between acquiring the guard and letting it go, so no
    // deadlock risk. This exact pattern is what Ch. 4 §2 shows.
    let cached_channels = shell
        .cache(bot_id)
        .and_then(|c| c.guild_channels(gid).map(|set| set.len()))
        .unwrap_or(0);

    Json(GuildStatus {
        guild_id: guild_id.get().to_string(),
        cached_channels,
    })
}
