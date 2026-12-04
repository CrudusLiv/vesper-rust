# Vesper

A personal desktop assistant for Windows, written in Rust. Vesper lives in the tray, talks with a
cloned voice, listens on push-to-talk, and uses the `claude` CLI as its brain, with local tools for
notes, calendar, email, files and the PC itself.

## What it does

- **Voice**: push-to-talk with local Whisper; replies spoken with a cloned Chatterbox voice
  (falls back to Kokoro, then the Windows voice), with ducking and clap-to-interrupt.
- **Brain**: the `claude` CLI, given Vesper's own MCP tool server. Anything that changes your data
  asks first on an approval card (or by voice).
- **Tools**: Obsidian-style vault with hybrid search, Google Calendar / Tasks / Gmail, finance,
  deadlines, jobs, file search, app launching and PC control, screen reading with vision.
- **Ambient**: a heartbeat for briefings and nudges, and an agent that notices app switches, long
  focus, meetings and downloads.
- **UI**: an orb window (WebView2) with tabs for notices, calendar, reminders, finance and settings,
  plus a speaking popup while hidden.

## Build

Needs Windows, stable Rust, LLVM (for whisper-rs bindgen) and CMake.

```powershell
cargo build --release
.\target\release\vesper.exe
```

`.cargo/config.toml` points `LIBCLANG_PATH` and `CMAKE` at their default install locations; set
those environment variables to override.

Runtime data (config, models, tokens, memory) lives in `%APPDATA%\Vesper`, never in this repo.
Optional pieces turn themselves off when missing and say so at startup: the Whisper model
(`models/ggml-base.en.bin`), Kokoro, Chatterbox (`pip install chatterbox-tts`), and a Google OAuth
client in `%APPDATA%\Vesper\.env` (`GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`).

## Updates

Vesper updates itself from this repo: tray → **Update Vesper**, or automatically every 6 hours
(`auto_update` in settings). It pulls `main`, downloads the CI-built exe for that commit (or
compiles if there isn't one yet) and restarts once you've been away for a few minutes.

## Tray and recovery

- **Start with Windows** toggles the autostart entry.
- If Vesper crashes it relaunches itself (it gives up after 5 crashes in 10 minutes).
- Problems and notices are logged to `%APPDATA%\Vesper\vesper.log`.
- Numpad `+` shows or hides the window (rebind it under Settings → Keybinds).

## Google sign-in

If Google signs you out every 7 days, your OAuth app is in **Testing** mode. In Google Cloud
Console → Google Auth Platform → Audience, choose **Publish app**, then reconnect once in Vesper.
Published apps keep their sign-in until it's revoked or unused for 6 months.

## License

MIT
