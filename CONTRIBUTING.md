# Contributing to `super-bot-shell`

Thanks for wanting to help make **`super-bot-shell`** better! Whether you're fixing a subtle Discord Gateway edge case, tightening security, improving docs, or streamlining tooling, contributions are genuinely appreciated.

---

## Core Design Philosophy

Before opening a PR, keep the shell's ground rules in mind:

1. **Keep `src/shell/` business-logic-free.** Feature-specific commands, schemas, and workflows belong in `src/modules/<module_id>/`—not in the shell core.
2. **Keep it lean and readable.** Avoid heavy abstractions, unnecessary dependencies, or complex policy engines when a small, clear implementation solves the problem.
3. **Zero first-party `unsafe`.** The shell core is pure safe Rust. If you believe an `unsafe` block is truly necessary, open an issue to discuss it first.
4. **Preserve module contracts.** Avoid breaking changes to `ShellModule`, `ModuleEnv`, `ShellHandle`, `ModuleCache`, `PriorityDispatcher`, or Axum route mounting without prior discussion.
5. **Never hide errors.** Do not silence bugs with `#[allow(...)]`, `.ok()`, `let _ =`, or silent fallbacks where an error should be logged or surfaced.

---

## Getting Started Locally

### Prerequisites
- **Rust `1.89+`** (Edition 2021) via `rustup`
- **C/C++ build toolchain** (`build-essential` on Linux, Xcode Command Line Tools on macOS, or MSVC Build Tools on Windows) for `rusqlite`'s bundled SQLite
- PostgreSQL and Redis are **optional** for running tests and the default shell

### Setup
```bash
git clone https://github.com/roundabout-0/super-bot-shell.git
cd super-bot-shell
cargo test
```

> **Note for Windows contributors:** `build.ps1`, `db.ps1`, `db.cmd`, and `db/*.ps1` are optional Windows developer helpers. The Rust shell itself builds and runs cleanly on Linux, macOS, and Windows.

---

## Required Checks Before Opening a PR

Run these locally and make sure all three pass with zero warnings:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs these checks on Linux (`stable` and MSRV `1.89`) and Windows (`stable`).

---

## Submitting a Pull Request

1. **Keep PRs focused.** One logical bug fix, hardening change, or doc update per PR is much faster to review and safer to merge than a sweeping refactor.
2. **Add a regression test** for bug fixes whenever practical.
3. **Keep docs in sync.** If your PR changes behavior, timeouts, config keys, REST retry semantics, or sharding rules, update `docs/SHELL_GUIDE.md` and/or `README.md` in the same PR.
4. **Explain the *why*.** In your PR description, briefly note:
   - What problem or edge case this solves
   - How you verified it (commands run / manual Discord test)
   - Any behavior changes or trade-offs
5. **Ask before big changes.** Please open an issue before:
   - Adding, removing, or majorly upgrading a dependency in `Cargo.toml`
   - Raising the MSRV or Rust edition
   - Changing public shell APIs, config formats, or route layouts
   - Refactoring core subsystems

---

## Reporting Bugs & Suggesting Features

- **Bugs:** Open a GitHub issue with your OS, Rust version, minimal reproduction steps, relevant logs (with **all secrets/tokens redacted**), and any output from `GET /api/v1/notices`.
- **Security bugs:** Do **not** open a public issue—see [`SECURITY.md`](SECURITY.md).
- **Feature ideas:** Open an issue explaining the real-world Discord bot use case and why it belongs in `src/shell/` rather than a standalone module.

---

## Good Areas to Contribute

- Cross-platform shell script ports for `build.ps1` and `db/*.ps1` (Linux/macOS)
- Expanded unit & integration tests (especially for `build.rs`, `shell::run`, and `gateway.rs`)
- Optional `tower-http` body limits, request timeouts, and concurrency limits for the Axum API
- Replacing `dotenvy 0.15.7` with a small, verbatim `.env` parser
- Optional Redis TLS (`rediss://`) support and boot-time health checks
- Documentation clarity and real-world module examples

---

## License

By contributing to `super-bot-shell`, you agree that your contributions will be licensed under the same **MIT License** as the project (see `LICENSE`).
