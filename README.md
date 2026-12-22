<div align="center">

<h1>Super Bot $hell 🥇</h1>

<p>
  <strong>Stop paying the multi-bot RAM tax. Stop untangling monoliths.</strong><br/>
  A headless Rust runtime for multi-bot Discord systems — run 1 to 20+ bots in one process with a base footprint under 6 MB, and scale to 100k+ guilds.
</p>

<p>
  <a href="#-why-this-exists">Why This Exists</a>
  &nbsp;&nbsp;•&nbsp;&nbsp;
  <a href="#-what-it-handles">Capabilities</a>
  &nbsp;&nbsp;•&nbsp;&nbsp;
  <a href="#-architecture">Architecture</a>
  &nbsp;&nbsp;•&nbsp;&nbsp;
  <a href="#-scaling-to-100k-guilds">Scaling</a>
  &nbsp;&nbsp;•&nbsp;&nbsp;
  <a href="#-5-minute-setup-guide">5-Minute Setup</a>
  &nbsp;&nbsp;•&nbsp;&nbsp;
  <a href="docs/SHELL_GUIDE.md">Handbook</a>
</p>

<br/>

<p>
  <img src="https://img.shields.io/badge/Rust-2021-E57324?style=for-the-badge&logo=rust&logoColor=white" alt="Rust 2021" />
  <img src="https://img.shields.io/badge/Twilight-0.18-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Twilight 0.18" />
  <img src="https://img.shields.io/badge/Tokio-Async-18181B?style=for-the-badge&logo=rust&logoColor=white" alt="Tokio" />
  <img src="https://img.shields.io/badge/Axum-0.8-1F6FEB?style=for-the-badge&logo=rust&logoColor=white" alt="Axum 0.8" />
  <img src="https://img.shields.io/badge/License-MIT-2EA043?style=for-the-badge" alt="MIT License" />
</p>

</div>

<br/>

---
<div>
    <img src="docs/assets/hero-puzzle.jpeg" alt="super-bot-shell modular puzzle architecture" width="100%" />
</div>

## 🎀 Why This Exists

Every growing Discord project runs into the same architectural wall:

* **Build one monolith** — touching the ticket system risks breaking voice logging, and splitting heavy load onto a second VPS means untangling half the codebase.
* **Run 10 separate Node or Python bots** — you're suddenly burning **2+ GB of RAM**, duplicating Gateway caches, fighting DB connection limits, and maintaining 10 deploy pipelines.

**`super-bot-shell` treats the runtime like an OS kernel and your features like plug-in cartridges.**

The shell owns all the heavy infrastructure—WebSockets, sharding, caches, rate limits, anti-ban protection, DB pools, graceful shutdown, and an authenticated HTTP gateway—while knowing **zero** business logic. Drop a module folder into `src/modules/`, run `cargo build`, and it's online. Delete the folder, rebuild, and it's cleanly gone.

```text
$ cargo run --release
  INFO super_bot::shell::storage: PostgreSQL pool connected max_connections=20
  INFO super_bot::shell::storage: Redis pool initialized
  INFO super_bot::shell::storage: SQLite WAL worker initialized path=./data/shell.db
  INFO super_bot::shell: Discovered modules and deduplicated bot configurations module_count=4 unique_bots=3
  INFO super_bot::shell::gateway: Starting Discord gateway shards local_shards=1 total_shards=1
  INFO super_bot::shell::api: Dashboard API server listening addr=127.0.0.1:5566 base_path="/api/v1"
```

> [!NOTE]
> **Measured `--release` Footprint:** **~6.2 MB** private memory (`~22.6 MB` working set) on Windows x64 with SQLite WAL, Axum API, and an active Discord bot connected—leaving almost your entire VPS free for image rendering, telemetry, and more bots.


## 🔬 Project Status & Early Release Disclaimer

This is the initial **`v0.1.0` public release**.

While the core runtime, memory safety, and sharding logic have undergone multiple rigorous audit passes, **this software is fresh into the wild**. 

It has not yet seen millions of real-world production events across every bizarre server topology, custom permission setup, or edge-case network environment. You might encounter subtle bugs, unhandled Discord edge cases, or security oversights that slipped through testing.

> [!WARNING]
> **Use in production with appropriate caution.** If you deploy this for critical infrastructure, monitor your logs and test your modules in a staging guild first.

### Known Limitations & Upstream Caveats
To be transparent with anyone deploying `super-bot-shell`:
* **HTTP API Protection:** The built-in Axum server defaults to loopback (`127.0.0.1:5566`) and does **not** include built-in rate limiting, global request timeouts, or custom body-size limits yet. Always place it behind a reverse proxy (Caddy/Nginx) with TLS and rate limiting before exposing it publicly.
* **Redis Connections:** Redis URLs are initialized lazily (not pinged at boot) and TLS (`rediss://`) is not enabled in the default build—use a private network/VPC or SSH/WireGuard tunnel for remote Redis.
* **`.env` Parsing (`dotenvy 0.15.7`):** `dotenvy` expands `$VAR` inside values, walks parent directories if root `.env` is missing, and is no longer actively maintained. Wrap values with spaces in quotes and avoid literal `$` in secrets (parse errors themselves are redacted so secrets are not printed to logs).
* **`sqlx 0.8.6` + PgBouncer + TLS:** When running through **PgBouncer transaction mode** with `tls-rustls`, avoid aggressive `statement_timeout` cancellations due to upstream `transact-rs/sqlx#4449` (shutdown is timeout-bounded, but mid-runtime pool slots can wedge). Direct Postgres and SQLite deployments are unaffected.
* **TLS Crypto Provider (`rustls` + `ring`):** Uses `ring` (no post-quantum key exchange yet) instead of `aws-lc-rs` to avoid extra C/CMake build requirements across platforms.

### 🤝 Help Shape the Shell (Issues & PRs Welcome!)
If you break the shell, catch a memory leak, spot an unhandled Gateway close code, or discover a security loophole:
* **Don't stay silent:** [Open an Issue](https://github.com/roundabout-0/super-bot-shell/issues) with reproduction steps and logs.
* **Even better:** Hack on the code, fix the issue, and **open a Pull Request**! Clean, well-tested contributions to the shell core, docs, and tooling are deeply appreciated.

### 🗺️ What's Ahead
* **Native `songbird` Voice Pipeline** — Bringing high-performance, low-latency audio support to feature modules (music, real-time voice recording, TTS).
* **Cluster Deployment Tooling** — Streamlined Docker and Kubernetes presets for multi-node fleets.


## ⚡ What It Handles

| Pillar | What You Get Out of the Box |
|---|---|
| **Drop-In Discovery** | `build.rs` auto-wires `src/modules/<name>/mod.rs` at compile time. Prefix any folder with `_` (`_template_ping`, `_wip`) to exclude it cleanly. |
| **Multi-Bot Deduplication** | Share one `BotID` across 10 modules (merged into 1 WebSocket, 1 HTTP client, 1 cache, and Shard-0-only slash sync), or listen on Bot A and respond via Bot B. |
| **Isolated Configs** | Root `.env` holds global infra; each module's `.env` loads into a private `ModuleEnv` map without touching global `std::env`—zero token collisions. |
| **Zero-Copy & Lean RAM** | `EventTypeFlags` drops unwanted JSON *before* parsing. Enabled events sync the bot's isolated `InMemoryCache` first, then broadcast `Arc<Event>` pointers. |
| **Anti-Ban REST Shield** | `shell.execute()` runs once (safe for `POST`) and `shell.execute_idempotent()` adds jittered `5xx`/timeout retries; both share a per-IP/proxy sliding-window circuit breaker (with half-open probe) on `401`/`403`/`429` spikes. |
| **Built-In Services** | `ModuleCache<K, V>` (bounded TTL + atomic `upsert`/`drain_all` for XP counters) and `PriorityDispatcher<J>` (3-lane HTTP queue with a dedicated `High` fast lane). |
| **Multi-DB Persistence** | Default & named pools (`pg_named`, `redis_named`, `sqlite_named`). SQLite runs on path-deduplicated WAL OS threads with automatic `TRUNCATE` checkpoints on exit. |
| **Dashboard API & Telemetry** | `Axum 0.8` mounts each module's router at `/api/v1/<id>/*` behind constant-time Bearer auth & CORS, paired with `NoticeBoard` alerts and `shell.shard_statuses()`. |


## ⚖️ How It Compares

| | 10 Separate Node / Python Bots | Monolithic Single Bot | **`super-bot-shell`** |
|---|---|---|---|
| **Memory (10 bots, lean cache)** | 1.5 – 3.0 GB | 200 – 600 MB | **~6 – 30 MB** |
| **Adding / removing features** | Separate repos & process managers | Untangle imports & shared state | **Drop or delete folder -> rebuild** |
| **Sharing 1 `BotID` across modules** | Impossible across processes | Manual dispatch & slash overwrites | **Auto-deduped + Shard-0 slash sync** |
| **SQLite under async traffic** | Separate files or lock errors | `SQLITE_BUSY` & stalled heartbeats | **Dedicated WAL OS worker per file** |
| **Dashboard REST endpoints** | 10 separate ports / proxies | Hardcoded routes in monolith | **Auto-mounted `/api/v1/<id>/*` + auth** |
| **Scaling to a 2nd VPS** | Re-architect deployment | Major refactor | **Move module folders or slice `SHARDS`** |


## 🧮 Architecture

<div align="center">

<img src="docs/assets/architecture.jpeg" alt="super-bot-shell runtime architecture" width="100%" />

</div>


## 🔀 Module Offloading (Moving Load to a 2nd VPS)

When one module gets heavy, you don't rewrite anything—just spin up the shell on a second VPS and move that module's folder (and `.env`) over. **The golden rule: keep `BotID`s disjoint unless explicitly sharded.**

### ✅ The Right Way (Disjoint `BotID`s)
```mermaid
flowchart LR
    D1["Discord Gateway<br/>Bot 111… · Shard 0/1"]
    V1["VPS #1<br/>mod_a · Bot 111…<br/>Independent Session"]
    DB[("Shared Infra<br/>PostgreSQL · Redis<br/>(Optional)")]
    V2["VPS #2<br/>mod_b · Bot 222…<br/>Independent Session"]
    D2["Discord Gateway<br/>Bot 222… · Shard 0/1"]

    D1 <-->|"OK"| V1
    V1 <--> DB
    DB <--> V2
    V2 <-->|"OK"| D2

    classDef discord fill:#312e81,stroke:#818cf8,color:#f8fafc,stroke-width:1.5px;
    classDef ok fill:#14532d,stroke:#4ade80,color:#f8fafc,stroke-width:1.5px;
    classDef infra fill:#1e293b,stroke:#60a5fa,color:#f8fafc,stroke-width:1.5px;
    class D1,D2 discord;
    class V1,V2 ok;
    class DB infra;
```

| Pattern | Result |
|---|---|
| **VPS #1 runs `mod_a` (`Bot 111...`) · VPS #2 runs `mod_b` (`Bot 222...`)** | **Clean zero-conflict scaling.** Each VPS manages its own independent Discord WebSocket and rate limits while optionally sharing PostgreSQL and Redis. |

---

### ❌ The Wrong Way (Same `BotID` Running Unsharded on Two VPSes)
```mermaid
flowchart LR
    D1["Discord Gateway<br/>Bot 111… · Shard 0/1"]
    V1["VPS #1<br/>mod_a · Bot 111…<br/>Duplicate Session"]
    DB[("Shared Infra<br/>PostgreSQL · Redis<br/>(Optional)")]
    V2["VPS #2<br/>mod_b · Bot 111…<br/>Duplicate Session"]
    D2["Same Bot Gateway<br/>Bot 111… · Shard 0/1"]

    D1 <-->|"Kicks & Loops"| V1
    V1 <--> DB
    DB <--> V2
    V2 <-->|"Kicks & Loops"| D2

    classDef clash fill:#7f1d1d,stroke:#ef4444,color:#fef2f2,stroke-width:2px;
    classDef bad fill:#450a0a,stroke:#f87171,color:#f8fafc,stroke-width:1.5px;
    classDef infra fill:#1e293b,stroke:#60a5fa,color:#f8fafc,stroke-width:1.5px;
    class D1,D2 clash;
    class V1,V2 bad;
    class DB infra;
```
| Anti-Pattern | What Happens |
|---|---|
| **VPS #1 runs `mod_a` (`Bot 111...`) · VPS #2 runs `mod_b` (`Bot 111...`) without `SHARDS`** | **Infinite session kick loop.** Both nodes claim Shard `0` for `Bot 111...`—Discord disconnects them back and forth and events drop. *(Need the same `BotID` on multiple VPSes? Use `SHARDS_<BOT_ID>` below!)* |


## 🌍 Scaling to 100k+ Guilds
```mermaid
flowchart LR
    subgraph EDGE["1. Edge"]
        CADDY["Caddy / Nginx<br/>TLS + Rate Limit"]
    end

    subgraph CLUSTER["2. Shell Cluster"]
        DASH["Dashboard Node<br/>SHARDS=none · /api/v1/*"]
        N1["Bot Node #1<br/>0..10/20 · Syncs /"]
        N2["Bot Node #2<br/>10..20/20"]
    end

    subgraph SHARED["3. Shared Infra"]
        DB[("PostgreSQL + PgBouncer<br/>& Redis")]
        PROXY["twilight-http-proxy<br/>50 req/s Global"]
    end

    subgraph EXT["4. Discord"]
        DGW["Discord Gateway<br/>(WebSockets)"]
        DREST["Discord REST API"]
    end

    CADDY --> DASH
    DASH <--> DB
    N1 <--> DB
    N2 <--> DB
    N1 --> PROXY
    N2 --> PROXY
    PROXY <--> DREST
    N1 <-->|"Shards 0..9"| DGW
    N2 <-->|"Shards 10..19"| DGW

    classDef edge fill:#0f172a,stroke:#38bdf8,color:#f8fafc,stroke-width:1.5px;
    classDef node fill:#14532d,stroke:#4ade80,color:#f8fafc,stroke-width:1.5px;
    classDef shared fill:#1e293b,stroke:#94a3b8,color:#f8fafc,stroke-width:1.5px;
    classDef discord fill:#312e81,stroke:#818cf8,color:#f8fafc,stroke-width:1.5px;
    class CADDY edge;
    class DASH,N1,N2 node;
    class DB,PROXY shared;
    class DGW,DREST discord;
```

Start on a single $5 VPS with zero sharding config, then scale across a cluster using the **exact same compiled binary**:

| Guild Scale | Deployment Pattern |
|---|---|
| **1 – 5,000 guilds** | Single VPS. Leave `SHARDS` and `DISCORD_REST_PROXY_URL` unset—autosharding handles everything locally. |
| **5,000 – 20,000 guilds** | Single VPS + dedicated PostgreSQL & Redis instance. |
| **20,000 – 100,000+ guilds** | **N Bot Nodes** (`SHARDS_<BOT_ID>=start..end/total`) + **1 Dashboard Node** (`SHARDS=none`) + central [`twilight-http-proxy`](https://github.com/twilight-rs/http-proxy) (`DISCORD_REST_PROXY_URL`) + shared Postgres & Redis. |

## 🦀 A Taste of Module Code

Zero shell edits, zero rate-limit plumbing—just declare what you need and react:

```rust
// Inside src/modules/_template_ping/mod.rs
fn manifest(&self, env: &ModuleEnv) -> Result<ModuleManifest, ModuleError> {
    Ok(ModuleManifest {
        id: "ping",
        name: "Ping",
        version: "1.0.0",
        bots: vec![BotDeclaration {
            bot_id: env.parse_id("BOT_ID")?,
            token: env.require("BOT_TOKEN")?.to_owned(),
            intents: Intents::GUILDS | Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT,
            event_types: EventTypeFlags::MESSAGE_CREATE,
            cache_resources: ResourceType::GUILD | ResourceType::CHANNEL,
        }],
    })
}
```

> [!TIP]
> **Built for AI-Assisted & Team Development:** Give **`docs/SHELL_GUIDE.md`** to your teammates or AI coding agents—every trait, concurrency invariant, sharding pitfall, and Twilight 0.18 quirk is documented in one verified handbook. *(Full working starter: `src/modules/_template_ping/`.)*


## ⚡ 5-Minute Setup Guide

> [!IMPORTANT]
> **Assumed prerequisites:** `rustup` (Rust 1.89+, Edition 2021) and a C/C++ build toolchain (`gcc`/`cc` on Linux/macOS, MSVC Build Tools on Windows — required for `rusqlite`'s bundled SQLite). If both are already installed, the setup below takes ~5 minutes. If not, run the commands in Step 1 first — budget ~20–40 minutes for the C++ build tools download on Windows.

Get `super-bot-shell` and the live showcase module (`src/modules/stats/`) running from scratch on any fresh machine.

---

### Step 1: Prerequisites

**Required — Rust + C/C++ build toolchain** (skip if already installed):

<details open>
<summary><strong>🪟 Windows (PowerShell)</strong></summary>

```powershell
# Install Rust toolchain
winget install Rustlang.Rustup -e
rustup default stable

# Required for rusqlite's bundled SQLite C compilation
winget install Microsoft.VisualStudio.2022.BuildTools --override "--passive --add Microsoft.VisualStudio.Workload.VCTools"
```

</details>

<details>
<summary><strong>🐧 Linux (Ubuntu / Debian)</strong></summary>

```bash
# Compiler + SSL headers (required for rusqlite's bundled SQLite + TLS)
sudo apt update && sudo apt install -y build-essential curl pkg-config libssl-dev

# Install Rust
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
```

</details>

<details>
<summary><strong>🍎 macOS (Homebrew)</strong></summary>

```bash
# Xcode Command Line Tools (compiler toolchain)
xcode-select --install

# Install Rust
brew install rustup-init
rustup-init -y && source "$HOME/.cargo/env"
```

</details>

**Optional — PostgreSQL + Redis** (skip if you just want to try the shell with SQLite only — the `stats` embed shows `Disabled` for these two subsystems when unset):

<details>
<summary><strong>🪟 Windows (PowerShell)</strong></summary>

```powershell
winget install PostgreSQL.PostgreSQL.16 -e
winget install Memurai.Developer -e   # Redis-compatible server on Windows
```

</details>

<details>
<summary><strong>🐧 Linux (Ubuntu / Debian)</strong></summary>

```bash
sudo apt install -y postgresql postgresql-contrib redis-server
sudo systemctl enable --now postgresql redis-server
```

</details>

<details>
<summary><strong>🍎 macOS (Homebrew)</strong></summary>

```bash
brew install postgresql@16 redis
brew services start postgresql@16
brew services start redis
```

</details>

---

### Step 2 (Optional): Initialize PostgreSQL

**Skip this step if you're only using SQLite** — the shell boots cleanly without PostgreSQL (and Redis needs no init step — it's just a running server).

The shell and development migration tooling use an application role with `CREATEDB` privileges:

<details>
<summary><strong>Windows (PowerShell)</strong></summary>

```powershell
psql -U postgres -c "CREATE USER super_bot_app WITH PASSWORD '1234' CREATEDB;" -c "CREATE DATABASE super_bot OWNER super_bot_app;" -c "CREATE DATABASE super_bot_dev OWNER super_bot_app;"
```

</details>

<details>
<summary><strong>Linux (Bash)</strong></summary>

```bash
sudo -u postgres psql -c "CREATE USER super_bot_app WITH PASSWORD '1234' CREATEDB;" -c "CREATE DATABASE super_bot OWNER super_bot_app;" -c "CREATE DATABASE super_bot_dev OWNER super_bot_app;"
```

</details>

<details>
<summary><strong>macOS (Zsh)</strong></summary>

```bash
psql postgres -c "CREATE USER super_bot_app WITH PASSWORD '1234' CREATEDB;" -c "CREATE DATABASE super_bot OWNER super_bot_app;" -c "CREATE DATABASE super_bot_dev OWNER super_bot_app;"
```

</details>

---

### Step 3: Configure Root Environment

Copy the root template:

```bash
# Windows (PowerShell)
Copy-Item .env.example .env

# Linux / macOS
cp .env.example .env
```

Generate a 64-character random hex secret for `API_SECRET` and paste it into `.env`:

```bash
# Windows (PowerShell)
-join ((1..32) | ForEach-Object { "{0:x2}" -f (Get-Random -Minimum 0 -Maximum 256) })

# Linux / macOS (Bash / Zsh)
openssl rand -hex 32
```

**Your root `.env` should contain at minimum:**

```dotenv
# SQLite WAL database (default: ./data/shell.db)
SQLITE_PATH="./data/shell.db"
API_ENABLED=true
API_BIND=127.0.0.1:5566
API_SECRET=your_generated_64_character_hex_secret_here
```

**Optional — uncomment if you installed PostgreSQL and/or Redis in Steps 1–2:**

```dotenv
# PostgreSQL (local dev only — switch to sslmode=require for remote hosts; adjust port to match your install)
# DATABASE_URL="postgres://super_bot_app:1234@127.0.0.1:5433/super_bot?sslmode=disable"

# Redis
# REDIS_URL="redis://127.0.0.1:6379"
```

> [!NOTE]
> The `stats` embed shows `Disabled` for PostgreSQL and Redis when those URLs aren't set. Everything else — SQLite, Discord gateway, REST, Axum API, shard telemetry — works identically either way.

---

### Step 4: Configure the Live `stats` Module

Open **`src/modules/stats/.env`** and configure your Discord bot credentials:

```dotenv
BOT_ID=123456789012345678
BOT_TOKEN=your_bot_token_here

# Recommended for development: instant slash command sync in your test guild
DEV_GUILD_ID=your_test_guild_id_here

COMMAND_PREFIX=!
```

> [!IMPORTANT]
> **Discord Developer Portal Checklist:**
> 1. **Bot Scope:** Invite your bot with `bot` + `applications.commands` scopes enabled.
> 2. **Privileged Gateway Intents:** Go to **Discord Developer Portal ➔ Your Bot ➔ Bot ➔ Privileged Gateway Intents** and enable **Message Content Intent** (required so `!stats` can read message prefixes).

---

### Step 5: Build & Run

Run the production-optimized release binary:

```bash
cargo run --release
```

You should see all subsystems initialize cleanly:

```text
INFO super_bot::shell::storage: SQLite WAL worker initialized path=./data/shell.db
INFO super_bot::shell: Discovered modules and deduplicated bot configurations module_count=1 unique_bots=1
INFO super_bot::shell::gateway: Starting Discord gateway shards local_shards=1 total_shards=1
INFO super_bot::shell::api: Mounted module API routes prefix=/api/v1/stats
INFO super_bot::shell::api: Dashboard API server listening addr=127.0.0.1:5566 base_path="/api/v1"
INFO super_bot::shell: Module started module="stats"
```

*(If you enabled PostgreSQL and Redis in Step 3, two extra lines appear at the top: `PostgreSQL pool connected max_connections=20` and `Redis pool initialized`.)*

#### Test Live In Discord:
* Type **`/stats`** or **`!stats`** in any channel your bot can see.
* Click **`[ 🔄 Refresh ]`** to watch shard telemetry, SQLite roundtrip latency, and event velocity update live.

#### Test the Embedded Dashboard API:
```bash
# Public liveness probe
curl http://localhost:5566/api/v1/health
# {"status":"ok"}

# Module-mounted telemetry overview (Protected via Bearer Token)
curl -H "Authorization: Bearer your_api_secret_here" http://localhost:5566/api/v1/stats/overview
```

## 📚 Where to Go Next

* **Read the Full Technical Manual:** Check out **[`docs/SHELL_GUIDE.md`](docs/SHELL_GUIDE.md)** for a deep dive into the `ShellModule` trait, atomic slash command syncing, memory limits, and the `PriorityDispatcher` backpressure engine.
* **Build a New Feature Module:** Copy `src/modules/_template_ping/` to `src/modules/<your_feature_name>/`, edit `manifest.id`, and run `cargo run`.
* **Scale Across Multiple VPS Nodes:** See **Chapter 8** of `docs/SHELL_GUIDE.md` for multi-VPS distributed sharding (`SHARDS=<start>..<end>/<total>`) and centralized REST rate-limiting via `twilight-http-proxy`.


## ❤️ Acknowledgments & Credits

`super-bot-shell` was born out of an uncompromising desire to build a Discord bot runtime that is truly lightweight, modular, and uncompromisingly fast. This project would not have been possible without:

* **My Tiny Brain Cells Behind the Architecture:** Conceived, directed, and rigorously designed with strict standards—refusing shortcuts, demanding zero-coupling modularity, and insisting on systems-level performance from day one.
* **Google's Gemini (Free Tier Models):** The relentless pair-programming copilot through late-night refactors, multi-round security audits, edge-case debugging, and thousands of lines of idiomatic Rust.
* **The [Twilight Ecosystem](https://github.com/twilight-rs/twilight):** Quite simply the best Discord library in existence for high-scale, low-memory systems. Without Twilight's modular design and lean zero-copy philosophy, a ~6 MB multi-bot footprint would be impossible.
* **The Discord API & Developer Platform:** For building a powerful, real-time Gateway protocol and deterministic sharding system that allows bots to scale across global fleets.
* **The Rust Language & Community:** For providing fearless concurrency, zero-cost abstractions, and a compiler that refuses to let bugs hide in production.
* **The Open-Source Giants:** Immense gratitude to the maintainers of **[Tokio](https://tokio.rs)**, **[Axum](https://github.com/tokio-rs/axum)**, **[SQLx](https://github.com/launchbadge/sqlx)**, **[rusqlite](https://github.com/rusqlite/rusqlite)**, **[deadpool](https://github.com/kals/deadpool)**, and **[tracing](https://tokio.rs/tokio/topics/tracing)**. You build the bedrock that makes modern software reliable.

<br/>

<div align="center">

Made with 🦀 Rust, lots of late-night grit, and a passion for clean systems.  

</div>
