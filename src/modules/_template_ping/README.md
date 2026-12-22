# 👋 Hey, you found the ping template!

This is the friendliest place to start with `super_bot`. It's a tiny module
that says `Pong!` when you type `!ping` — and does the same thing for `/ping`
via a slash command. That's it. Copy it, run it, poke at it, break it — you
can always copy it again.

---

## What's in this folder

Just two files worth looking at:

- **`mod.rs`** — the entire module. Fully commented. Every block tells you
  *what* it does and *why*, with a pointer to the exact chapter of
  `docs/SHELL_GUIDE.md` that goes deeper. Read it top-to-bottom — it's the
  fastest way to understand how any `super_bot` module works.
- **`.env.example`** — the three values you need to fill in. Copy it to
  `.env` and put your bot's credentials there.

That's the whole module. Everything else (`Cargo.toml`, `build.rs`, the shell
itself) is the framework doing its job in the background.

---

## Make it run (3 steps)

1. **Copy this folder** somewhere under `src/modules/` with a name of your choice:

   ```bash
   cp -r src/modules/_template_ping src/modules/my_ping_mod
   ```

2. **Change `manifest.id` in `mod.rs`** to match your folder name — it's the
   very first field in the `manifest()` function. For the folder above,
   set it to `"my_ping_mod"`. (Miss this → the shell tells you with a clear
   `IdMismatch` error at boot. It's impossible to miss.)

3. **Copy `.env.example` → `.env`** inside your new folder, and fill in:

   ```dotenv
   BOT_ID=your_discord_bot_id_here
   BOT_TOKEN=your_discord_bot_token_here
   LOG_CHANNEL_ID=your_log_channel_id_here
   ```

   ⚠️ One thing to remember: `MESSAGE_CONTENT` is a **privileged intent** —
   you have to flip it on in the Discord Developer Portal (Bot → Privileged
   Gateway Intents) or `!ping` will never match. `.env.example` reminds you
   of this too. Slash commands don't need any intent — they'll work right away.

Then:

```bash
cargo run --release
```

Type `!ping` in a channel your bot can see — or pick `/ping` from Discord's
slash menu — and watch it say **Pong!**.

> **Bonus tip:** Discord takes up to an hour to show *global* slash commands
> for the first time. If `/ping` isn't there yet, that's normal — it'll show
> up eventually. For instant iteration while you're experimenting, add a
> `DEV_GUILD_ID` to your `.env` and switch the tuple in `slash_commands()`
> from `None` to `Some(dev_guild_id)` — guild commands appear immediately.

---

## Okay, now the fun part — go mess with it 🎉

You've got a working module. Don't stop at `Pong!` — try things:

- **Change the reply.** Make it say anything. Add an emoji. Send an embed
  instead of plain text. See `ShellHandle::execute` in `mod.rs` — that's
  your REST gateway.
- **Add another command.** `!hello`, `!roll`, `!uwu` — whatever. Add a
  branch in the `MESSAGE_CREATE` match and a matching arm in `commands()`.
- **Register a second slash command.** Copy the `slash_commands()` entry,
  rename it, and add a case to the `InteractionCreate` handler. The dispatch
  pattern is right there.
- **Hit the HTTP route.** `curl http://127.0.0.1:5566/api/v1/template_mod/guilds/YOUR_GUILD_ID`
  with a `Bearer` header (the shell adds auth automatically) — you'll see
  the cached channel count for that guild. Try adding a `POST` route. See
  Ch. 7 in the guide.
- **Try `ModuleCache`.** Want to count how many times someone pinged? There's
  a whole bounded, TTL'd cache service (`crate::shell::services::ModuleCache`)
  sitting right next to you. Ch. 6 shows how.
- **Try `PriorityDispatcher`.** Sending something slow like a generated
  image? `PriorityDispatcher` is the shell's way of not blocking the event
  bus. Ch. 6 §2.

There's no "wrong" experiment. The worst that happens is `cargo build` tells
you about a typo — no servers crash, no tokens leak, no databases corrupt.
You can `rm -rf src/modules/my_ping_mod` and start over in one second.

---

## Where to go when you're ready for more

- **`docs/SHELL_GUIDE.md`** — the full handbook. Every `mod.rs` comment has
  a `See Ch. N` pointer to the exact section that explains *why* that line
  is there. Start with:
  - **Ch. 3** — the `ShellModule` contract & boot lifecycle
  - **Ch. 4** — `ShellHandle`, Twilight 0.18 quirks, the 1.5s auto-defer pattern
  - **Ch. 9** — the 10 golden invariants (the rules that keep your module
    from blocking, crashing, or deadlocking)
- **`src/modules/stats/`** — a working demo module showing shell metrics in
  a Discord embed. Good next read after you've broken the ping template
  a few times.

---

*Welcome aboard. Go make something weird.* 🫡
