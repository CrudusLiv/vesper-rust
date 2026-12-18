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
- [x] **Wake word training**: Settings → Wake word → Train on my voice. Say "hey Vesper" 8 times (or 2 minutes pass); phrases close to it are saved as `wake_aliases` and wake her from then on. Also fuzzy name matching, `wakeword_keyword`, and `wake_threshold` is ignored outside 0.005 to 0.1. Untested by ear
- [x] **Phone bridge, one way**: `phone_webhook_url` (a Discord webhook or ntfy.sh topic) gets timers and spoken lines when you're away
- [x] **Phone bridge, two way** (`discord.rs`): text or voice-message your own Discord bot; voice messages are decoded (Ogg Opus) and transcribed by the local Whisper, the brain answers, and the reply comes back as text plus a voice message. Only `discord_user_id` is listened to; the token lives in `.env`; those turns aren't spoken on the PC. Set-up is in the README. Untested against real Discord (needs your bot token): the upload and voice-message flag follow Discord's documented format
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

## Understanding spoken requests
- [x] **Open folders and files by voice**: `open_path` takes 'downloads', 'documents', 'desktop', 'pictures', 'recycle bin', 'this pc', 'vault', a full path or part of a name (searched breadth-first under the search roots); never runs programs or scripts, never opens credential files
- [x] **Open any app by name**: `launch_app` tries `pc_control_apps`, then Windows' own apps (notepad, calculator, settings, task manager, paint, snipping tool, file explorer), then the Start Menu. The ambient agent and modes stay on the config list
- [x] **Prompt note for loose phrasing**: the brain is told which tool a phrase means and to expect speech-to-text slips
- [x] **Minimum gap between spoken lines** (20 s) in `Gate::admit`; a mode can hold speech with `quiet_minutes`
- [x] **Dock, undock and confirm keys** rebind live

## Cursor orb
- [x] **Orb that follows the cursor**: opt-in `cursor_orb` (Settings, under Screen memory). A click-through, always-on-top glowing orb eases after the pointer, changes look while Vesper listens, thinks or speaks, hides in full-screen apps and while paused. Own code, written after seeing how EricTechPro/jarvis does it (that repo is AGPL, so nothing was copied)
- [x] **Sees what you highlight**: a drag or double click that starts on the text I-beam (any app, no reading needed), or shift+arrows / ctrl+A (not in Explorer), lights the orb gold for 8 s; `highlighted_text` reads it for "explain this / fix that". Never reads password fields, password managers or private windows
- [x] **Orb hotkey**: `orb_hotkey` (default ctrl+alt+o) hides or shows the orb for the session
- [x] **`highlighted_text` in Electron / WebView2 apps** (VS Code panels, Discord): focus in a helper process counts when it sits inside the front window
- [ ] Browsers often hide selections until accessibility is on; VS Code's editor needs screen reader mode; Discord shares nothing. Then use ctrl+alt+e
- [ ] Skipped on purpose: clicking the orb to ask about the highlight, or a speech bubble. The orb is click-through and eases away from the pointer, and a click would drop the selection; ctrl+alt+e already does it

## Hands (Jarvis-style) and the overlay
- [x] **Hands**: `front_window`, `read_window`, `screenshot`, `find_on_screen` (read); `click_control`, `fill_control`, `type_text` (act); `safety.rs` rules; every act path verifies the window is in front and asks for risky buttons and newlines
- [x] **Pointing overlay**: `highlight` and `draw` put a ring, arrow or note on the screen; act tools ring their target first. Labels are capped and say "Vesper:", and nothing is drawn while an approval card is up
- [x] **Ambient agent uses hands**: it can pull `front_window`/`read_window`/`highlight` during a look, and an error or not-responding window is a moment (its title is never put in the prompt)

## What needs to be done

### Not built
- [ ] **Local-model brain**: a tool-calling loop of our own in place of the `claude` CLI; its own project
- [ ] **No local server for the UI** (see above): needs the GUI running while it is done, since every route changes

### Built but never tried live (try these by hand, fix what breaks)
- [ ] **Cursor orb**: turn it on in Settings, check it trails smoothly, glows gold after highlighting text in a few apps, and says what you highlighted when asked
- [ ] **"Open my downloads" / "open the vesper folder" / "open notepad"** by voice, and a mode with `quiet_minutes`
- [ ] **Wake word**: say "hey Vesper" in your room; raise or lower `wake_threshold` if it fires on noise or never
- [ ] **Phone push**: set `phone_webhook_url` to a Discord webhook or `https://ntfy.sh/<topic>` and leave the PC idle for `phone_after_minutes`
- [ ] **Settings sections**: Screen memory, Wake word and Phone alerts rows save and reload
- [ ] **Modes**: add a `modes` entry in config.json (with the apps in `pc_control_apps`) and run it by voice
- [ ] **`tidy_downloads`**: approve a plan and check the files land in the right folders (only the preview was run)
- [ ] **Live rebind** of push-to-talk and the show/hide key
- [ ] **Browser address** in `front_window` against a real browser
- [ ] **Screen memory and clipboard history** turned on for a few days: check the store doesn't grow oddly and secrets stay out

### Small known gaps
- [x] **Windows 11 Do Not Disturb** is read from the notification setting (`heartbeat::windows_dnd_on`). Unverified against a live toggle, and timed Focus sessions may not write it (a mode can hold speech with `quiet_minutes` instead)
- [x] **Python leftovers**: only comments remain, kept on purpose: they say which Python behaviour or file format each module matches
- [ ] **Phone approvals**: a gated tool asked for during a phone turn still waits at the PC and times out; approving from Discord isn't built (a hijacked Discord account would be able to approve things)
