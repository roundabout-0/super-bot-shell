# Security Policy

Thank you for helping keep **`super-bot-shell`** and its users safe. Because this project handles Discord bot tokens, database credentials, and an authenticated HTTP API, security reports are taken seriously.

---

## Supported Versions

| Version | Supported |
|---|---|
| `0.1.x` (`main` branch) | :white_check_mark: Yes |
| Older snapshots / forks | :x: No |

---

## Reporting a Vulnerability

**Please do not open a public GitHub issue for security vulnerabilities.**

Instead, use **GitHub Private Vulnerability Reporting**:

1. Go to the repository's **Security** tab.
2. Click **Report a vulnerability**.
3. Include as much detail as possible so we can reproduce and fix the issue quickly:
   - Affected file(s), function(s), or configuration key(s)
   - Steps to reproduce or a minimal proof of concept
   - Expected vs. actual behavior and potential impact
   - Your OS, Rust version (`rustc --version`), and relevant config flags (with **all secrets redacted**)

If private reporting is not available on your view, open a brief issue asking for a private contact channel—without posting vulnerability details, tokens, or exploit steps.

---

## What to Expect

- **Acknowledgment:** Best-effort within a few days (this is a community-maintained open-source project).
- **Assessment & Fix:** We will verify the report, develop a targeted fix, and add regression tests where practical.
- **Disclosure:** Once a fix is released, we will credit you in the release notes/advisory unless you prefer to stay anonymous.

---

## Scope & Known Limitations

The following areas are **in scope** for security reports:
- Secret or credential leakage (tokens, `API_SECRET`, database URLs) in logs, errors, `Debug` output, or API responses
- Authentication or authorization bypasses on `/api/v1/*`
- Remote crashes, panics, deadlocks, or unbounded resource exhaustion reachable via Discord events or HTTP requests
- Path traversal, command injection, or unintended database destruction in `build.rs`, `src/shell/`, or `db/*.ps1`
- Introduction of unsound `unsafe` code

The following are **known limitations** already documented in `README.md` and `docs/SHELL_GUIDE.md` (improvements and PRs are welcome, though they do not require private disclosure on their own):
- **HTTP API ingress:** `API_BIND` defaults to loopback (`127.0.0.1:5566`) and does not yet ship built-in rate limiting, global request timeouts, or custom body-size limits. Always place a TLS + rate-limiting reverse proxy (e.g., Caddy or Nginx) in front before exposing it publicly.
- **Redis TLS & startup check:** Redis connections are initialized lazily and `rediss://` TLS is not enabled by default; run remote Redis over a private network or encrypted tunnel (WireGuard / Tailscale / SSH).
- **`.env` parsing (`dotenvy 0.15.7`):** `dotenvy` is unmaintained, expands `$VAR` inside values, and walks parent directories if root `.env` is missing (parse errors themselves are redacted).
- **TLS provider:** `rustls` currently uses `ring` rather than `aws-lc-rs`.
- **Feature modules:** Vulnerabilities in third-party or private modules outside `src/shell/` should be reported to that module's maintainer.

---

## Safe Deployment Checklist

- Never commit `.env`, `.modules.toml`, or `data/*.db` files.
- Generate a strong `API_SECRET` (at least 64 random hex characters) with no whitespace or control characters.
- Keep `API_BIND=127.0.0.1:5566` behind HTTPS + rate limiting—never bind `0.0.0.0` directly to the public internet.
- Use `https://` or an encrypted private link (WireGuard / mTLS) for `DISCORD_REST_PROXY_URL`.
- Run `db/migrate.ps1` only against `_dev` shadow databases; review generated SQL before applying migrations.
