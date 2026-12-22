> **Platform Note:** These files and this migration pipeline were originally written for a Windows dev environment. If you are on macOS or Linux, feel free to port the scripts for an easy PostgreSQL workflow—or simply delete `db\` and root `db.ps1`/`db.cmd` altogether (the Rust shell itself does **not** depend on Prisma or PowerShell).

> **⚠️ Warning & Disclaimer:** This custom migration pipeline is not an official or fully verified method; it can contain bugs, edge cases, or produce unexpected schema diffs. **Always thoroughly inspect and verify the generated `migration.sql` output yourself** before applying it to any staging or production database.

# `db/` — Prisma-to-SQLx PostgreSQL Migration Pipeline

## What Is This?
A lightweight local developer pipeline that connects **Prisma 6** (for declarative schema modeling and SQL diffing) with **`sqlx-cli`** (for executing and checksum-tracking real SQL migrations against PostgreSQL).

Your Rust binary never uses Node.js or Prisma at runtime—Prisma is only a local code-gen/diffing tool that emits plain `.sql` files into `../migrations/`.

---

## Why Use This Pipeline?
* **No hand-written boilerplate SQL:** Define tables, indexes, foreign keys, and defaults cleanly in `db/schema.prisma`, and let Prisma generate exact PostgreSQL DDL.
* **No runtime coupling:** Production servers only ever see standard `.sql` files executed by `sqlx` (zero Node.js, zero Prisma Client needed on your VPS).
* **Zero silent drift:** Every migration replays from scratch on a clean shadow database (`super_bot_dev`), and `check-drift.ps1` verifies your live database matches `schema.prisma` byte-for-byte.
* **Safe to remove:** Because the shell is database-schema agnostic, any team or user who prefers raw `sqlx migrate add`, Diesel, Atlas, or manual SQL can delete these scripts without touching `src/`.

---

## Files in This Pipeline

### Inside `db/`
| File | Role |
|---|---|
| `schema.prisma` | Declarative PostgreSQL schema (single source of truth for your tables) |
| `migrate.ps1` | Validates `schema.prisma`, rebuilds `super_bot_dev`, replays `../migrations/`, diffs changes, and outputs a timestamped `.sql` file |
| `apply.ps1` | Shows migration status, runs pending `sqlx` migrations on target DB, and triggers `check-drift.ps1` |
| `check-drift.ps1` | Checks for pending `sqlx` migrations and diffs the live DB against `schema.prisma` |
| `set-profile.ps1` | One-time PowerShell profile setup so you can run `db ...` directly without typing `.\` |

### In Project Root (`../`)
| File / Dir | Role |
|---|---|
| `../db.cmd` | Windows CMD shim that forwards `db <args>` into `../db.ps1` |
| `../db.ps1` | Master CLI router (`migrate`, `apply`, `check-drift`, `help`) calling the scripts in `db/` |
| `../migrations/` | Ordered, timestamped `.sql` migration files executed by `sqlx` |

---

## Prerequisites

1. **PostgreSQL 16** *(or <= 17 — **avoid PostgreSQL 18+**, as Prisma 6's schema engine can crash introspecting PG 18 `NOT NULL` catalog rows)*.
2. **Prisma v6 CLI:**
   ```powershell
   npm install -g prisma@6
   ```
3. **SQLx CLI (Rustls + Postgres):**
   ```powershell
   cargo install sqlx-cli --no-default-features --features rustls,postgres
   ```
4. **Database Role & Shadow DB:**
   Your dev role **must** have `CREATEDB` so `migrate.ps1` can drop and recreate `super_bot_dev`:
   ```sql
   CREATE USER super_bot_app WITH PASSWORD '1234' CREATEDB;
   CREATE DATABASE super_bot OWNER super_bot_app;
   CREATE DATABASE super_bot_dev OWNER super_bot_app;
   ```
5. **Optional — Run `db\set-profile.ps1` Once:**
   Lets you type `db migrate ...` directly in PowerShell without `.\` (only invokes `.\db.cmd` when present in your current folder):
   ```powershell
   .\db\set-profile.ps1
   ```
   *(If skipped, just prefix commands with `.\`, e.g. `.\db check-drift`.)*

---

## How the Pipeline Works

```text
  1. Edit db\schema.prisma
            │
            ▼  db migrate <name>
  2. migrate.ps1
       ├─ Runs `prisma validate` on db\schema.prisma
       ├─ Drops & recreates `super_bot_dev`
       ├─ Replays all existing ../migrations/*.sql onto `super_bot_dev`
       ├─ Diffs `super_bot_dev` vs `schema.prisma` using `prisma migrate diff`
       ├─ Writes ../migrations/<UTC_TIMESTAMP>_<name>.sql (UTF-8, no BOM, LF)
       └─ Scans for destructive SQL (DROP TABLE / DROP COLUMN / TRUNCATE)
            │
            ▼  (Review the generated .sql file!)
            │
            ▼  db apply migration
  3. apply.ps1
       ├─ Shows `sqlx migrate info` (before)
       ├─ Runs `sqlx migrate run` against target DATABASE_URL
       ├─ Shows `sqlx migrate info` (after)
       ├─ Optional `-Prepare`: runs `cargo sqlx prepare`
       └─ Runs check-drift.ps1 (unless `-SkipDriftCheck`)
            │
            ▼
  4. check-drift.ps1
       ├─ Fails if any SQLx migration is still pending
       └─ Runs `prisma migrate diff --exit-code` against live DB
          (exit 0 = synced | exit 2 = drift detected)
```

---

## Command Cheat Sheet (Run from Project Root)

| Command | What It Does |
|---|---|
| `db migrate <name>` | Validates `schema.prisma` and generates `migrations/<ts>_<name>.sql` |
| `db apply migration` | Applies pending migrations to `DATABASE_URL` and verifies 0 drift |
| `db apply migration -SkipDriftCheck` | Applies pending migrations without running `check-drift.ps1` |
| `db apply migration -Prepare` | Also refreshes `.sqlx/` offline cache *(only needed if `sqlx` macros are enabled)* |
| `db check-drift` | Checks pending migrations and diffs live DB against `schema.prisma` |
| `db help` | Prints CLI usage |

**Override target or shadow DB without editing `.env`:**
```powershell
db apply migration -DatabaseUrl "postgres://user:pass@host:5432/prod_db"
db migrate init -DevUrl "postgres://super_bot_app:1234@127.0.0.1:5433/super_bot_dev?sslmode=disable"
```

---

## Critical Rules

1. **NEVER remove `model SqlxMigration` (`@@map("_sqlx_migrations")`) from `db/schema.prisma`.**
   Without it, Prisma sees SQLx's tracking table as unmanaged and tries to emit `DROP TABLE "_sqlx_migrations"`:
   ```prisma
   model SqlxMigration {
     version        BigInt   @id
     description    String
     installed_on   DateTime @default(now()) @db.Timestamptz(6)
     success        Boolean
     checksum       Bytes
     execution_time BigInt

     @@map("_sqlx_migrations")
   }
   ```
2. **NEVER edit or delete an already-applied `.sql` file in `../migrations/`.**
   SQLx validates SHA checksums against `_sqlx_migrations`. Always generate a new migration to make further changes.
3. **Review destructive warnings before running `db apply migration`.**
   If you renamed a column in `schema.prisma`, Prisma generates `DROP COLUMN` + `ADD COLUMN`. Rewrite it to `ALTER TABLE ... RENAME COLUMN ...` before applying so you don't lose data.
4. **Target URL resolution order (`apply.ps1` & `check-drift.ps1`):**
   `-DatabaseUrl` flag ➔ `$env:DATABASE_URL` ➔ `DATABASE_URL` in `../.env` (throws if none are set).
5. **Quote URLs with spaces or special characters** in `.env`, and avoid unencoded `@`, `#`, `?`, `/` inside passwords.
