#![windows_subsystem = "windows"]

use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

use rusqlite::{Connection, params};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
};
use windows::core::{PWSTR, w};

const IDLE_THRESHOLD_MS: u32 = 120_000;
const SKIP_EXES: &[&str] = &[
    "1password.exe",
    "bitwarden.exe",
    "keepass.exe",
    "keepassxc.exe",
];
// Chrome Incognito doesn't mark its title; add chrome.exe to SKIP_EXES if that matters.
const PRIVATE_MARKERS: &[&str] = &["inprivate", "private browsing"];

#[derive(Debug, PartialEq)]
enum Event {
    Focus {
        exe: Option<String>,
        title: Option<String>,
    },
    IdleStart,
    IdleEnd {
        idle_ms: u32,
    },
}

#[derive(Default)]
struct Tracker {
    last: Option<(Option<String>, Option<String>)>,
    idle_since: Option<u32>,
}

impl Tracker {
    // Ticks, not a sampled idle duration: the loop doesn't run while the PC sleeps,
    // but the gap between last-input ticks still measures the whole idle span.
    fn step(
        &mut self,
        fg: Option<(Option<String>, String)>,
        now: u32,
        last_input: u32,
    ) -> Vec<Event> {
        let mut events = Vec::new();

        match self.idle_since {
            Some(since) if last_input != since => {
                self.idle_since = None;
                events.push(Event::IdleEnd {
                    idle_ms: last_input.wrapping_sub(since),
                });
            }
            None if now.wrapping_sub(last_input) >= IDLE_THRESHOLD_MS => {
                self.idle_since = Some(last_input);
                events.push(Event::IdleStart);
            }
            _ => {}
        }

        if let Some((exe, title)) = fg {
            let exe = exe.map(|e| e.to_lowercase());
            // Compare after redaction so tab switches inside a private window don't write rows.
            let title = redact(exe.as_deref(), title);
            let current = (exe, title);
            if self.last.as_ref() != Some(&current) {
                events.push(Event::Focus {
                    exe: current.0.clone(),
                    title: current.1.clone(),
                });
                self.last = Some(current);
            }
        }
        events
    }
}

fn redact(exe: Option<&str>, title: String) -> Option<String> {
    // Unknown exe means we couldn't open the process (often elevated), so the skip list can't apply.
    let skipped = exe.is_none_or(|e| SKIP_EXES.contains(&e));
    let lower = title.to_lowercase();
    if skipped || PRIVATE_MARKERS.iter().any(|m| lower.contains(m)) {
        None
    } else {
        Some(title)
    }
}

fn foreground() -> Option<(Option<String>, String)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut buf) as usize;
        let title = String::from_utf16_lossy(&buf[..len]);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
        Some((exe_name(pid), title))
    }
}

fn exe_name(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let queried = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        queried.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().map(str::to_string)
    }
}

// (now, last_input) in GetTickCount ms; both wrap every ~49.7 days, hence wrapping_sub in Tracker.
fn ticks() -> (u32, u32) {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        let now = GetTickCount();
        if !GetLastInputInfo(&mut info).as_bool() {
            return (now, now);
        }
        (now, info.dwTime)
    }
}

fn open_db() -> Result<Connection, Box<dyn Error>> {
    let dir = PathBuf::from(std::env::var("APPDATA")?).join("Vesper");
    std::fs::create_dir_all(&dir)?;
    let db = Connection::open(dir.join("sense.db"))?;
    // Lets a Python reader hold the file without blocking writes for long.
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS events (
           id      INTEGER PRIMARY KEY,
           ts      TEXT NOT NULL,
           kind    TEXT NOT NULL,
           exe     TEXT,
           title   TEXT,
           idle_ms INTEGER
         );",
    )?;
    Ok(db)
}

fn insert(db: &Connection, e: &Event) -> rusqlite::Result<()> {
    let (kind, exe, title, idle_ms) = match e {
        Event::Focus { exe, title } => ("focus", exe.as_deref(), title.as_deref(), None),
        Event::IdleStart => ("idle_start", None, None, None),
        Event::IdleEnd { idle_ms } => ("idle_end", None, None, Some(*idle_ms)),
    };
    db.execute(
        "INSERT INTO events (ts, kind, exe, title, idle_ms)
         VALUES (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?1, ?2, ?3, ?4)",
        params![kind, exe, title, idle_ms],
    )?;
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    // Held for the life of the process; a second copy would write duplicate rows.
    let _instance = unsafe { CreateMutexW(None, true, w!("Local\\vesper-sense"))? };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Ok(());
    }

    let db = open_db()?;
    let mut tracker = Tracker::default();
    loop {
        let (now, last_input) = ticks();
        for event in tracker.step(foreground(), now, last_input) {
            insert(&db, &event)?;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Event::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    fn fg(exe: &str, title: &str) -> Option<(Option<String>, String)> {
        Some((s(exe), title.to_string()))
    }

    #[test]
    fn tracker_dedupes_focus_brackets_idle_and_redacts() {
        let mut t = Tracker::default();
        assert_eq!(
            t.step(fg("Code.exe", "main.rs"), 1_000, 1_000),
            vec![Focus {
                exe: s("code.exe"),
                title: s("main.rs")
            }]
        );
        assert_eq!(t.step(fg("code.exe", "main.rs"), 2_000, 1_000), vec![]);
        assert_eq!(t.step(None, 3_000, 1_000), vec![]);
        assert_eq!(t.step(fg("code.exe", "main.rs"), 120_999, 1_000), vec![]);
        assert_eq!(
            t.step(fg("code.exe", "main.rs"), 121_000, 1_000),
            vec![IdleStart]
        );
        assert_eq!(t.step(fg("code.exe", "main.rs"), 122_000, 1_000), vec![]);
        // 8 h asleep: the loop didn't run, but the last-input tick still gives the true duration.
        assert_eq!(
            t.step(fg("code.exe", "main.rs"), 28_801_500, 28_801_000),
            vec![IdleEnd {
                idle_ms: 28_800_000
            }]
        );
        let now = 28_802_000;
        assert_eq!(
            t.step(fg("msedge.exe", "Bank - InPrivate"), now, now),
            vec![Focus {
                exe: s("msedge.exe"),
                title: None
            }]
        );
        assert_eq!(
            t.step(fg("msedge.exe", "Mail - InPrivate"), now, now),
            vec![]
        );
        assert_eq!(
            t.step(
                fg("firefox.exe", "x — Mozilla Firefox private browsing"),
                now,
                now
            ),
            vec![Focus {
                exe: s("firefox.exe"),
                title: None
            }]
        );
        assert_eq!(
            t.step(fg("1Password.exe", "Vault"), now, now),
            vec![Focus {
                exe: s("1password.exe"),
                title: None
            }]
        );
        assert_eq!(
            t.step(Some((None, "Passwords.kdbx - KeePassXC".into())), now, now),
            vec![Focus {
                exe: None,
                title: None
            }]
        );
    }
}
