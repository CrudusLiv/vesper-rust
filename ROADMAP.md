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
- [x] **Modes and routines**: `run_mode` / `list_modes`: "wind down" is built in (volume, brightness); others live under `modes` in config.json (`open` apps from pc_control_apps, `volume`, `brightness`, `minimize_all`). A mode can't set DND yet
- [x] **Screen memory**: opt-in (`screen_memory`), OCR of the front window every few minutes into its own local full-text store (`screen_memory.db`, kept `screen_memory_days`), searched with `search_screen_memory`, erased with `clear_screen_memory`. A separate store, not the vault index, so notes aren't cluttered
- [x] **Browser awareness**: `front_window` returns the app, title and a browser's address (address read untested against a live browser)
- [x] **Downloads tidying**: `plan_downloads_tidy` previews, `tidy_downloads` sorts loose files into Images/Documents/Installers/Archives/Video/Audio after approval; never overwrites, skips fresh and partial files

## Tier 3: bigger pieces

- [x] **Wake word** ("hey Vesper") alongside push-to-talk: opt-in `wake_word`, local Whisper on loudness-cut utterances, silent while she speaks or you hold the talk key, can't approve cards. Untested by ear: tune `wake_threshold` for your room
- [~] **Phone bridge**: one-way push done (`phone_webhook_url`: a Discord webhook or ntfy.sh topic gets timers and spoken lines when you're away). Replies from the phone need a bot account and token, not built
- [x] **Clipboard history by voice**: opt-in `clipboard_history`, last 25 copies in memory only, skips password-manager copies, hides key-like entries from the model; `clipboard_history`, `restore_clipboard`

## Distribution and independence

- [x] **Installer**: CI builds `VesperSetup.exe` (Inno Setup, per-user) on every green main build and attaches it to the `latest` release
- [x] **Updater without git/cargo**: downloads `vesper.zip` (exe + ui) from the `latest` release, so installed copies update
- [x] **Licence and README**: MIT, README covers install, updates, quick bar and DND
- [x] **App icon**: `assets/vesper.ico` is in and build.rs embeds it
- [ ] **No local server for the UI**: the window already is a native app, but its page and live events still go through a loopback HTTP/WebSocket server (`127.0.0.1:7171`, `server.rs`). Serve `ui/` through wry's custom protocol and replace `/cmd` + `/ws` with wry IPC, then drop `server.rs`. The page's origin changes, so localStorage resets once; the quick bar and capsule webviews use the same endpoints and move with it
- [ ] **Own brain, no Claude subscription**: ideally a local model (offline/private) behind the same tools; needs our own tool-calling loop in place of the `claude` CLI

## Overhaul: conflicts and reliability

- [x] **Ambient agent speaking its "nothing" replies** ("Nothing right now.", "(no output — nothing urgent)"): only an explicit `SAY:` line is spoken now; anything else is silence
- [x] **Combo keybinds silently became one letter** (`ctrl+shift+v` bound plain `C`): all hotkeys except push-to-talk now accept combos, and the most specific binding wins
- [x] **Agent noise**: app switches no longer start a look (they only restart the long-focus stretch), and plug/unplug lines are spoken directly instead of going to the agent. Moments left: back from away, long focus, new download, meeting soon, heartbeat facts
- [x] **One voice**: heartbeat and agent speech goes through `gate.rs` (paused, quiet hours, DND, no repeats; held lines stay in the notices feed). Timers bypass it. A minimum gap between lines isn't built; add it to `Gate::admit` if lines still pile up
- [x] **Python-era leftovers (runtime)**: the heartbeat no longer goes silent when Python's port answers, and reflection no longer reads Python's status file. Left: `adopt_python_data` (a one-time copy that does nothing without the folder) and comments that mention Python
- [x] **Live keybinds**: quick bar, selected-text, show/hide and push-to-talk rebind without a restart. The page's own keys (dock, undock, confirm yes/no) are read when it loads

## Hands (Jarvis-style) and the overlay
- [x] **Hands**: `front_window`, `read_window`, `screenshot`, `find_on_screen` (read); `click_control`, `fill_control`, `type_text` (act); `safety.rs` rules; every act path verifies the window is in front and asks for risky buttons and newlines
- [x] **Pointing overlay**: `highlight` and `draw` put a ring, arrow or note on the screen; act tools ring their target first. Labels are capped and say "Vesper:", and nothing is drawn while an approval card is up
- [x] **Ambient agent uses hands**: it can pull `front_window`/`read_window`/`highlight` during a look, and an error or not-responding window is a moment (its title is never put in the prompt)

## Not built
- [ ] **Two-way phone bridge** (replies from the phone): needs a bot account and token
- [ ] **Local-model brain**: a tool-calling loop of our own in place of the `claude` CLI; its own project
- [ ] **No local server for the UI** (see above): needs the GUI running while it is done, since every route changes
