# Vesper

**A voice-first personal assistant for Windows, written in Rust.**

Vesper lives in the system tray, listens when you hold a key, answers in a cloned human voice, and
quietly keeps an eye on your day: your calendar, inbox, deadlines, notes and what's on your screen.
It uses the `claude` CLI as its brain and gives it a set of local tools through its own
[MCP](https://modelcontextprotocol.io) server, so it can actually *do* things (add a reminder,
log an expense, open an app, search your notes) rather than just talk about them.

It started life as a Python app and was rewritten in Rust as a single native executable: one
process, no Python runtime for the core, ~13k lines across 34 modules, with 80+ tests.

---

## Highlights

- **Talk to it like a person.** Push-to-talk speech recognition runs locally with Whisper. Replies
  stream back sentence by sentence in a cloned voice (Chatterbox Turbo), written to be *spoken*:
  contractions, natural pauses, the occasional `[chuckle]` or `[sigh]` performed by the voice.
- **It acts, safely.** About 30 tools: calendar, reminders, Gmail triage, notes, finance, files,
  windows, volume and media. Anything that changes your data shows an approval card first, and
  you can approve it by clicking or just saying "yeah, go ahead".
- **It notices things.** A background heartbeat delivers briefings and deadline nudges; an ambient
  agent watches for app switches, long focus sessions, upcoming meetings and new downloads, and
  decides on its own whether something is worth saying.
- **It remembers.** Conversation turns and facts go into a local SQLite memory with hybrid search
  (FTS5 keyword plus MiniLM vector embeddings via `sqlite-vec`), and a daily reflection distils
  the day into notes in your vault.
- **It looks after itself.** Self-updates from this repo, relaunches after a crash, starts with
  Windows if you want it to, and writes a rolling log of anything that goes wrong.

## Screens and surfaces

| Surface | What it is |
| --- | --- |
| **Orb window** | WebView2 UI: animated orb with lip-synced face, chat, and tabs for notices, calendar, reminders, deadlines, finance, jobs, apps, usage and settings |
| **Speaking capsule** | A small always-on-top popup that shows what Vesper is saying while the main window is hidden |
| **Tray** | Show, pause, update, Start with Windows, quit |
| **Quick bar** | `Ctrl+Alt+Space` (rebind in Settings → Keybinds) opens a Spotlight-style box: type a request, read the reply, Esc to close |
| **Notifications** | While the window is hidden, briefings, nudges and timers also land as Windows toasts; proactive speech is held while a full-screen app, game or presentation is up |
| **Selected text** | `Ctrl+Alt+E` (rebindable) sends whatever you've selected in any app to the quick bar: say "translate to Malay" or "make this shorter", then **Replace selection** pastes the answer over it |
| **Hotkeys** | Push-to-talk, show/hide, quick bar, all rebindable in Settings |

## Architecture

```mermaid
flowchart LR
    Mic[Push-to-talk mic] --> Whisper[Whisper STT<br/>local]
    Whisper --> App
    UI[Orb WebView2 UI] <-->|WebSocket + HTTP<br/>127.0.0.1, session token| App

    subgraph App[vesper.exe]
        direction TB
        Brain[Brain<br/>claude CLI session]
        Heartbeat[Heartbeat<br/>briefings, nudges]
        Agent[Ambient agent]
        Sense[Sense<br/>focus, idle, apps]
        Speak[Speech queue<br/>ducking, barge-in]
    end

    Brain <-->|MCP stdio| MCP[vesper --mcp<br/>tool server]
    Agent <-->|MCP, safe tools only| MCP
    MCP --> Approve{Approval card<br/>or voice yes/no}
    Approve --> Tools[(Vault, Google, finance,<br/>files, windows, memory)]
    Sense --> Agent
    Brain --> Speak
    Heartbeat --> Speak
    Speak --> TTS[Chatterbox clone<br/>→ Kokoro → SAPI]
```

- **One binary, two roles.** `vesper.exe` is the app; `vesper.exe --mcp` is the tool server that
  the `claude` CLI spawns. The tool server asks the app for approval over a loopback port before
  running anything gated.
- **The brain is a long-lived `claude` session** with a persona, a "write for speech" prompt and
  memory context injected. It restarts itself if it dies.
- **The ambient agent runs on a cheaper model** with a restricted tool allowlist: it can read your
  calendar or search notes freely, but anything else still asks.
- **Speech is a pipeline:** streamed text is cut into sentence-sized chunks, cleaned of markdown,
  synthesised by a Chatterbox worker process (falling back to Kokoro ONNX, then Windows SAPI), and
  played while other apps' audio is ducked. Clapping or talking over it stops it.
- **Privacy by default:** window titles are redacted for sensitive apps, the UI server only
  answers `127.0.0.1` with a per-session token (and rejects DNS-rebinding hosts), tool output is
  treated as untrusted data, and a secret denylist keeps credentials out of file reads.

## Tools

| Area | Tools |
| --- | --- |
| Calendar and tasks | `upcoming_events`, `create_calendar_event`, `delete_calendar_event`, `upcoming_reminders`, `create_reminder`, `complete_reminder` |
| Email | `triage_inbox`, `filter_subscriptions` |
| Notes and memory | `search_vault`, `read_note`, `create_note`, `append_note`, `write_draft`, `write_scratch`, `remember_fact`, `forget_fact` |
| Deadlines and money | `complete_deadline`, `log_expense`, `log_income` |
| Files | `find_files`, `search_files` |
| PC control | `launch_app`, `list_windows`, `focus_window`, `window_action`, `close_window`, `minimize_all`, `set_volume`, `media_control`, `set_brightness`, `battery_status`, `lock_pc`, `power_action`, `empty_recycle_bin` |
| Timers | `set_timer`, `list_timers`, `cancel_timer` |
| Screen (see and act) | `front_window`, `read_window`, `screenshot`, `find_on_screen`, `highlight`, `draw`, `click_control`, `fill_control`, `type_text` |
| Routines and tidying | `list_modes`, `run_mode`, `plan_downloads_tidy`, `tidy_downloads` |
| Opt-in memory | `search_screen_memory`, `clear_screen_memory`, `clipboard_history`, `restore_clipboard` |
| Safety | `undo_last_action` |

### What she can see and do on screen

Vesper reads windows through Windows' own accessibility tree and OCR, points with a ring or arrow drawn over the screen, and can click and type, with a safety layer in `safety.rs`. She never looks at password managers, private-browsing windows, the lock screen or her own window. She won't type into terminals or shells, checks the window really is in front before any raw click or keystroke, and asks first for buttons like delete, pay, send or install and for anything that would press Enter. The ambient agent asks before every act tool.

### Opt-in extras (all off until you switch them on in Settings or `config.json`)

| Setting | What it does |
| --- | --- |
| `screen_memory` | OCR of the front window every `screen_memory_minutes` into a local search store, kept `screen_memory_days` |
| `clipboard_history` | the last 25 copies, in memory only; key-like entries are hidden from the model |
| `wake_word` | say "hey Vesper" instead of holding the talk key; the mic stays open, speech is processed on this PC |
| `wakeword_keyword` | the word after "hey" (default `vesper`); near misses in speech-to-text still count |
| `wake_threshold` | mic loudness that counts as speech, 0.005 to 0.1 (default 0.02); anything outside that is ignored |
| `wake_train` / `wake_aliases` | Settings → Wake word → Train on my voice: say "hey Vesper" 8 times and the way speech-to-text writes it in your voice is saved to `wake_aliases`. Only that phrase is kept, nothing is acted on meanwhile |
| `cursor_orb` / `orb_hotkey` | the orb that trails the pointer (on by default) and the key that hides or shows it for the session (default `ctrl+alt+o`). It glows gold for 8 s after you drag, double click or select with shift+arrows / ctrl+A |
| `phone_webhook_url` | a Discord webhook or `https://ntfy.sh/<topic>`; timers and spoken lines are sent there after you've been away `phone_after_minutes` |
| `discord_user_id` (+ `DISCORD_BOT_TOKEN` in `%APPDATA%\Vesper\.env`) | text or voice-message your own Discord bot from your phone; she answers with text and a voice message (`discord_voice_replies`, default on). Only your account is listened to. Set-up below |
| `modes` | named routines, e.g. `{"work": {"open": ["code"], "volume": 30, "minimize_all": true}}` |

### Talking to Vesper from your phone (Discord)

1. [discord.com/developers/applications](https://discord.com/developers/applications) → New Application → **Bot** → Reset Token, copy it. Turn on **Message Content Intent** only if you'll use a server channel instead of a DM.
2. Put `DISCORD_BOT_TOKEN=<token>` in `%APPDATA%\Vesper\.env`.
3. OAuth2 → URL Generator → scope `bot`, permissions View Channels, Send Messages, Attach Files, Read Message History. Open the URL and add the bot to a private server of yours (a DM needs a server you share with it).
4. In Discord, Settings → Advanced → Developer Mode, then right-click yourself → Copy User ID. Put it in `config.json` as `"discord_user_id": "123..."`. Optionally `"discord_channel_id"` to use a server channel instead of a DM.
5. Message or voice-message the bot. Vesper picks it up within a few seconds, answers with text plus a voice message, and doesn't speak aloud on the PC for those turns.

Anything that needs an approval card (sending mail, closing windows…) still waits for you at the PC and times out after 30 s. When the bot is set up, the away-from-PC pushes (timers, nudges) go through it instead of the webhook.

## Tech stack

| Concern | Choice |
| --- | --- |
| Language | Rust 2024 edition |
| Native UI and windowing | `eframe`/`egui`, `wry` (WebView2), `tray-icon`, `windows` crate (Win32) |
| Speech in | `whisper-rs` (whisper.cpp), `cpal` audio capture |
| Speech out | Chatterbox Turbo (Python worker), Kokoro via `ort` (ONNX Runtime) + `misaki-rs`, SAPI |
| Memory and search | `rusqlite` (bundled SQLite, FTS5), `sqlite-vec`, MiniLM embeddings on ONNX Runtime |
| Networking | `ureq` for Google/GitHub APIs, `tungstenite` WebSocket for the UI |
| Brain | `claude` CLI with an MCP stdio server |
| CI | GitHub Actions on Windows: fmt, clippy `-D warnings`, tests, and a prebuilt release per commit |

## Getting started

### Install

1. Install [Claude Code](https://claude.com/claude-code) and sign in, so `claude` is on your
   PATH. It's Vesper's brain for now.
2. Download **[VesperSetup.exe](https://github.com/CrudusLiv/vesper-rust/releases/latest/download/VesperSetup.exe)**
   from the latest release and run it. It installs for your user only (no admin prompt) into
   `%LOCALAPPDATA%\Programs\Vesper`.
3. The installer isn't code-signed, so Windows SmartScreen may warn: choose **More info → Run
   anyway**.

Vesper then keeps itself up to date. Voice and the other optional pieces below need their models
and accounts added once; Vesper tells you at startup which are missing.

### Build from source

Needs Windows 10/11, [Rust](https://rustup.rs) (stable), and
[LLVM](https://github.com/llvm/llvm-project/releases) (for whisper-rs bindgen) plus CMake, as well
as Claude Code as above.

```powershell
git clone https://github.com/CrudusLiv/vesper-rust
cd vesper-rust
cargo build --release
.\target\release\vesper.exe
```

`.cargo/config.toml` points `LIBCLANG_PATH` and `CMAKE` at their default install locations; set
those environment variables to override them.

### Optional pieces

Everything lives in `%APPDATA%\Vesper`, never in the repo. Missing pieces switch themselves off
and Vesper tells you at startup.

| Piece | Where |
| --- | --- |
| Whisper model (voice input) | `models\ggml-base.en.bin` |
| Kokoro voice | `models\kokoro\` |
| Cloned voice | `pip install chatterbox-tts`, plus a short reference clip of the voice |
| Google | OAuth client in `.env` (`GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`), then Settings → Reconnect |
| Notes | `vault_path` in Settings, pointing at a Markdown folder (Obsidian works) |

## Updates and reliability

- **Self-update:** tray → **Update Vesper**, or automatically every 10 minutes (`auto_update`),
  with a toast when an update is found and again when it's ready.
  CI publishes every green `main` build as the `latest` release. Vesper compares that release's
  commit with the one it was built from, downloads the new exe and UI files, swaps them in, and
  restarts once you've been away for five minutes. It needs no git or Rust toolchain, so it works
  the same for installed copies and source builds (a build ahead of GitHub is left alone).
- **Crash recovery:** a tiny supervisor relaunches Vesper if it crashes, and gives up after five
  crashes in ten minutes rather than looping.
- **Logs:** problems, notices and panics go to `%APPDATA%\Vesper\vesper.log` (rolled at 1 MB).

## Google sign-in that doesn't expire

Google expires refresh tokens after **7 days** for OAuth apps whose publishing status is
**Testing**. To keep Vesper signed in:

1. Google Cloud Console → **Google Auth Platform → Audience** → **Publish app**.
2. Reconnect once in Vesper (Settings or the Calendar tab). Google shows an "unverified app"
   warning for personal projects; choose *Advanced → Continue*.

Published apps keep their sign-in until you revoke it, change your password, or leave it unused
for six months. Vesper also re-checks the sign-in hourly and tells you if it ever stops working.

## Development

```powershell
cargo fmt --check
cargo clippy --release --all-targets -- -D warnings
cargo test --release                 # fast unit tests
cargo test --release -- --ignored    # slow ones that load real models
```

## Roadmap

What's done and what's next is tracked in [ROADMAP.md](ROADMAP.md). The longer-term goal is a
brain that runs offline, so Vesper no longer depends on a Claude subscription.

## Privacy

See [PRIVACY.md](PRIVACY.md) for what Vesper does with your Google data.

## License

[MIT](LICENSE)
