# Roadmap: making Vesper feel like part of the OS

Ticked items are done.

## Tier 1: high daily value, low effort

- [x] **Quick bar**: `ctrl+alt+space` by default, rebindable live in Settings → Keybinds, pops a Spotlight-style box; typed requests go to the brain, the reply shows below, Esc or clicking away closes it
- [x] **Selected-text actions**: `ctrl+alt+e` (rebindable) copies the selection into the quick bar; say what to do with it, then **Replace selection** pastes the reply back or **Copy** keeps it
- [x] **Timers and alarms**: `set_timer` (minutes or HH:MM), `list_timers`, `cancel_timer`; spoken when they go off
- [x] **Windows notifications**: while the window is hidden, what Vesper says or posts also lands as a toast (setting `toasts_enabled`)
- [x] **System controls**: `set_brightness` (built-in display), `battery_status`, `lock_pc`, `power_action` (sleep/restart/shutdown/cancel, always asks), `empty_recycle_bin` (always asks). Wi-Fi/Bluetooth toggles skipped: they need admin rights or a heavy WinRT dance
- [x] **More window control**: `window_action` (minimise, maximise, restore, snap left/right, move to the monitor on either side), `close_window` (always asks), `minimize_all`

## Tier 2: proactive and contextual

- [x] **Do Not Disturb awareness**: full-screen apps, games, presentations and Windows quiet time hold proactive speech (setting `dnd_fullscreen`). Windows 11 Focus sessions aren't detectable this way yet
- [ ] **Modes and routines**: "work mode" / "wind down" open apps, set DND, brief
- [ ] **Screen memory**: periodic OCR (Windows.Media.Ocr) into the existing memory search, opt-in
- [ ] **Browser awareness**: current tab URL/title for "summarise this page"
- [ ] **Downloads tidying**: move/rename new downloads after approval

## Tier 3: bigger pieces

- [ ] **Wake word** ("hey Vesper") alongside push-to-talk
- [ ] **Phone bridge** (Discord/WhatsApp) for reminders and replies away from the PC
- [ ] **Clipboard history by voice** (Win+V covers most of this; low priority)

## Distribution and independence

- [x] **Installer**: CI builds `VesperSetup.exe` (Inno Setup, per-user) on every green main build and attaches it to the `latest` release
- [x] **Updater without git/cargo**: downloads `vesper.zip` (exe + ui) from the `latest` release, so installed copies update
- [x] **Licence and README**: MIT, README covers install, updates, quick bar and DND
- [ ] **App icon**: drop `assets/vesper.ico` in; build.rs embeds it in the exe and the installer picks it up (window and tray icons still use the generated orb)
- [ ] **No local server for the UI**: the window already is a native app, but its page and live events still go through a loopback HTTP/WebSocket server (`127.0.0.1:7171`, `server.rs`). Serve `ui/` through wry's custom protocol and replace `/cmd` + `/ws` with wry IPC, then drop `server.rs`. The page's origin changes, so localStorage resets once; the quick bar and capsule webviews use the same endpoints and move with it
- [ ] **Own brain, no Claude subscription**: ideally a local model (offline/private) behind the same tools; needs our own tool-calling loop in place of the `claude` CLI

## Overhaul: conflicts and reliability

- [x] **Ambient agent speaking its "nothing" replies** ("Nothing right now.", "(no output — nothing urgent)"): only an explicit `SAY:` line is spoken now; anything else is silence
- [x] **Combo keybinds silently became one letter** (`ctrl+shift+v` bound plain `C`): all hotkeys except push-to-talk now accept combos, and the most specific binding wins
- [ ] **Agent noise**: it looks on every Discord/Spotify switch (most of its looks) and on battery notices the heartbeat already announced; trim its triggers to things worth a look
- [ ] **One voice**: heartbeat, agent, timers and chat replies all feed speech independently; route proactive speech through one gate (quiet hours, DND, cooldown, no repeats)
- [ ] **Python-era leftovers**: ~90 references; e.g. if the old Python Vesper's port answers, the heartbeat goes completely silent
- [ ] **Live keybinds**: only the quick bar rebinds without a restart; the rest need one
