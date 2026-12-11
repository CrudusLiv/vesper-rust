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
- [ ] **Screen memory**: periodic OCR into the existing memory search, opt-in (`hands::find_text`/OCR now exists; needs the indexing job and the opt-in setting)
- [x] **Browser awareness**: `front_window` returns the app, title and a browser's address (address read untested against a live browser)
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
- [x] **Agent noise**: app switches no longer start a look (they only restart the long-focus stretch), and plug/unplug lines are spoken directly instead of going to the agent. Moments left: back from away, long focus, new download, meeting soon, heartbeat facts
- [x] **One voice**: heartbeat and agent speech goes through `gate.rs` (paused, quiet hours, DND, no repeats; held lines stay in the notices feed). Timers bypass it. A minimum gap between lines isn't built; add it to `Gate::admit` if lines still pile up
- [x] **Python-era leftovers (runtime)**: the heartbeat no longer goes silent when Python's port answers, and reflection no longer reads Python's status file. Left: `adopt_python_data` (a one-time copy that does nothing without the folder) and comments that mention Python
- [ ] **Live keybinds**: only the quick bar rebinds without a restart; the rest need one
