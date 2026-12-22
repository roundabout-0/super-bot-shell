# The `super_bot` Shell Handbook

> **Audience:** Rust Developers & AI Coding Agents  
> **Scope:** Everything required to understand, configure, test, deploy, and build production modules on top of the `super_bot` shell—without modifying `src/shell/`.

---

## Table of Contents

1. [Chapter 1 — Mental Model & Architecture](#chapter-1--mental-model--architecture)
2. [Chapter 2 — Project Layout, Dependencies, Auto-Discovery & Configuration](#chapter-2--project-layout-dependencies-auto-discovery--configuration)
3. [Chapter 3 — The `ShellModule` Contract, Lifecycle & Gateway Rules](#chapter-3--the-shellmodule-contract-lifecycle--gateway-rules)
4. [Chapter 4 — The `ShellHandle` Runtime API, REST Breaker & Twilight 0.18 Quirks](#chapter-4--the-shellhandle-runtime-api-rest-breaker--twilight-018-quirks)
5. [Chapter 5 — Persistence Layer (`PostgreSQL`, `Redis`, `WAL SQLite` & Blocking CPU Work)](#chapter-5--persistence-layer-postgresql-redis-wal-sqlite--blocking-cpu-work)
6. [Chapter 6 — Built-In Services (`ModuleCache` & `PriorityDispatcher`)](#chapter-6--built-in-services-modulecache--prioritydispatcher)
7. [Chapter 7 — Modular HTTP API Gateway (`Axum 0.8`)](#chapter-7--modular-http-api-gateway-axum-08)
8. [Chapter 8 — Production Deployment, Multi-VPS Scaling, Shutdown & Testing](#chapter-8--production-deployment-multi-vps-scaling-shutdown--testing)
9. [Chapter 9 — Testing Modules, Concurrency Invariants & Complete Starter Skeleton](#chapter-9--testing-modules-concurrency-invariants--complete-starter-skeleton)
10. [Chapter 10 — Strict Rules & Troubleshooting](#chapter-10--strict-rules--troubleshooting)

---

## Chapter 1 — Mental Model & Architecture

### What the Shell Is
`super_bot` is a **headless, multi-tenant Discord runtime shell** built on **Tokio**, **Twilight (`0.18`)**, and **Axum (`0.8`)**.

Think of the shell as an **operating system kernel** for Discord bots:
* It owns all low-level infrastructure: WebSocket shard loops, Discord `InMemoryCache`, route-bucket REST rate limits, anti-ban circuit breakers, PostgreSQL/Redis/SQLite pools, an authenticated HTTP API server, a runtime notice board, and graceful `SIGINT`/`SIGTERM` shutdown.
* **Feature modules** live as self-contained folders inside `src/modules/<module_name>/`. They implement one trait (`ShellModule`), declare what they need, receive a shared `ShellHandle`, and run independently.
* The shell has **minimal hardcoded knowledge**: it reserves only three built-in API route IDs (`health`, `modules`, `notices`). Everything else is discovered at compile time—delete a module folder from `src/modules/` and run `cargo build` with zero edits to `src/shell/` or `src/main.rs`.

### Core Capabilities
1. **Multi-Bot Consolidation:** Run 1 to 20+ independent Discord Bot IDs inside one lightweight binary (measured at ~6.2 MB private memory / ~22.6 MB working set in a `--release` Windows x64 build with 1 active bot & module).
2. **Automatic Bot Deduplication:** If multiple modules share the same `BotID`, the shell opens **one** WebSocket connection, **one** HTTP client, **one** isolated `InMemoryCache`, and merges their `Intents`, `EventTypeFlags`, `ResourceType`s, and slash commands atomically.
3. **Cross-Bot Orchestration:** Any module can listen for an event on **Bot A** and immediately reply, log an embed, or assign a role via **Bot B** or **Bot C**.
4. **Zero-Copy Event Bus:** Incoming events are decoded once and shared across all modules as `Arc<Event>` without deep cloning.
5. **Horizontal Scaling:** Move selected `src/modules/<feature>/` folders (with their `.env` files) onto a 2nd VPS and rebuild—no code refactoring required. *(To split shards of the same `BotID` across multiple VPSes, see `SHARDS_<BOT_ID>` and `DISCORD_REST_PROXY_URL` in Chapter 8 §4.)*

### High-Level Runtime Architecture

```text
           [ DISCORD GATEWAY & REST ]                   [ EXTERNAL DASHBOARD ]
                ▲               │                                  │
    Per-Bot     │               │ Per-Bot WebSocket                │ HTTPS + Bearer
    Twilight    │               │ (Filtered EventTypeFlags)        ▼ /api/v1/<mod>/*
┌───────────────┴───────────────▼──────────────────────────────────┴────────────────────┐
│                                  THE SHELL (src/shell/)                               │
│                                                                                       │
│  1. build.rs: Auto-discovers src/modules/<name>/mod.rs (ignores '_' & '.' prefixes)   │
│  2. Config:   Root .env -> ShellConfig | modules/<id>/.env -> isolated ModuleEnv      │
│  3. Registry: Deduplicates BotIDs, validates tokens, merges flags & slash commands    │
│  4. RestPool: 1 twilight_http::Client + atomic CircuitBreaker per unique BotID        │
│  5. Gateway:  1 InMemoryCache + autosharded Shard(s) per unique BotID                 │
│               └─ Strict Order: cache.update(&event) ──► broadcast(ShellEvent)         │
│  6. Storage:  Default + Named PgPools | RedisPools | Path-deduplicated WAL SQLite     │
│  7. Services: ModuleCache<K, V> (TTL + atomic upsert) & PriorityDispatcher<J>         │
│  8. Notices:  NoticeBoard stress signals + colored banners -> GET /api/v1/notices     │
│  9. Api:      Axum 0.8 (/api/v1/health, /modules, /notices, /<module_id>/*)           │
└────────────┬──────────────────────────────┬──────────────────────────────┬────────────┘
             │                              │                              │
             │ ShellHandle + ModuleEnv      │ ShellHandle + ModuleEnv      │
             ▼                              ▼                              ▼
    [src/modules/mod_a]            [src/modules/mod_b]            [src/modules/mod_c]
```

---

## Chapter 2 — Project Layout, Dependencies, Auto-Discovery & Configuration

### Directory Structure

```text
super-bot-shell/
├── .env                    # Global infra configuration (never committed)
├── .env.example            # Committed template for root .env
├── build.rs                # Compile-time module auto-discovery script
├── Cargo.toml              # Rust Edition 2021 dependencies
├── data/                   # Runtime SQLite WAL databases (auto-created)
├── docs/                   # Developer documentation (including SHELL_GUIDE.md)
└── src/
    ├── main.rs             # Entrypoint: rustls CryptoProvider init, tracing, shell::run
    ├── shell/              # Headless shell core (for shell PRs only, not module features)
    │   ├── mod.rs          # Boot orchestrator & 10s graceful shutdown
    │   ├── config.rs       # ShellConfig & isolated ModuleEnv loader
    │   ├── module.rs       # ShellModule trait, ModuleManifest, BotDeclaration
    │   ├── registry.rs     # BotID deduplication, flag merging, command catalog
    │   ├── gateway.rs      # Autosharded Discord Gateway & broadcast bus
    │   ├── rest.rs         # Per-BotID REST pool, retries & anti-ban breaker
    │   ├── api.rs          # Axum 0.8 HTTP API server & Bearer auth middleware
    │   ├── notices.rs      # Universal NoticeBoard (stress signals)
    │   ├── context.rs      # ShellHandle (interface passed to all modules)
    │   ├── storage.rs      # Default & named Postgres, Redis & WAL SQLite pools
    │   └── services/       # Reusable generic primitives for modules
    │       ├── mod.rs
    │       ├── cache.rs        # ModuleCache<K, V>
    │       └── backpressure.rs # PriorityDispatcher<J>
    └── modules/            # Drop-in module workspace
        └── _template_ping/      # Ignored by build.rs (leading '_')
```

### Built-In Dependencies vs Optional Module Crates
**Already in `Cargo.toml` (Ready to `use` immediately):**
* Async & HTTP: `tokio` (`full`), `axum` (`0.8`), `tower-http` (`cors`, `trace`), `serde` (`derive`), `serde_json`
* Discord: `twilight-gateway` (`0.18`), `twilight-http` (`0.18`), `twilight-cache-inmemory` (`0.18`), `twilight-model` (`0.18`)
* Persistence: `sqlx` (`0.8`, `runtime-tokio`, `tls-rustls`, `postgres`, `default-features = false`), `rusqlite` (`bundled`), `deadpool-redis`
* Config & Logs: `dotenvy`, `tracing`, `tracing-subscriber` (`env-filter`), `rustls` (`ring` provider installed at boot in `main.rs`)

**Optional Crates Modules Often Add:**
* `cargo add twilight-interactions@0.18` — Strongly-typed `#[derive(CommandModel, CreateCommand)]` slash commands
* `cargo add twilight-util@0.18 --features builder` — Ergonomic `EmbedBuilder`, `CommandBuilder`, `SubCommandBuilder`, `StringBuilder`
* `cargo add futures-util@0.3` — If a module opens a dedicated Redis Pub/Sub stream

> **Cargo Constraint:** Because `rusqlite` (`bundled`) and `sqlx-sqlite` conflict over `libsqlite3-sys`, `sqlx` MUST keep `default-features = false` with **only** `postgres` enabled. Use `shell.sqlite()` for SQLite and `shell.pg()` for PostgreSQL.

### How `build.rs` Auto-Discovery Works
On every build, `build.rs` scans `src/modules/` in alphabetical folder order:
1. **Ignored Directories & Selection:** `commons` and any directory starting with **`_`** or **`.`** (such as `_template`, `_template_ping`, `_shared`, or a temporarily disabled `_xp`) are skipped completely. Active modules can also be filtered via `.modules.toml` (managed by `build.ps1`) or the `SUPER_BOT_MODULES` environment variable (`all`, `none`, or comma-separated names; env overrides `.modules.toml`).
2. **Directories Without `mod.rs`:** Skipped silently.
3. **Invalid Folder Names:** Module folder names must be valid **non-keyword** Rust identifiers (`[A-Za-z_][A-Za-z0-9_]*`, not `match`, `type`, `async`, `mod`, etc.). **Note:** Folders with hyphens (`my-module`) fail the identifier check or should use `snake_case` (`my_module`).
4. **Module Entrypoint:** `<name>/mod.rs` must expose `pub fn create() -> Box<dyn crate::shell::module::ShellModule>`.
5. **Zero-Module Safety:** If `src/modules/` has zero active modules, `build.rs` emits an empty list and the shell boots cleanly in idle/API mode.
6. **Adding Shared Helper Code:** If you want shared helpers across your private modules (like `commons`), place them in `src/modules/_commons/` (ignored by `build.rs` via `_`) or `src/commons/` and add `mod commons;` in `src/main.rs`.

### Two-Tier Isolated `.env` System
Never load module `.env` files into process-global `std::env` (keys like `BOT_TOKEN` would overwrite each other).

#### Tier 1: Root `.env` (`ShellConfig`)
Loaded **once** in `main()` before spawning tasks (`dotenvy::dotenv()`). Root `.env` syntax errors log a warning and abort loading remaining lines, failing fast on required keys.
> **Dotenv Rule:** Always wrap values containing spaces in quotes (e.g., `GUILD_NAME="My Gaming Server"`). Unquoted spaces break `dotenvy` parsing.

| Key | Default | Description |
|---|---|---|
| `RUST_LOG` | `info,twilight_gateway=info,sqlx=warn` | Tracing log filter |
| `GUILD_NAME` | `"My Server"` | Convenience metadata returned by `shell.guild_name()` (not used internally by the shell) |
| `DATABASE_URL` | `None` (disabled) | Default PostgreSQL URI (`shell.pg()`) |
| `PG_MAX_CONNECTIONS` | `20` (clamped `1..=200`) | Max connections for default `PgPool` (and fallback for named pools) |
| `DATABASE_URL_<NAME>` | `None` | Named Postgres pool (e.g. `DATABASE_URL_LOGS` ➔ `shell.pg_named("logs")`) |
| `PG_MAX_CONNECTIONS_<NAME>` | `PG_MAX_CONNECTIONS` | Optional max connections for named Postgres pool `<NAME>` |
| `REDIS_URL` | `None` (disabled) | Default Redis/Memurai URI (`shell.redis()`) |
| `REDIS_URL_<NAME>` | `None` | Named Redis pool (e.g. `REDIS_URL_CACHE` ➔ `shell.redis_named("cache")`) |
| `SQLITE_PATH` | `./data/shell.db` | Default SQLite WAL file (`shell.sqlite()`) |
| `SQLITE_PATH_<NAME>` | `None` | Named SQLite WAL file (e.g. `SQLITE_PATH_VOICE` ➔ `shell.sqlite_named("voice")`) |
| `API_ENABLED` | `true` | Enables/disables the Axum HTTP server |
| `API_BIND` | `127.0.0.1:5566` | Socket address for Axum HTTP server |
| `API_SECRET` | *(Required if `API_ENABLED=true`)* | Bearer token for `/api/v1/*` |
| `CORS_ORIGINS` | *(empty — disabled)* | Comma-separated allowed origins (or `*`) |
| `MODULES_DIR` | `None` | Optional strict directory override for module `.env` files |
| `BROADCAST_CAPACITY` | `4096` (`64..=1_048_576`) | Event bus ring buffer size (clamped with warning if out of range) |
| `SHARDS` | `None` (auto-all) | Global shard slice: `all`, `auto`, `none`, `start..end`, or `start..end/total` |
| `SHARDS_<BOT_ID>` | Inherits `SHARDS` | Per-bot shard slice override (numeric `BotID` suffix) |
| `DISCORD_REST_PROXY_URL` | `None` (direct HTTPS) | Global `twilight-http-proxy` URL (`http(s)://host[:port]`, **no path/query/auth**) |
| `DISCORD_REST_PROXY_URL_<BOT_ID>` | Inherits global proxy | Per-bot `twilight-http-proxy` URL override |

*(Named pool suffixes are normalized to lowercase, and `"default"` is reserved—setting `DATABASE_URL_DEFAULT` fails config validation, while calling `shell.pg_named("default")` safely returns `shell.pg()`.)*

#### Tier 2: Per-Module `.env` (`ModuleEnv`)
Parsed into an isolated `Arc<HashMap<String, String>>` per module.

**Lookup Order for module `<id>`:**
1. If `MODULES_DIR` is set in root `.env`: checks **only** `<MODULES_DIR>/<id>/.env` (strict mode—no fallback to dev paths!). If the file is missing and `manifest()` calls `env.require(...)`, the shell **fails fast at boot** with `MissingEnv` rather than silently skipping a potentially security-critical module.
2. Otherwise checks `./modules/<id>/.env` (standalone release binary layout).
3. Otherwise checks `./src/modules/<id>/.env` (`cargo run` dev layout).

**`ModuleEnv` API:**
* `env.module_id() -> &str`
* `env.get(key) -> Option<&str>` *(trimmed; returns `None` if missing/blank)*
* `env.require(key) -> Result<&str, ConfigError>`
* `env.parse::<T>(key) -> Result<T, ConfigError>` *(`T: FromStr, T::Err: Display`)*
* `env.parse_id::<Marker>(key) -> Result<Id<Marker>, ConfigError>` *(takes marker type like `UserMarker`; panic-safe `NonZeroU64`; rejects `"0"` and non-digits)*
* `env.parse_or::<T>(key, default: T) -> T` *(`T: FromStr`)*

`ConfigError` variants: `MissingEnv(String)`, `InvalidValue { key, reason }`, `Io(std::io::Error)`, `Dotenv(dotenvy::Error)`.

---

## Chapter 3 — The `ShellModule` Contract, Lifecycle & Gateway Rules

### `ShellModule` Trait (`src/shell/module.rs`)
Every module folder exposes `pub fn create() -> Box<dyn ShellModule>`:

```rust
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type ModuleError = Box<dyn Error + Send + Sync>;

pub trait ShellModule: Send + Sync {
    fn manifest(&self, env: &ModuleEnv) -> Result<ModuleManifest, ModuleError>;

    fn commands(&self) -> Vec<CommandDescriptor> { Vec::new() }

    fn slash_commands(
        &self,
        _env: &ModuleEnv,
    ) -> Vec<(Id<UserMarker>, Option<Id<GuildMarker>>, Command)> {
        Vec::new()
    }

    fn routes(&self, _shell: ShellHandle, _env: ModuleEnv) -> Option<axum::Router> {
        None
    }

    fn start(&self, shell: ShellHandle, env: ModuleEnv) -> BoxFuture<'static, Result<(), ModuleError>>;
}
```

### Boot Lifecycle, Call Order & Error Semantics (`src/shell/mod.rs`)
Understanding the exact boot sequence prevents state bugs:
1. **Storage Init (`StoragePools::init`):** Connects PostgreSQL/Redis and starts SQLite WAL workers **before** any module runs. If `SQLITE_PATH` or `DATABASE_URL` fails, the shell fails fast at boot.
2. **Manifest & Registry Pass (`manifest()`, `commands()`, `slash_commands()`):** Synchronous boot validation. Notice these take `&ModuleEnv`. Any `Err` returned from `manifest()` or `BotRegistry` **fails the entire shell fast at boot**.
3. **Gateway Runtime Starts (`GatewayRuntime::start`):** Shards connect and broadcast onto `event_tx`.
4. **Routes Mounted (`routes(shell, env)`):** Called **synchronously once at boot before any `start()` task is spawned**. Takes owned `ShellHandle` and owned `ModuleEnv` (so handlers can keep config across `.await`).
5. **Module Tasks Spawned (`start(shell, env)`):** Each module's `start()` future is spawned onto Tokio as an independent task (`tokio::spawn`).
   * **Returning `Err(err)` from `start()`:** Does **NOT** crash or restart the shell! The shell catches the error, emits a `Critical` notice (`source = "module::<id>"`) on `NoticeBoard`, and stops only that module—all other modules and bots stay online.
   * **Returning `Ok(())` early from `start()`:** Logs `"Module stopped cleanly"` (completely valid for API-only or setup-only modules that don't run an event loop!).
   * **Sharing State Between `routes()` and `start()`:** Construct shared state (`ModuleCache`, `Arc<OnceLock<...>>`, `PriorityDispatcher`) **once** inside `create()` (stored on your module struct) or inside `routes()`, and clone the `Arc` handle into `start()`. **Never** create two separate `ModuleCache` instances inside `routes()` and `start()`.

### Key Struct Definitions

```rust
// Returned from manifest():
pub struct ModuleManifest {
    pub id: &'static str,      // MUST match folder name (case-sensitive!)
    pub name: &'static str,
    pub version: &'static str,
    pub bots: Vec<BotDeclaration>, // Empty vec![] is valid for API-only / DB-only modules!
}

pub struct BotDeclaration {
    pub bot_id: Id<UserMarker>,
    pub token: String,
    pub intents: Intents,
    pub event_types: EventTypeFlags,
    pub cache_resources: ResourceType,
}

// Returned from commands() — METADATA ONLY:
pub struct CommandDescriptor {
    pub name: &'static str,
    pub description: &'static str,
    pub supports_slash: bool,
    pub supports_prefix: bool,
    pub default_allow: bool,
}

// Exposed via shell.modules() (alphabetical by folder name) & GET /api/v1/modules:
pub struct ModuleSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub bot_ids: Vec<String>,
}

// Exposed via shell.commands():
pub struct CommandSummary {
    pub module_id: String,
    pub name: String,
    pub description: String,
    pub supports_slash: bool,
    pub supports_prefix: bool,
    pub default_allow: bool,
}
```

> **Why `CommandDescriptor` & `default_allow` Exist (Intent & Future Contract):**  
> `commands()` is a standardized discovery contract so external `/help` modules, dashboards (`/api/v1/modules`), or an optional plug-in authorization module can inspect every command across all loaded modules without coupling modules to each other.  
> In the **standalone shell**, `src/shell/` intentionally does **not** enforce `default_allow` or dispatch prefix commands (`MessageCreate` is matched by your module). Instead, `default_allow` expresses the module author's recommended baseline (`false` = restricted/privileged by default; `true` = open by default) for any permission layer or dashboard built on top of `shell.commands()`.

### Boot Validation Rules (`BotRegistry`)
`register_manifest` checks in this exact order:
1. **`ReservedModuleId`:** Folder name cannot be `health`, `modules`, or `notices`.
2. **`IdMismatch`:** `manifest.id` must exactly match the folder name (`case-sensitive`).
3. **`DuplicateModule`:** Duplicate module IDs are rejected.
4. **`EmptyToken` / `TokenMismatch`:** Every `BotDeclaration` needs a non-empty token; modules sharing a `BotID` must supply byte-identical trimmed tokens.
5. **`EmptyCommandName` / `DuplicateCommand`:** `commands()` uses a **unified, case-insensitive namespace** across both slash and prefix commands—two modules cannot declare the same normalized command name.
6. **`DuplicateSlashCommand`:** `slash_commands()` checks uniqueness per `(BotID, Option<GuildID>)`. *(Global `None` and guild `Some(guild_id)` are separate scopes; registering the same slash command globally AND in a guild is allowed by Discord and the shell.)*

### Gateway Behavior, Flag Union & Multiple Modules on One `BotID`
1. **Bitwise Flag Merging:** Merging across modules sharing a `BotID` is a **bitwise union (`|`)** for `Intents`, `EventTypeFlags`, and `ResourceType`. A module cannot subtract flags requested by another module.
2. **Pre-Decode Event Filtering (`EventTypeFlags`):** `shard.next_event(wanted_flags)` drops unwanted JSON before deserialization. The shell always adds `READY | RESUMED` plus these sync events:

| Requested `ResourceType` | Auto-Added `EventTypeFlags` |
|---|---|
| Any non-empty `ResourceType` | `GUILD_CREATE \| GUILD_UPDATE \| GUILD_DELETE` |
| `ResourceType::VOICE_STATE` | `VOICE_STATE_UPDATE` |
| `ResourceType::CHANNEL` | `CHANNEL_CREATE \| CHANNEL_UPDATE \| CHANNEL_DELETE` |
| `ResourceType::ROLE` | `ROLE_CREATE \| ROLE_UPDATE \| ROLE_DELETE` |
| `ResourceType::MEMBER` | `MEMBER_ADD \| MEMBER_UPDATE \| MEMBER_REMOVE \| MEMBER_CHUNK` |
| `ResourceType::MESSAGE` | `MESSAGE_CREATE \| MESSAGE_UPDATE \| MESSAGE_DELETE \| MESSAGE_DELETE_BULK` |
| `ResourceType::PRESENCE` | `PRESENCE_UPDATE` |

*(Other `ResourceType`s like `USER`, `EMOJI`, `STICKER`, `STAGE_INSTANCE` only auto-add the `GUILD_*` trio above—include their update flags explicitly in `BotDeclaration.event_types` if needed.)*

3. **Token Validation & Fatal Shard Notices:**
   * If `http.gateway().authed()` returns **`401 Unauthorized`**, the shell emits a `Critical` notice (`shell::gateway`) and skips starting shards for that bot (other bots keep running!).
   * On transient network errors, it warns and falls back to `ShardId::ONE`.
   * If a shard terminates unexpectedly before shutdown (e.g., `4014 Disallowed Intents`), the shell emits a `Critical` notice.
4. **⚠️ Multi-Module `InteractionCreate` Collision Warning:**
   If Module A and Module B share the same `BotID`, **both** receive every `Event::InteractionCreate` for that bot on `shell.subscribe()`!
   * Only respond to slash commands *your* module owns (`cmd_data.name == "my_cmd"`).
   * Always namespace button/select/modal `custom_id`s with your module prefix (e.g. `"tickets:close:42"`, `"pulse:refresh"`). If two modules call `create_response` on the same interaction, Discord rejects the second with `400 Interaction has already been acknowledged`.

---

## Chapter 4 — The `ShellHandle` Runtime API, REST Breaker & Twilight 0.18 Quirks

`ShellHandle` is a cheap `Arc`-backed struct—clone it (`shell.clone()`) freely!

### Complete `ShellHandle` Method Reference

| Method | Return | When `None` / Failure |
|---|---|---|
| `shell.subscribe()` | `broadcast::Receiver<ShellEvent>` | Never fails; receives events sent *after* subscribing |
| `shell.shutdown_signal()` | `watch::Receiver<bool>` | Check `*rx.borrow()` at loop top before `.changed().await` |
| `shell.is_shutting_down()` | `bool` | Immediately `true` as soon as shutdown starts |
| `shell.http(bot_id)` | `Option<Arc<Client>>` | `None` only if `bot_id` was not declared by any module |
| `shell.execute(bot_id, op)` | `Result<T, ShellHttpError>` | Single attempt (safe for `POST`); `UnknownBot` or `CircuitOpen` if tripped |
| `shell.execute_idempotent(bot_id, op)` | `Result<T, ShellHttpError>` | Retries transient `5xx`/timeouts up to 3 total attempts (`GET`/`PUT`/`DELETE`) |
| `shell.cache(bot_id)` | `Option<Arc<InMemoryCache>>` | `None` only if `bot_id` was not declared |
| `shell.shard_sender(bot_id, gid)` | `Option<&MessageSender>` | `None` if unregistered **or** `401` skipped shards at boot; `None` `gid` returns shard `0` |
| `shell.shard_senders(bot_id)` | `&[MessageSender]` | Empty slice if unregistered or skipped; use to loop all shards for presence |
| `shell.shard_statuses()` | `Vec<ShardSnapshot>` | Sorted live telemetry for shards on this node (no built-in shell HTTP endpoint — expose it from your own module!) |
| `shell.pg()` | `Option<&PgPool>` | `None` if `DATABASE_URL` not set |
| `shell.pg_named(name)` | `Option<&PgPool>` | `None` if `DATABASE_URL_<NAME>` not set |
| `shell.redis()` | `Option<&deadpool_redis::Pool>` | `None` if `REDIS_URL` not set |
| `shell.redis_named(name)` | `Option<&deadpool_redis::Pool>` | `None` if `REDIS_URL_<NAME>` not set |
| `shell.sqlite()` | `&SqliteClient` | Guaranteed open at boot; `.call()` errors only on SQL errors/shutdown |
| `shell.sqlite_named(name)` | `Option<&SqliteClient>` | `None` if `SQLITE_PATH_<NAME>` not set |
| `shell.modules()` | `&[ModuleSummary]` | Alphabetical by module folder |
| `shell.commands()` | `&[CommandSummary]` | Registration order |
| `shell.emit_notice(...)` | `()` | Takes `impl Into<String>` for `source`, `title`, `message`, `recommendation` |
| `shell.notices()` | `Vec<ShellNotice>` | Snapshot of active notices |
| `shell.guild_name()` | `&str` | `GUILD_NAME` from root `.env` (default `"My Server"`) |

### 1. Event Loop, Lagging & Cache Synchronization
The shell calls `cache.update(&event)` **synchronously before** sending `ShellEvent { bot_id, event: Arc<Event> }`.
* Never `.await` inside `rx.recv()`. Filter synchronously, then `tokio::spawn` or `PriorityDispatcher::try_submit`.
* Handle `Err(RecvError::Lagged(missed))` by logging a warning and continuing. **If a module logs lag persistently**, it is doing too much synchronous work in its loop or needs higher `BROADCAST_CAPACITY` / `PriorityDispatcher` offloading.

### 2. Reading `InMemoryCache` Safely (`DashMap` Deadlock Prevention)
1. **NEVER hold a cache `Reference` guard across `.await`.**
2. **NEVER call a nested `cache.*` method while holding a collection guard** (`guild_roles`, `guild_channels`, `guild_members`). Copy IDs to a `Vec` and drop the collection guard first!

```rust
let role_names: Vec<String> = {
    if let Some(cache) = shell.cache(bot_id) {
        let ids: Vec<_> = cache
            .guild_roles(guild_id)
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default();
        ids.into_iter()
            .filter_map(|rid| cache.role(rid).map(|r| r.name.clone()))
            .collect()
    } else {
        Vec::new()
    }
};
```

### 3. Sending Gateway Commands (`shard_sender` vs `shard_senders`)
* Use `shell.shard_sender(bot_id, Some(guild_id))` for guild-targeted payloads (routed by `(guild_id >> 22) % shards`).
* Use `shell.shard_senders(bot_id)` to broadcast bot-wide presence across **every** shard of a multi-shard bot:
  ```rust
  for sender in shell.shard_senders(bot_id) {
      let _ = sender.command(&presence_payload);
  }
  ```

### 4. Discord REST: `shell.execute(...)` vs `shell.http(...)`
* `twilight_http::Client` enforces Discord route buckets, global 50 req/s limits, and `429 Retry-After` queues natively.
* **`shell.execute(bot_id, |http| ...)` (Default for `POST` / non-idempotent calls):**
  * Executes **once** (no automatic retries) under the shared-IP anti-ban circuit breaker.
* **`shell.execute_idempotent(bot_id, |http| ...)` (For `GET` / `PUT` / `DELETE`):**
  * Runs up to **`MAX_TOTAL_ATTEMPTS = 3`** (**1 initial attempt + up to 2 retries** with jittered backoff: `250ms + 0..100ms`, then `500ms + 0..100ms`) on `5xx`, `ErrorType::RequestTimedOut`, and `ErrorType::RequestCanceled`.
* **Anti-Ban `CircuitBreaker` (both methods):**
  * Scoped **per outbound IP / normalized proxy origin** (shared across bots using the same IP or proxy; host lowercased, default `:80`/`:443` stripped).
  * Tracks HTTP `401`, `403`, and surfaced `429` responses (excludes `404` and local `ErrorType::Unauthorized` refusals) in a monotonic **60-second true sliding window**.
  * At **150** invalid responses, opens for a **60-second** cooldown and emits a `Critical` notice on `NoticeBoard`. After cooldown, allows **one half-open recovery probe** (re-opens immediately on invalid response; closes on completion). Normal `429`s are still retried internally by Twilight's ratelimiter and only reach the breaker when surfaced.
  * Inspect inner errors via `ShellHttpError::Twilight(e)` -> `e.kind()`.
* **`shell.http(bot_id)` (Direct Client):**
  * Use for **Interaction Responses** (`create_response` / `update_response`), where Discord enforces a strict 3-second response deadline.

### 5. Stress Signals (`NoticeBoard`)
```rust
#[serde(rename_all = "lowercase")]
pub enum NoticeLevel { Info, Warn, Critical } // JSON: "info", "warn", "critical"

pub struct ShellNotice {
    pub source: String,
    pub level: NoticeLevel,
    pub title: String,
    pub message: String,
    pub recommendation: String,
    pub timestamp_unix: u64,
}
```
* **Dedup & Overflow:** A duplicate `(source, title)` removes the old entry and pushes the refreshed notice to the back. Storing more than `256` unique notices evicts the oldest **`Info`** first, then **`Warn`**, then **`Critical`**.
* `emit_notice` logs via `tracing` + prints an ANSI console banner synchronously under a nanosecond `RwLock`.

### 6. Twilight 0.18 Exact Quirks & 1.5s Auto-Defer Pattern
1. **`MessageCreate` (`Deref<Target = Message>`):** `Event::MessageCreate(m)` has field `m.message` (**NOT** `m.0`), and implements `Deref<Target = Message>`. Read message fields directly (`m.content`, `m.author.bot`, `m.channel_id`), and use `m.message.clone()` when you need an owned `Message`.
2. **`InteractionCreate`:** `Event::InteractionCreate(ic)` wraps `ic.0` (`Interaction`).
3. **`CachedGuild` & `CachedMember`:** `g.owner_id()`, `g.name()`, and `m.nick()` are **methods**, not fields.
4. **Slash vs Autocomplete:** Both carry `InteractionData::ApplicationCommand(cmd_data)`. Distinguish via `interaction.kind` (`InteractionType::ApplicationCommand` vs `InteractionType::ApplicationCommandAutocomplete`).
5. **`InteractionClient` lifetime:** Bind `let client = http.interaction(app_id);` to a local variable before chaining `.update_response(token).embeds(...)`.
6. **1.5s Auto-Defer Pattern:**
   ```rust
   let (tx, mut rx) = tokio::sync::oneshot::channel();
   tokio::spawn(async move { let _ = tx.send(work.await); });

   tokio::select! {
       res = &mut rx => {
           if let Ok((embed, components)) = res {
               // Send InteractionResponseType::ChannelMessageWithSource immediately
           }
       }
       _ = tokio::time::sleep(Duration::from_millis(1500)) => {
           // 1. Send DeferredChannelMessageWithSource (or DeferredUpdateMessage)
           // 2. Await rx.await -> client.update_response(&token).embeds(...)
       }
   }
   ```
7. **Discord Hard Limits:** Title `<= 256`, Description `<= 4096`, Field Name `<= 256`, Field Value `<= 1024`, Footer `<= 2048`, max 25 fields, embed total `<= 6000`; max 5 `ActionRow`s/msg, max 5 `Button`s/row, `custom_id <= 100` chars, max 25 `SelectMenuOption`s. Always truncate UTF-8 via `.char_indices()`.

---

## Chapter 5 — Persistence Layer (`PostgreSQL`, `Redis`, `WAL SQLite` & Blocking CPU Work)

### Schema Ownership & Database Migrations
The shell itself creates **zero** database tables and runs **zero** migrations at boot—feature modules own their own schemas:
* **SQLite (`shell.sqlite()`):** Run `CREATE TABLE IF NOT EXISTS ...` inside `start()` **before** calling `shell.subscribe()` so incoming events never race against missing tables.
* **PostgreSQL (`shell.pg()`):** Manage schemas via `sqlx migrate` or `CREATE TABLE IF NOT EXISTS` at startup before serving requests. *(If both `routes()` and `start()` touch Postgres tables, initialize tables idempotently or return `503 Service Unavailable` from routes until `start()` sets a `OnceLock<bool>` ready flag.)*

### 1. PostgreSQL (`shell.pg()` & `shell.pg_named(name)`)
* Optional (`None` if `DATABASE_URL` is omitted in root `.env`).
* Always use runtime **`sqlx::query(...)`** + **`.bind(...)`** (no `sqlx::query!` macros).
* Store Discord snowflakes safely as `BIGINT` (`i64::try_from(id.get())`), and read back via `NonZeroU64::new(val as u64)` when `val > 0`.

```rust
use sqlx::Row;

if let Some(pg) = shell.pg() {
    sqlx::query(
        "INSERT INTO guild_xp (guild_id, user_id, xp) VALUES ($1, $2, $3)
         ON CONFLICT (guild_id, user_id) DO UPDATE SET xp = guild_xp.xp + EXCLUDED.xp",
    )
    .bind(guild_id.get() as i64)
    .bind(user_id.get() as i64)
    .bind(15_i64)
    .execute(pg)
    .await?;

    let row = sqlx::query("SELECT xp FROM guild_xp WHERE guild_id = $1 AND user_id = $2")
        .bind(guild_id.get() as i64)
        .bind(user_id.get() as i64)
        .fetch_optional(pg)
        .await?;
    let xp: i64 = row.and_then(|r| r.try_get("xp").ok()).unwrap_or(0);
}
```

### 2. Redis (`shell.redis()` & `shell.redis_named(name)`)
`deadpool_redis` re-exports `deadpool_redis::redis::cmd`.
* **Redis Pub/Sub Note:** The shell itself owns no Redis Pub/Sub channels or helpers. If your module wants cross-VPS Pub/Sub invalidation, open an async Pub/Sub stream directly with `deadpool_redis::redis::Client::open(redis_url)?.get_async_pubsub().await` (using your own `futures-util` stream loop).

```rust
use deadpool_redis::redis::cmd;

if let Some(pool) = shell.redis() {
    if let Ok(mut conn) = pool.get().await {
        let res: Result<Option<String>, _> = cmd("SET")
            .arg(&["cooldown:123", "1", "EX", "30", "NX"])
            .query_async(&mut *conn)
            .await;
        let acquired = matches!(res, Ok(Some(_)));
    }
}
```

### 3. Local SQLite WAL (`shell.sqlite()` & `shell.sqlite_named(name)`)
* Default `shell.sqlite()` is opened eagerly at boot (`StoragePools::init`) and **fails fast on startup** if `SQLITE_PATH` cannot be opened/created. Once modules run, `&SqliteClient` is guaranteed open.
* Each unique file path runs on one dedicated background OS thread with `PRAGMA journal_mode = WAL; synchronous = NORMAL; busy_timeout = 5000; foreign_keys = ON;`. Identical paths configured across `SQLITE_PATH` and `SQLITE_PATH_<NAME>` automatically reuse the same worker thread.
* Closures passed to `.call(...)` must be `Send + 'static` (`move` owned values inside).
* `StorageError` variants: `Postgres(sqlx::Error)`, `RedisConfig(CreatePoolError)`, `Sqlite(rusqlite::Error)`, `SqliteTaskPanicked(String)`, `SqliteWorkerClosed`, `Io(std::io::Error)`.
* **Bounded Queue & Panic Isolation:** The SQLite worker channel is bounded at **`1024`** queued jobs (`.call().await` applies backpressure when full). Closures run inside `catch_unwind` with automatic `ROLLBACK;` on panic so one module cannot kill the shared worker thread.

```rust
let gid = guild_id.get() as i64;
shell
    .sqlite()
    .call(move |conn| {
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO telemetry (guild_id) VALUES (?1)", [gid])?;
        tx.commit()
    })
    .await?;
```

### 4. Heavy CPU, Image Generation & Voice Audio
* **CPU / Image Generation:** Never render PNGs, run compression, or call blocking FFI inside `async fn`. Offload via `tokio::task::spawn_blocking(...)`:
  ```rust
  let png_bytes = tokio::task::spawn_blocking(move || render_rank_card_png(stats)).await??;
  ```
* **Voice Audio:** Voice state *events* (`ResourceType::VOICE_STATE`) and Gateway voice state commands (`shell.shard_sender`) are built into the shell; audio send/receive pipelines (like `songbird`) are out of shell scope and added at the binary/module level if needed.

---

## Chapter 6 — Built-In Services (`ModuleCache` & `PriorityDispatcher`)

`src/shell/services/` provides two zero-dependency generic primitives under `crate::shell::services::*`.

### 1. `ModuleCache<K, V>` — Bounded In-Memory Cache

* **Concurrency & Cost:** Backed by `std::sync::RwLock` (`HashMap` + generational `VecDeque<(K, u64)>`). Lock guards are **always dropped before returning**, making `.await` deadlocks impossible.
* **`Clone`:** `ModuleCache<K, V>` implements `Clone` via cheap `Arc::clone`—cloning shares the exact same cache instance.
* **Compaction:** Overwriting hot keys compacts the order queue automatically at `2 * max_entries`.

#### Complete `ModuleCache<K, V>` Method Reference
*(Defaults for `CacheConfig::default()`: `max_entries: 4096`, `default_ttl: None`.)*

| Method | Exact Signature | Notes |
|---|---|---|
| `ModuleCache::new` | `(config: CacheConfig) -> Self` | Clamps `max_entries >= 1` |
| `.get` | `(&self, key: &K) -> Option<V>` | Lazy TTL check; returns cloned `V` |
| `.contains_key` | `(&self, key: &K) -> bool` | Lazy TTL check |
| `.insert` | `(&self, key: K, value: V)` | Takes owned `K`; uses `default_ttl`; evicts oldest if full |
| `.insert_with_ttl` | `(&self, key: K, value: V, ttl: Option<Duration>)` | Takes owned `K`; custom TTL override |
| `.upsert` | `(&self, key: K, init: impl FnOnce() -> V, update: impl FnOnce(&mut V))` | **Takes owned `K`** (needed on miss); atomic insert-or-mutate |
| `.upsert_with_ttl` | `(&self, key: K, ttl: Option<Duration>, init: ..., update: ...)` | **Takes owned `K`**; atomic upsert with custom TTL on insert |
| `.mutate` | `(&self, key: &K, f: impl FnOnce(&mut V) -> R) -> Option<R>` | Takes `&K`; mutates existing live entry in-place |
| `.remove` | `(&self, key: &K) -> Option<V>` | Takes `&K`; removes and returns `Some(V)` if live |
| `.drain_all` | `(&self) -> Vec<(K, V)>` | Atomically clears cache and returns all live items |
| `.snapshot` | `(&self) -> Vec<(K, V)>` | Clones all live entries without clearing |
| `.prune_expired` | `(&self) -> usize` | Actively removes expired entries; returns count removed |
| `.clear` | `(&self)` | Empties all entries |
| `.len` / `.is_empty` | `(&self) -> usize` / `-> bool` | Count in map (**includes lazily expired entries until pruned**) |
| `.spawn_pruner` | `(&self, interval: Duration, shutdown: watch::Receiver<bool>) -> JoinHandle<()>` | Periodic background pruner |

#### Choosing `get` + `insert` vs `upsert`
* **Read-heavy static config cache:** `if let Some(cfg) = cache.get(&guild_id) { ... } else { let cfg = load_db().await; cache.insert(guild_id, cfg); }` is fine (benign if two readers race loading the same static config).
* **Counters / XP / Session State:** **Always use `upsert` or `mutate`**—doing `get` + `insert` loses updates under concurrency!

```rust
// Atomic XP accumulator + 10s batch flush:
xp_cache.upsert(
    (guild_id, user_id),
    || PendingXp { xp: 15, messages: 1 },
    |entry| {
        entry.xp += 15;
        entry.messages += 1;
    },
);

// Periodic flush task:
let batch = xp_cache.drain_all();
if !batch.is_empty() {
    // Write batch to Postgres/SQLite in ONE transaction
}
```

---

### 2. `PriorityDispatcher<J>` — 3-Lane Bounded HTTP Backpressure

`PriorityDispatcher<J>` buffers strongly-typed job enums `J` across `Priority::High`, `Priority::Normal`, and `Priority::Low`.

#### `DispatcherConfig::default()` Exact Values

| Field | Default | Meaning |
|---|---|---|
| `high_capacity` | `128` | Max queued `Priority::High` jobs |
| `normal_capacity` | `512` | Max queued `Priority::Normal` jobs |
| `low_capacity` | `1024` | Max queued `Priority::Low` jobs |
| `high_concurrency` | `2` | Dedicated fast-lane permits for `High` (never blocked by `Normal`/`Low`) |
| `background_concurrency` | `4` | Shared permits for `Normal` and `Low` (biased: `Normal` > `Low`) |
| `shutdown_drain_timeout` | `5s` | Max wait during shutdown draining queued `High`/`Normal` & active tasks |

#### Complete `PriorityDispatcher<J>` API
* `PriorityDispatcher::spawn(config, shell, |shell, job| async move { ... }) -> (Self, JoinHandle<()>)`
* `PriorityDispatcher::spawn_with_shutdown(config, shutdown_rx, |job| async move { ... }) -> (Self, JoinHandle<()>)`
* `.try_submit(priority, job) -> Result<(), BackpressureError>` — Non-blocking (for event loops; returns `QueueFull(priority)` or `Closed`).
* `.submit(priority, job).await -> Result<(), BackpressureError>` — Awaiting (for API handlers or loops wanting backpressure).
* `.queue_depths() -> (usize, usize, usize)` — Live `(high, normal, low)` queued counts.
* *Shutdown Behavior:* The dispatcher watches **both** `shutdown_rx` (`shell.shutdown_signal()`) **and** channel closure (`drop(dispatcher)`). When `shutdown_rx` flips to `true` (or all cloned `PriorityDispatcher` handles are dropped), both lanes immediately exit their main `select!`, close their queues, drain remaining queued `High` and `Normal` jobs up to `shutdown_drain_timeout` (discarding unstarted `Low` jobs so shutdown never stalls), and await active workers. Calling `drop(dispatcher)` before `dispatcher_task.await` in `start()` ensures clean teardown even if a module stops early via `spawn_with_shutdown`.

---

## Chapter 7 — Modular HTTP API Gateway (`Axum 0.8`)

The shell runs one shared `axum 0.8` server (`API_BIND`, default `127.0.0.1:5566`, disabled if `API_ENABLED=false`).

### URL Namespace & Exact JSON Schemas

| Method & Path | Auth | Response |
|---|---|---|
| `GET /api/v1/health` | **Public** | `{"status": "ok"}` |
| `GET /api/v1/modules` | **Bearer** | `{"modules": [ModuleSummary...]}` |
| `GET /api/v1/notices` | **Bearer** | `{"notices": [ShellNotice...]}` (`level`: `"info" \| "warn" \| "critical"`) |
| `* /api/v1/<module_id>/*` | **Bearer** | Mounted routes from `ShellModule::routes` |

### Auth, Rate Limiting & CORS Security Rules
* **Constant-Time Bearer Auth:** Validates `Authorization: Bearer <API_SECRET>` on every route except `/health` (`401 {"error":"unauthorized"}` on failure).
* **⚠️ `API_BIND` & No Built-In HTTP Rate Limiting:** `API_BIND` defaults to `127.0.0.1:5566` (loopback only). The shell trusts `API_SECRET` and does **not** rate-limit HTTP requests itself. **Never bind `0.0.0.0` directly to the public internet**—put Caddy or Nginx in front (TLS + rate limiting + optional IP allowlist) and keep the shell on `127.0.0.1:5566`.
* **CORS (`CORS_ORIGINS`):** Allows `Authorization`, `Content-Type`, `Accept`, and `X-Admin-Id`. Because auth uses `Authorization: Bearer` headers (not cookies, and `Allow-Credentials` is not set), `CORS_ORIGINS=*` is safe if needed—switch to an explicit origin allowlist if you ever adopt cookie auth.
* **`X-Admin-Id` Reality:** The shell **only** allowlists `x-admin-id` in CORS headers so cross-origin clients aren't blocked. The shell does **not** automatically parse, validate, or inject `X-Admin-Id`—if a module wants audit tracking from a dashboard, extract and validate `headers.get("x-admin-id")` directly inside that module's Axum handler.

### Mandatory Axum 0.8 Module Rules
1. Use brace path syntax: `/{guild_id}` and `/{*rest}` (**never** `/:guild_id`).
2. Call `.with_state(...)` before returning `Some(router)` so the type is `axum::Router` (`Router<()>`).
3. Never bind your own `TcpListener` inside a module.
4. Always serialize/deserialize 64-bit Discord snowflakes as **`String`** in JSON (JavaScript `Number` loses precision past $2^{53} - 1$).

### Next.js Dashboard Integration (Next.js 15+ App Router)
Never expose `API_SECRET` to browser JS. Call the shell strictly from Next.js server routes/actions:
```typescript
// app/api/guilds/[guildId]/stats/route.ts
import { NextResponse } from "next/server";

export async function GET(
  _req: Request,
  { params }: { params: Promise<{ guildId: string }> }
) {
  // Next.js 15+: params is a Promise and must be awaited
  const { guildId } = await params;

  const res = await fetch(`${process.env.BOT_API_URL}/api/v1/my_mod/guilds/${guildId}/stats`, {
    headers: {
      Authorization: `Bearer ${process.env.BOT_API_SECRET}`,
      "X-Admin-Id": "admin_user_id",
    },
    cache: "no-store",
  });

  return NextResponse.json(await res.json(), { status: res.status });
}
```

---

## Chapter 8 — Production Deployment, Multi-VPS Scaling, Shutdown & Sharding

### 1. Layered Graceful Shutdown Budget (`10s` Process / `<= 3s` Module)
On `SIGINT` (`Ctrl+C`) or Unix `SIGTERM`, `src/shell/mod.rs` enforces a **10-second total process deadline** (`SHUTDOWN_TIMEOUT = 10s`) across all modules, Gateway shards (`CloseFrame::NORMAL` + up to 2s frame drain), and Axum, followed by SQLite WAL checkpoints (`PRAGMA wal_checkpoint(TRUNCATE);`) and Postgres pool close.

* **Module Shutdown Budget:** Keep your module's internal drain (e.g., `PriorityDispatcher`'s `shutdown_drain_timeout` and final `ModuleCache::drain_all()` flush) at **`<= 3 seconds`**, and ensure `start()` exits in **`<= 5 seconds`** after `shutdown_signal()` flips to `true`.
Note: DispatcherConfig::default().shutdown_drain_timeout is 5s — override it to <= 3s if you want stricter headroom.

---

### 2. HTTPS Reverse Proxy (Caddy Example)
Keep `API_BIND=127.0.0.1:5566` in root `.env`, and run Caddy in front for automatic HTTPS + rate limiting:

```caddy
bot-api.yourdomain.com {
    rate_limit {
        zone admin_api {
            key {remote_host}
            events 60
            window 1m
        }
    }
    reverse_proxy 127.0.0.1:5566
}
```

---

### 3. Production Binary Layout & Multi-VPS Splitting
* **Standalone Release Deployment:** Build with `cargo build --release`. Deploy `super_bot`, root `.env`, `data/`, and `modules/<id>/.env` (the binary checks `./modules/<id>/.env` automatically before `./src/modules/<id>/.env`).
* **Multi-VPS Splitting:** Move selected `src/modules/<feature>/` folders + their `.env`s onto VPS #2, point both shells' root `.env` to shared Postgres/Redis if they share state, ensure each `BotID` only runs on one VPS (unless sharded via §4 below), and route Next.js / Caddy per `/api/v1/<module_id>/*`.

---

### 4. Scaling, Distributed Sharding & Centralized REST Proxying (10k–100k+ Guilds)

Discord routes events to bots using a deterministic formula:
`shard_id = (guild_id >> 22) % total_shards`.
Because routing is based on `[shard_id, total_shards]` (not IP address), Discord allows—and at scale **requires**—running the **same Bot Token** across multiple VPSes simultaneously, each claiming a different slice of shards.

#### When Should You Split Across Multiple VPSes?

| Server Count | Recommended Setup |
|---|---|
| **1 – 5,000 guilds** | **1 small VPS.** Leave `SHARDS` and `DISCORD_REST_PROXY_URL` unset. Auto-sharding runs everything locally. |
| **5,000 – 20,000 guilds** | **1 strong VPS** + dedicated PostgreSQL/Redis server. Still single-process, zero proxy needed. |
| **20,000+ guilds** (or high availability) | **1 Dashboard Node + N Bot Nodes** using `SHARDS_<BOT_ID>=start..end/total` + central `twilight-http-proxy` + shared PostgreSQL (`PgBouncer`) & Redis + webhooks for heavy log channels. |

> **⚠️ Upstream `sqlx 0.8.6` Caveat (`PgBouncer` + TLS):** Using `sqlx 0.8.6` with `tls-rustls` through **PgBouncer in transaction mode** can hang connection cleanup if a query is cancelled by `statement_timeout` (upstream issue `transact-rs/sqlx#4449`). The shell caps shutdown hangs with a 3s per-pool timeout, but pool slots can still wedge mid-runtime. If you deploy behind PgBouncer + TLS, avoid aggressive `statement_timeout` cancellations until an upstream SQLx fix is released. *(Direct single-node PostgreSQL and SQLite deployments are unaffected.)*

#### Shard Slice Syntax (`SHARDS` & `SHARDS_<BOT_ID>`)
All ranges are **half-open** (`start..end` includes `start` and **excludes** `end`—so `0..10` means shards `0, 1, 2, 3, 4, 5, 6, 7, 8, 9`).

| Value | Behavior |
|---|---|
| *(unset)* / `all` / `auto` | `all` and `auto` are exact aliases (case-insensitive). Fetches Discord's recommended shard count and runs **all** shards on this node. |
| `none` | Runs **0 Gateway shards** for that bot on this node (useful for REST-only, dashboard API, or cron worker VPSes). |
| `0..10` | Runs shards `0..=9` using Discord's recommended total. If Discord recommends **fewer** than `end`, the shell **clamps** to `0..recommended` and emits a `[WARN]` notice (or `[CRITICAL]` if `start >= recommended`, yielding 0 shards). If `/gateway/bot` is unreachable at boot, fails safe with a `[CRITICAL]` notice instead of guessing `total`. |
| `0..10/100` | Runs shards `0..=9` with explicit `total_shards = 100`. **Always use `/total` in multi-VPS production** so every node locks the exact same total even as Discord's recommendation grows. |

* **Per-Bot Precedence:** `SHARDS_<BOT_ID>` overrides global `SHARDS`. If `SHARDS_<BOT_ID>` is configured for a `BotID` no module declares, its syntax is still validated at boot and then silently ignored.
* **`SHARDS_<BOT_ID>=none` and module `.env` files:** Even when a bot's shard slice is `none`, every loaded module's `manifest()` still runs unconditionally—including its `env.require("BOT_TOKEN")` check—and `RestPool` still builds its HTTP client so outbound REST works on that node. **Every node running that module must still have a valid `BOT_TOKEN` in its `.env`** (no `/gateway/bot` call or WebSocket connection is made for `none`). For a genuinely tokenless worker, use a module with `bots: vec![]` (see `MonitorModule` below).
* **Slash Command Sync Rule:** Only the node running **Shard `0`** (`shard_id.number() == 0`) executes `sync_bot_slash_commands` (`PUT /commands`). Nodes running shards `10..20` skip command sync automatically so multiple VPSes never collide on Discord's API during rolling restarts.

#### Concrete 2-VPS Example (Same Compiled Binary)
Suppose Bot `111111111111111111` needs `20` shards across 2 VPSes, and Bot `222222222222222222` is a small admin bot (only runs on VPS #1):

**VPS #1 (`.env`) — Runs Shard 0 (syncs slash commands) + Admin Bot:**
```dotenv
DATABASE_URL="postgres://app:pass@db.internal:5432/super_bot"
REDIS_URL="redis://redis.internal:6379"
DISCORD_REST_PROXY_URL="http://proxy.internal:3000"

SHARDS_111111111111111111=0..10/20
SHARDS_222222222222222222=0..1/1
```
http:// sends bot tokens in cleartext; use https:// or run the proxy link over WireGuard / a private encrypted network.

**VPS #2 (`.env`) — Runs Shards 10..=19 (Admin Bot disabled on Gateway, REST still works):**
```dotenv
DATABASE_URL="postgres://app:pass@db.internal:5432/super_bot"
REDIS_URL="redis://redis.internal:6379"
DISCORD_REST_PROXY_URL="http://proxy.internal:3000"

SHARDS_111111111111111111=10..20/20
SHARDS_222222222222222222=none
```

#### Outbound REST Coordination (`twilight-http-proxy`)
Discord enforces a **global 50 requests/second limit per bot token across all server IPs combined**. Without a proxy, VPS #1 sending 30 req/s and VPS #2 sending 30 req/s trigger global `429` errors.

* **Running `twilight-http-proxy`:** Separate service from [`twilight-rs/http-proxy`](https://github.com/twilight-rs/http-proxy). Prebuilt Docker images are on GitHub Container Registry (Docker Hub images are deprecated):
  ```bash
  # Standard image (use :metrics tag for Prometheus metrics)
  docker run -itd -e DISCORD_TOKEN="your_default_token" -p 3000:80 ghcr.io/twilight-rs/http-proxy
  ```
  * **Multi-Bot Support:** Tracks rate limits per token automatically—when clients send their own `Authorization` header (which `twilight_http::Client` does), one proxy instance can coordinate multiple bots cleanly.
  * **Or via Cargo:** `DISCORD_TOKEN="your_token" PORT=3000 ./target/release/twilight-http-proxy`.
  * **Availability Note:** A single proxy is a single point of failure for outbound REST. `shell.execute_idempotent` retries transient errors up to 3 total attempts (`~750–950ms` total backoff), while `shell.execute` makes 1 attempt to stay safe for non-idempotent `POST`s; if the proxy stays unreachable longer, calls return `ShellHttpError::Twilight(...)`.
* **Shell Config:** `DISCORD_REST_PROXY_URL_<BOT_ID>` overrides global `DISCORD_REST_PROXY_URL`. Setting either strips the scheme into Twilight's `ClientBuilder::proxy(host, use_http)` and disables the local ratelimiter (`.ratelimiter(None)`).
* **URL Rule:** Strictly `http://host`, `http://host:port`, `https://host`, or `https://host:port`—**no** trailing path (`/api`), query (`?`), fragment (`#`), or `user:pass@`.
* **50 req/s Escape Hatch:** For ultra-heavy audit/voice/join logging, prefer **Discord Webhooks**—webhooks have isolated rate-limit buckets that do **not** consume your bot token's 50 req/s global limit.

#### Live Shard Telemetry vs Sharding Alerts
The shell intentionally does **not** expose a hardcoded `/api/v1/shards` HTTP route—modules decide how to monitor or display shard health:

1. **Live Telemetry (`shell.shard_statuses() -> Vec<ShardSnapshot>`):**
   * Sorted deterministically by `(bot_id, shard_id)` (`bot_id` lexicographically as `String`, then `shard_id: u32` ascending).
   * Returns `[]` on a `SHARDS=none` node.
   * Pre-populated immediately when each shard task spawns (before `READY` arrives), and updated at most once every 2s per shard (plus immediately on `Ready`, `Resumed`, `GuildCreate`, `GuildDelete`, `GatewayClose`, errors, and shutdown).
   * `last_event_unix` initializes to task-start Unix seconds (so `0` only indicates clock failure).
   * `guilds_on_shard` is counted from `READY.guilds`, `GUILD_CREATE`, and `GUILD_DELETE` via a per-shard `HashSet`. When `cache_resources: ResourceType::empty()` (and `event_types` omits `GUILD_CREATE`/`GUILD_DELETE`), those events are skipped pre-decode and `guilds_on_shard` stays at the `READY.guilds` count.
      * `state` is a normalized lowercase `snake_case` string (`"active"`, `"disconnected"`, `"fatally_closed"`, etc.).
   * **Non-Fatal vs Fatal Disconnects:** Non-fatal disconnects are resumed/reconnected transparently by Twilight (`next_event()` stays alive; shell logs `WARN` on `Some(Err(err))` and refreshes the snapshot). Only fatal stream termination (`None` before shutdown, e.g., `4014 Disallowed Intents`) exits the loop and emits a `Critical` notice.

   ```rust
   pub struct ShardSnapshot {
       pub bot_id: String,
       pub shard_id: u32,
       pub total_shards: u32,
       pub state: String,
       pub latency_ms: Option<u64>,
       pub guilds_on_shard: usize,
       pub last_event_unix: u64,
   }
   ```

2. **Automatic Actionable Alerts (`NoticeBoard` / `GET /api/v1/notices`):**
   * **`[WARN]`** Fires **per-shard** on this node when a shard reaches **`>= 2,000` guilds** (approaching Discord's hard `2,500`-guild per-shard cutoff—not fleet total).
   * **`[WARN]`** `.env` configures fewer `total_shards` than Discord recommends, or range exceeded `total_shards` and was clamped.
   * **`[CRITICAL]`** `401 Unauthorized` token rejection, unexpected shard exit (`4014`), empty shard range, or missing `/total` when `/gateway/bot` is unreachable.

#### Multi-Node Module Routes — Pick One Pattern
When a `BotID` is sharded across multiple VPSes, every node loads every module and mounts its `routes()` at `/api/v1/<module_id>/*`. Because the API has no built-in guild-to-node routing, **modules designed for multi-node deployments must pick one pattern:**

* **Pattern A — 1 Dashboard Node (`SHARDS=none` globally) + N Bot Nodes *(Recommended)*:**
  Run one dedicated VPS with `SHARDS=none` in root `.env`. It loads all modules, exposes `/api/v1/*` to Caddy, and reads/writes **shared Postgres** (`start()` loops yield zero events and idle at 0% CPU). Bot nodes run their `SHARDS_<BOT_ID>` slices and expose only local health/shard monitoring (e.g., `MonitorModule`). Slash commands still sync from whichever bot node owns Shard `0`.
* **Pattern B — Guild-blind routes on all nodes:**
  Every node exposes `/api/v1/<module>/*` behind round-robin Caddy. Every `routes()` read path must treat shared Postgres as source of truth (never assume local `ModuleCache` or `InMemoryCache` has the guild).
* **Pattern C — Caddy routes by guild hash *(Not recommended)*:**
  Configure Caddy to mirror `(guild_id >> 22) % total_shards` and route to the owning node. Hard to maintain when `SHARDS_*` changes.

> **Starter Module Caveat:** Chapter 9's `get_status` reads `ping_counts.len()` from a local `ModuleCache`, which will return `0` on a `SHARDS=none` dashboard node. For multi-node deployments, back `routes()` reads with shared PostgreSQL!

#### Zero-Token Telemetry / Dashboard API Module Example
Modules do **not** need a Discord bot token—returning `bots: vec![]` creates a pure API/monitoring module:

```rust
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::shell::config::ModuleEnv;
use crate::shell::context::ShellHandle;
use crate::shell::gateway::ShardSnapshot;
use crate::shell::module::{BoxFuture, ModuleError, ModuleManifest, ShellModule};
use crate::shell::notices::ShellNotice;

pub fn create() -> Box<dyn ShellModule> {
    Box::new(MonitorModule)
}

pub struct MonitorModule;

#[derive(Serialize)]
struct MonitorSnapshot {
    shards: Vec<ShardSnapshot>,
    notices: Vec<ShellNotice>,
    module_count: usize,
}

impl ShellModule for MonitorModule {
    fn manifest(&self, _env: &ModuleEnv) -> Result<ModuleManifest, ModuleError> {
        Ok(ModuleManifest {
            id: "monitor",
            name: "Fleet Monitor",
            version: "1.0.0",
            bots: vec![], // Zero tokens, zero Gateway connections!
        })
    }

    fn routes(&self, shell: ShellHandle, _env: ModuleEnv) -> Option<Router> {
        Some(Router::new().route("/shards", get(get_shards)).with_state(shell))
    }

    fn start(&self, _shell: ShellHandle, _env: ModuleEnv) -> BoxFuture<'static, Result<(), ModuleError>> {
        Box::pin(async { Ok(()) }) // Pure on-demand API module
    }
}

async fn get_shards(State(shell): State<ShellHandle>) -> Json<MonitorSnapshot> {
    Json(MonitorSnapshot {
        shards: shell.shard_statuses(),
        notices: shell.notices(),
        module_count: shell.modules().len(),
    })
}
```

#### Sharding DOs, DON'Ts & "What Happens If You Mess Up?"

| Mistake (DON'T) | What Actually Happens | Fix (DO) |
|---|---|---|
| Deleting `BOT_TOKEN` from a module `.env` on a `SHARDS_<BOT_ID>=none` node | `manifest()` still calls `env.require("BOT_TOKEN")?` and the shell fails fast at boot with `MissingEnv`. | Keep `BOT_TOKEN` on every node loading that module (use `bots: vec![]` for genuinely tokenless modules). |
| Overlapping ranges across two VPSes (VPS 1: `0..10/20`, VPS 2: `9..20/20`) | Both nodes claim Shard `9`. Discord kicks them off repeatedly in an infinite reconnect loop! | Use **strictly half-open disjoint ranges** (`0..10/20`, `10..20/20`). |
| Gap in ranges (VPS 1: `0..8/20`, VPS 2: `10..20/20`) | Guilds hashing to Shards `8` and `9` receive **zero events** and appear offline (~10% of servers dead silently). | Verify ranges cover `0` through `total` with zero gaps. |
| Mismatched `total_shards` (VPS 1: `0..10/20`, VPS 2: `10..20/24`) | `(guild_id >> 22) % total` diverges—some guilds get **duplicate events** while others get **none**! | Always set the **exact same `/total`** on every node sharing a `BotID`. |
| Forgetting `SHARDS_<BOT_ID>` on a 2nd VPS when two bots share a binary | Global `SHARDS` slices **both** bots—small Bot B gets clamped/dead or collides! | Use per-bot `SHARDS_<BOT_ID>` (`none` for single-node bots on worker VPSes). |
| Reading local `ModuleCache`/`InMemoryCache` in `routes()` on a multi-node fleet | Wrong node / dashboard node (`SHARDS=none`) returns empty/`0` or `404` for guilds it doesn't host. | Back multi-node `routes()` with shared PostgreSQL (Pattern A or B above). |
| Running multiple VPSes with the same token **without** `DISCORD_REST_PROXY_URL` | Each VPS assumes it owns the full 50 req/s global quota; combined traffic hits global `429`s. | Route all multi-VPS nodes sharing a token through `twilight-http-proxy` (and offload heavy logs to Webhooks). |
| Booting 5 VPSes at the exact same second when `max_concurrency == 1` | Each VPS has its own local `IDENTIFY` queue—simultaneous `IDENTIFY`s violate Discord's 1-per-5s limit and invalidate sessions. | **Stagger VPS boots** by at least `5s × local_shard_count` (or use rolling restarts one node at a time). |
| Setting `DISCORD_REST_PROXY_URL=http://10.0.0.5:3000/api` (path/query/auth) | Fails config validation at boot (`ConfigError::InvalidValue`). | Pass **only** `http://host[:port]` or `https://host[:port]`. |
| Running zero nodes with Shard `0` | `slash_commands()` are never automatically synced on boot (old commands work, new ones never appear). | Ensure exactly **one** node owns Shard `0` (`0..N/total`). |
| Calling `http.set_global_commands` manually inside `start()` | Race conditions across shards/modules wipe other modules' slash commands. | Always declare slash commands in `ShellModule::slash_commands()`. |
| Enabling `ResourceType::MEMBER` or `ResourceType::MESSAGE` at 20k+ guilds | RAM explodes into gigabytes per node and causes OOM kills. | Cache only `GUILD`, `CHANNEL`, `ROLE`, `VOICE_STATE`; store histories/profiles in Postgres/SQLite. |

#### Safe Multi-VPS Rolling Restart Checklist
1. Always change `total_shards` (e.g., `20` -> `40`) across **all** nodes during a planned coordinated restart—never run mixed `/20` and `/40` nodes together.
2. For **code-only updates** (same `total_shards`):
   1. Stop **VPS #1**, deploy new binary, start **VPS #1**.
   2. Wait until `shell.shard_statuses()` on VPS #1 reports all shards healthy (and `IDENTIFY` finished).
   3. Repeat for **VPS #2**, **VPS #3**, etc.
3. Because each node holds an isolated slice of shards, 90%+ of your servers stay online throughout the entire deployment!

---

## Chapter 9 — Testing Modules, Concurrency Invariants & Complete Starter Skeleton

### How to Test Your Modules
`ShellHandle` is a concrete struct (there is no `TestShell` mock builder). Structure modules cleanly as **thin shell glue over pure functions**:
* Extract embed builders, command parsers, score math, and validation into pure Rust functions and unit-test them directly with `#[test]`.
* Test `ModuleCache` and `PriorityDispatcher::spawn_with_shutdown` directly inside `#[tokio::test]` (both `current_thread` and `multi_thread` flavors work!).
* Verify shell + module compilation & lints anytime with:
  ```bash
  cargo test
  cargo clippy --all-targets -- -D warnings
  ```

### The 10 Golden Invariants
1. **Keep `src/shell/` pure:** Never modify `src/shell/` for module-specific features *(shell improvements via PR are welcome!)*.
2. **Never use global dotenv:** Never call `dotenvy::dotenv()` or `std::env::set_var` in a module—always use `ModuleEnv`.
3. **Never block Tokio threads:** Offload `std::thread::sleep`, `std::fs`, image rendering, or blocking FFI to `tokio::task::spawn_blocking`, and run SQLite only via `shell.sqlite().call(...)`.
4. **Never `.await` inside `rx.recv()`:** Filter synchronously in nanoseconds, then `tokio::spawn` or `PriorityDispatcher::try_submit`.
5. **Never panic on `RecvError::Lagged(n)`:** Log a warning and continue.
6. **Never hold `InMemoryCache` guards across `.await` or nest `cache.*` calls:** Copy IDs to a `Vec` and drop the collection guard first.
7. **Never call `set_*_commands` inside `start()`:** Return slash commands from `ShellModule::slash_commands()`.
8. **Never `.unwrap()` or `.expect()` in runtime handlers:** Return clean errors or HTTP status codes.
9. **Enforce Axum 0.8 & JS-safe JSON:** Use `/{param}` syntax, finalize state with `.with_state(...)`, and serialize Discord IDs as `String`.
10. **Watch shutdown properly:** Always check `if *shutdown.borrow() { break; }` at the top of your loop (remember `watch::Receiver::changed()` does **not** wake if shutdown is already `true` when entered!).

---

### Complete Copy-Paste Starter Module (Shared State Between `routes()` & `start()`)

Notice how `StarterModule::create()` constructs the shared `ModuleCache` **once** on the struct so `routes()` and `start()` share the exact same live cache!

**`src/modules/starter_mod/.env`:**
```dotenv
BOT_ID=123456789012345678
BOT_TOKEN=replace_with_discord_bot_token
```

**`src/modules/starter_mod/mod.rs`:**
```rust
use std::time::Duration;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use twilight_cache_inmemory::ResourceType;
use twilight_gateway::{Event, EventTypeFlags, Intents};
use twilight_model::id::{
    Id,
    marker::{ChannelMarker, UserMarker},
};

use crate::shell::config::ModuleEnv;
use crate::shell::context::ShellHandle;
use crate::shell::module::{
    BotDeclaration, BoxFuture, CommandDescriptor, ModuleError, ModuleManifest, ShellModule,
};
use crate::shell::services::{
    BackpressureError, CacheConfig, DispatcherConfig, ModuleCache, Priority, PriorityDispatcher,
};

pub fn create() -> Box<dyn ShellModule> {
    let ping_counts = ModuleCache::new(CacheConfig {
        max_entries: 1024,
        default_ttl: Some(Duration::from_secs(3600)),
    });
    Box::new(StarterModule { ping_counts })
}

pub struct StarterModule {
    // Constructed once in create() so routes() and start() share the exact same instance!
    ping_counts: ModuleCache<u64, u64>,
}

#[derive(Serialize)]
struct StatusResponse {
    module_id: &'static str,
    guild_name: String,
    tracked_guilds: usize,
}

enum Job {
    Reply {
        bot_id: Id<UserMarker>,
        channel_id: Id<ChannelMarker>,
        content: String,
    },
}

impl ShellModule for StarterModule {
    fn manifest(&self, env: &ModuleEnv) -> Result<ModuleManifest, ModuleError> {
        let bot_id: Id<UserMarker> = env.parse_id("BOT_ID")?;
        let token = env.require("BOT_TOKEN")?.to_owned();

        Ok(ModuleManifest {
            id: "starter_mod",
            name: "Production Starter Module",
            version: "1.0.0",
            bots: vec![BotDeclaration {
                bot_id,
                token,
                intents: Intents::GUILDS | Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT,
                event_types: EventTypeFlags::MESSAGE_CREATE,
                cache_resources: ResourceType::GUILD | ResourceType::CHANNEL,
            }],
        })
    }

    fn commands(&self) -> Vec<CommandDescriptor> {
        vec![CommandDescriptor {
            name: "ping",
            description: "Check bot latency (metadata only — matched in start())",
            supports_slash: false,
            supports_prefix: true,
            default_allow: true,
        }]
    }

    fn routes(&self, shell: ShellHandle, _env: ModuleEnv) -> Option<Router> {
        let router = Router::new()
            .route("/status", get(get_status))
            .with_state((shell, self.ping_counts.clone()));
        Some(router)
    }

    fn start(
        &self,
        shell: ShellHandle,
        env: ModuleEnv,
    ) -> BoxFuture<'static, Result<(), ModuleError>> {
        let ping_counts = self.ping_counts.clone();

        Box::pin(async move {
            let bot_id: Id<UserMarker> = env.parse_id("BOT_ID")?;

            let (dispatcher, dispatcher_task) = PriorityDispatcher::spawn(
                DispatcherConfig::default(),
                shell.clone(),
                |shell, job: Job| async move {
                    match job {
                        Job::Reply {
                            bot_id,
                            channel_id,
                            content,
                        } => {
                            if let Err(err) = shell
                                .execute(bot_id, |http| {
                                    let body = content.clone();
                                    async move { http.create_message(channel_id).content(&body).await }
                                })
                                .await
                            {
                                tracing::error!(error = %err, "Failed sending reply");
                            }
                        }
                    }
                },
            );

            let mut rx = shell.subscribe();
            let mut shutdown = shell.shutdown_signal();

            loop {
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

                                if let Event::MessageCreate(m) = ev.event.as_ref() {
                                    if !m.author.bot && m.content == "!ping" {
                                        let gid = m.guild_id.map(|g| g.get()).unwrap_or(0);
                                        ping_counts.upsert(gid, || 1, |c| *c += 1);
                                        let count = ping_counts.get(&gid).unwrap_or(1);

                                        let job = Job::Reply {
                                            bot_id,
                                            channel_id: m.channel_id,
                                            content: format!(
                                                "Pong! ({} — ping #{count})",
                                                shell.guild_name()
                                            ),
                                        };

                                        if let Err(BackpressureError::QueueFull(p)) =
                                            dispatcher.try_submit(Priority::High, job)
                                        {
                                            tracing::warn!(?p, "Queue full; skipped ping reply");
                                        }
                                    }
                                }
                            }
                            Err(RecvError::Lagged(missed)) => {
                                tracing::warn!(module = "starter_mod", missed, "Event listener lagged");
                            }
                            Err(RecvError::Closed) => break,
                        }
                    }
                }
            }

            // Internal drain strictly <= 3s so the shell's 10s shutdown budget is respected
            drop(dispatcher);
            let _ = tokio::time::timeout(Duration::from_secs(3), dispatcher_task).await;
            Ok(())
        })
    }
}

async fn get_status(
    State((shell, ping_counts)): State<(ShellHandle, ModuleCache<u64, u64>)>,
) -> Json<StatusResponse> {
    Json(StatusResponse {
        module_id: "starter_mod",
        guild_name: shell.guild_name().to_owned(),
        tracked_guilds: ping_counts.len(),
    })
}
```

---

## Chapter 10 — Strict Rules & Troubleshooting

### 10.1 Strict Rules

#### NEVER DO
1. **Never put module business logic in `src/shell/` or `src/main.rs`.** Feature code lives inside `src/modules/<module_id>/` *(shell PRs and generic core fixes are fine)*.
2. **Never name a module folder `health`, `modules`, `notices`, a Rust keyword (`match`, `type`, `async`, `mod`, etc.), or use hyphens (`my-mod`).** Use `snake_case` identifiers only.
3. **Never call `dotenvy::dotenv()` or `std::env::set_var` inside a module.** Process-global env mutation collides across modules and is unsafe under concurrency.
4. **Never block Tokio worker threads.** No `std::thread::sleep`, blocking `std::fs`, heavy CPU/image rendering, or raw synchronous `rusqlite` directly inside an `async fn`.
5. **Never `.await` HTTP or DB calls inside the `rx.recv()` broadcast loop**, and never panic or `break` on `RecvError::Lagged(missed)`.
6. **Never hold `InMemoryCache` `Reference` guards across an `.await`**, and never call a nested `cache.*` lookup while holding a collection guard (`guild_roles`, `guild_channels`, `guild_members`).
7. **Never call `http.set_global_commands` or `http.set_guild_commands` directly inside `start()`.** Parallel modules sharing a `BotID` will overwrite each other's commands.
8. **Never bind a `TcpListener` or spawn a separate HTTP server inside a module.** Return `Option<axum::Router>` from `ShellModule::routes`.
9. **Never expose `API_BIND=0.0.0.0:5566` directly to the public internet.** Keep it on loopback behind HTTPS + rate limiting (Caddy/Nginx) or a private VPN (Tailscale/WireGuard).
10. **Never include paths, queries, fragments, or `user:pass@` in `DISCORD_REST_PROXY_URL`.** Strictly `http(s)://host` or `http(s)://host:port`.
11. **Never use `.unwrap()` or `.expect()` in runtime event, task, or API handlers.** One module's panic must not disrupt other bots or requests.
12. **Never enable `ResourceType::MEMBER` or `ResourceType::MESSAGE` at large guild counts** unless strictly bounded and justified—they are the fastest path to OOM.
13. **Never overlap shard ranges, leave shard gaps, or mix different `/total` values** across VPSes sharing the same `BotID`.

#### ALWAYS DO
1. **Always expose `pub fn create() -> Box<dyn ShellModule>`** in `src/modules/<name>/mod.rs` and match `manifest.id` to the exact (case-sensitive) folder name.
2. **Always read module secrets from `ModuleEnv`** and use `env.parse_id::<Marker>("KEY")` for Discord snowflake IDs (rejects `0` and non-digits without panicking).
3. **Always wrap root `.env` values containing spaces in quotes** (e.g. `GUILD_NAME="My Server"`).
4. **Always request only the minimal `Intents`, `EventTypeFlags`, and `ResourceType`** your module actually needs.
5. **Always namespace component `custom_id`s** as `"<module_id>:<action>"` and pre-filter `InteractionCreate` synchronously before cloning or `tokio::spawn`ing.
6. **Always check `interaction.kind`** (`InteractionType::ApplicationCommand` vs `InteractionType::ApplicationCommandAutocomplete`) when handling `InteractionData::ApplicationCommand`.
7. **Always construct state shared between `routes()` and `start()` once** (e.g. on your module struct in `create()`) and clone the `Arc`/handle into both.
8. **Always use `shell.execute(...)` for normal Discord REST calls** (retries + anti-ban circuit breaker) and `shell.http(...)` for time-sensitive interaction responses.
9. **Always use `shell.sqlite().call(...)` for SQLite**, `tokio::task::spawn_blocking(...)` for heavy CPU work, and runtime `sqlx::query(...).bind(...)` for PostgreSQL.
10. **Always use Axum 0.8 `/{param}` syntax**, finalize state with `.with_state(...)`, and serialize 64-bit Discord snowflakes as `String` in JSON.
11. **Always check `if *shutdown.borrow() { break; }` at the top of loops** and keep internal shutdown drains **`<= 3s`** (fitting inside the shell's `10s` deadline).
12. **Always keep `SHARDS` slices disjoint with an explicit `/total` in multi-VPS deployments**, stagger boots when `max_concurrency == 1`, ensure **one** node owns Shard `0`, and back multi-node `routes()` with shared PostgreSQL.
13. **Always check `cargo test` and `cargo clippy --all-targets -- -D warnings`** before deploying.

---

### 10.2 Troubleshooting

#### Build, Config & Startup

| Symptom / Error | Likely Cause | Fix |
|---|---|---|
| `missing required env variable: API_SECRET` even though it's in `.env` | An earlier line in `.env` has unquoted spaces (breaking `dotenvy`), wrong file encoding (UTF-16/BOM), or an empty `API_SECRET` already exists in your terminal session. | Quote values with spaces (`GUILD_NAME="My Server"`), check the `WARN Failed to parse root .env` log line, save `.env` as UTF-8 (no BOM), or clear the shell env var and re-run. |
| `rust-analyzer`: `` `OUT_DIR` not set, build scripts may have failed to run `` | IDE cached build-script state before `build.rs` was written or edited. | Restart the LSP server (e.g. `Ctrl+Shift+P` -> `rust-analyzer: Restart server`). Does not affect `cargo run`. |
| Module folder is ignored (or `cannot find function create`) | Folder name starts with `_`/`.`, lacks `mod.rs`, `create()` is missing/private, or folder name is hyphenated / a Rust keyword. | Use a `snake_case` folder name without leading `_`/`.`, add `mod.rs`, and export `pub fn create() -> Box<dyn ShellModule>`. |
| `failed to select a version for libsqlite3-sys` | A dependency pulled in `sqlx-sqlite` alongside `rusqlite` (`bundled`), or two different `rusqlite` versions exist in `Cargo.toml`. | Keep `sqlx` at `default-features = false` with `postgres` only, and align any local crate's `rusqlite` version with the root `Cargo.toml`. |
| `ReservedModuleId` on boot | Module folder is named `health`, `modules`, or `notices`. | Rename the folder and `manifest.id` to a non-reserved name. |
| `IdMismatch` on boot | `manifest.id` doesn't match the folder name (case-sensitive). | Make `manifest.id` identical to the folder name under `src/modules/`. |
| `TokenMismatch` on boot | Two modules declare the same `BotID` with different trimmed `BOT_TOKEN` values. | Ensure every module `.env` sharing that `BotID` uses the exact same token. |
| `DuplicateCommand` / `DuplicateSlashCommand` on boot | Two modules declared the same normalized command name, or registered the same slash command for the same `(BotID, Option<GuildID>)`. | Rename one command or scope it to a distinct `BotID` / `GuildID`. |
| `proxy URL must be strictly 'http(s)://host' or 'http(s)://host:port'` | `DISCORD_REST_PROXY_URL` includes a path (`/api`), query (`?`), fragment (`#`), or `user:pass@`. | Strip everything except the scheme, host, and optional port. |
| `Cannot Resolve Total Shards` (`[CRITICAL]`) | `SHARDS=start..end` omitted `/total` while Discord's `/gateway/bot` was unreachable at boot. | Set an explicit total (`SHARDS=0..10/20`) or wait for Discord API recovery and restart. |
| `Invalid Token` / `401 Unauthorized` (`[CRITICAL]`) | Wrong or revoked `BOT_TOKEN` in a module `.env`. | Regenerate/verify `BOT_TOKEN` and restart. Other bots in the shell keep running. |
| `Shard Terminated` (`[CRITICAL]`) | Gateway stream closed fatally before shutdown (commonly `4014 Disallowed Intents`). | Enable the requested Privileged Gateway Intents in the Discord Developer Portal and verify `BOT_TOKEN`. |
| `warning: unused dependency ...` in `Cargo.toml` | A crate in `Cargo.toml` isn't referenced by any currently compiled module. | Normal if optional crates are installed for modules that aren't enabled yet; remove unused crates if you want zero warnings on an empty shell. |

#### Discord Runtime & Events

| Symptom / Error | Likely Cause | Fix |
|---|---|---|
| Module loads fine, but no events arrive | (a) `ev.bot_id != my_bot_id` filter mismatch, (b) bot failed to connect (`[CRITICAL]` notice), (c) `event_types` in `manifest()` omits the event, (d) `shell.subscribe()` called inside/after the loop, or (e) `SHARDS=none` is set for this bot. | Check `GET /api/v1/notices` or console logs; verify `BOT_ID` matches the connected bot; confirm `event_types` includes the event; call `shell.subscribe()` before `loop { ... }`; check `SHARDS` in root `.env`. |
| `MessageCreate` fires, but `m.content` is empty (`""`) | Privileged **Message Content Intent** is not enabled on the Discord Developer Portal (or omitted from `manifest().intents`). | Enable **Message Content Intent** in Developer Portal -> Bot -> Privileged Gateway Intents, and include `Intents::MESSAGE_CONTENT`. |
| `403 (50001: Missing Access)` | Bot is not in the target guild, or cannot see the target channel (private channel/category with `View Channel` denied). Distinct from `50013`. | Verify the bot is invited to the guild and grant `View Channel` for the bot's role in that channel or category. |
| Prefix command works in some channels, logs `403 (50013: Missing Permissions)` in others | Bot *can* see the channel, but its role lacks a required permission inside it. `.reply()` specifically requires `Read Message History`. | Grant `View Channel`, `Send Messages` (and `Send Messages in Threads`), `Embed Links`, and `Read Message History` in that channel/category. |
| Slash command doesn't appear in Discord | Bot was invited **without the `applications.commands` OAuth2 scope**, global commands are still propagating (up to ~1 hour), desktop client cached old schema, or no node owns Shard `0` in multi-VPS mode. | Re-invite via Developer Portal -> OAuth2 URL Generator with both `bot` + `applications.commands` scopes; use `Some(dev_guild_id)` during dev; press `Ctrl+R` in Discord; confirm one node owns Shard `0`. |
| `400 Interaction has already been acknowledged` | Two modules on the same `BotID` both responded to the same `InteractionCreate`. | Namespace `custom_id`s with `<module_id>:` and match `cmd_data.name` strictly to commands your module owns. |
| `10062 Unknown Interaction` | Interaction response took longer than Discord's 3-second deadline. | Respond directly via `shell.http(bot_id)` and use the 1.5s auto-defer pattern (Ch. 4 §6) for any DB/HTTP work. |
| `RecvError::Lagged(missed)` warnings in logs | Module is awaiting I/O or doing heavy CPU inside the `rx.recv()` loop. | Filter synchronously, spawn tasks or push to `PriorityDispatcher`, offload CPU to `spawn_blocking`, or increase `BROADCAST_CAPACITY`. |
| `Anti-Ban Circuit Breaker Tripped` (`[CRITICAL]`) | Outbound IP/proxy scope hit >= 150 `401`/`403`/`429` responses within a sliding 60s window (404s are excluded). | Fix missing permissions, invalid tokens, or global rate limits. After 60s cooldown, one half-open probe verifies recovery. |
| `Shard Approaching Limit` (`[WARN]`) | A shard reached >= 2,000 guilds (hard Discord limit is 2,500/shard). | Increase shard count and/or split shards across VPSes via `SHARDS_<BOT_ID>`. |
| Multi-VPS nodes bounce/reconnect endlessly on boot | Overlapping shard ranges, mismatched `/total`, or simultaneous `IDENTIFY` bursts with `max_concurrency == 1`. | Use disjoint half-open ranges with identical `/total`, and stagger VPS restarts by `>= 5s × local_shard_count`. |

#### API, Storage & Compiler Errors

| Symptom / Error | Likely Cause | Fix |
|---|---|---|
| `401 {"error":"unauthorized"}` on `/api/v1/modules` or `/api/v1/notices` | Missing or mismatched `Authorization: Bearer <API_SECRET>` header. | Include `Authorization: Bearer <API_SECRET>` matching root `.env`. Only `/api/v1/health` is public. |
| `missing required env variable: <module_id>.BOT_TOKEN` even though `.env` exists | Lookup order mismatch — if `MODULES_DIR` is set in root `.env`, **only** `<MODULES_DIR>/<id>/.env` is checked (no fallback). Otherwise the shell checks `./modules/<id>/.env` first, then `./src/modules/<id>/.env`. | Place the `.env` file at the exact path the shell is checking (Ch. 2 lookup order), or unset `MODULES_DIR` if running locally via `cargo run`. |
| Axum panics on startup when mounting routes | Used Axum 0.7 `:param` syntax (e.g. `/:guild_id`). | Switch to Axum 0.8 brace syntax (`/{guild_id}`, `/{*rest}`). |
| `routes()` returns `0` / stale state while `start()` updates it | Two separate `ModuleCache` (or state) instances were created—one in `routes()` and one in `start()`. | Create shared state once in `create()` on your module struct and clone the handle into both `routes()` and `start()`. |
| Dashboard node (`SHARDS=none`) returns `0` / `404` for guild API routes | Route reads local `ModuleCache` or `InMemoryCache`, which receives no shard events on `SHARDS=none`. | Back multi-node `routes()` reads with shared PostgreSQL (`shell.pg()`). |
| Wrong/rounded guild or user IDs in Next.js / browser | Snowflakes serialized as JSON integers (`u64`), exceeding JS `Number.MAX_SAFE_INTEGER` (`2^53 - 1`). | Serialize and deserialize all Discord IDs as JSON `String`s. |
| `future cannot be sent between threads safely` | `std::sync::MutexGuard` or `InMemoryCache` `Reference` guard held across an `.await`. | Copy/clone needed data inside a `{ ... }` block so the guard drops before `.await`, or use `tokio::sync::Mutex`. |
| `temporary value dropped while borrowed` on `http.interaction(app_id).update_response(...)` | `InteractionClient` wasn't bound to a local variable before chaining builder calls. | Bind `let client = http.interaction(app_id);` first, then call `client.update_response(token)...`. |
| Shutdown hangs or logs `Graceful shutdown timed out` | A module loop ignores `shutdown.changed()`, fails to check `*shutdown.borrow()` on entry, or runs a drain longer than 10s. | Check `*shutdown.borrow()` at the top of loops, `select!` on `shutdown.changed()`, and cap module drains at `<= 3s`. |
