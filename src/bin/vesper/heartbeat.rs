use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::clock::{Local, add_days, days_between, hm, parse_iso};
use crate::{config, google, sense};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const POLL: Duration = Duration::from_secs(60);
const NOTICES_MAX_BYTES: u64 = 256 * 1024;
const NOTICES_KEEP_LINES: usize = 500;
const NUDGE_LATE_MINUTES: f64 = 10.0;

// While a silence_when_running app (a game) is open, proactive speech is held.
pub static BUSY: AtomicBool = AtomicBool::new(false);
// The app holding Vesper quiet, and each scheduled task's last run (UTC epoch), for the UI.
pub static BUSY_PROC: Mutex<Option<String>> = Mutex::new(None);
pub static LAST_RUN: Mutex<std::collections::BTreeMap<&'static str, i64>> =
    Mutex::new(std::collections::BTreeMap::new());

pub enum Out {
    // Unprompted speech: goes through gate::Gate, which may hold it.
    Speak(String),
    // Something the user asked for (a timer): spoken without the gate.
    Alert(String),
    Notice(String),
    // Something worth maybe mentioning; the ambient agent decides whether to say it now.
    Fact(String),
}

// (name, default interval minutes, config key overriding the interval) — Python's _SCHEDULE.
pub const SCHEDULE: &[(&str, u64, Option<&str>)] = &[
    ("job_alerts", 30, None),
    ("morning_briefing", 30, None),
    ("evening_wrap", 30, None),
    ("nudges", 5, Some("nudge_check_interval_minutes")),
    ("gcal_sync", 5, Some("gcal_sync_interval_minutes")),
    ("github_digest", 5, Some("github_digest_interval_minutes")),
    ("urgent_email", 30, None),
    ("deadline_import", 30, None),
    ("deadline_thresholds", 30, None),
    ("git_todo_summary", 30, None),
    ("build_watch", 30, None),
    ("vault_daily_rollup", 30, None),
    ("reminder_nags", 15, None),
    ("google_auth", 30, None),
    ("university_intake", 30, None),
    ("memory_index", 10, None),
    // Before reflection_health, so a fresh start reflects before checking it did.
    ("memory_reflect", 30, None),
    ("reflection_health", 60, None),
];

pub struct Turn {
    pub role: &'static str,
    pub text: String,
    pub day: String,
}

pub fn spawn(out: impl Fn(Out) + Send + 'static, conversation: Arc<Mutex<Vec<Turn>>>) {
    thread::spawn(move || {
        let mut hb = Heartbeat {
            state: load_state(),
            out: Box::new(out),
            conversation,
            last_run: HashMap::new(),
            away_since: None,
            last_poll: None,
            busy_proc: None,
            last_on_ac: None,
        };
        loop {
            // A malformed PDF or similar must not end the heartbeat for the whole session.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hb.poll()));
            thread::sleep(POLL);
        }
    });
}

struct Heartbeat {
    // Same file and keys as Python's heartbeat_state.json, so switching apps never re-fires.
    state: Value,
    out: Box<dyn Fn(Out) + Send>,
    conversation: Arc<Mutex<Vec<Turn>>>,
    last_run: HashMap<&'static str, Instant>,
    away_since: Option<i64>,
    last_poll: Option<i64>,
    busy_proc: Option<String>,
    last_on_ac: Option<bool>,
}

fn data_dir() -> PathBuf {
    crate::data_dir()
}

fn load_state() -> Value {
    std::fs::read_to_string(data_dir().join("heartbeat_state.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}

fn enabled(conf: &Value, key: &str, default: bool) -> bool {
    conf[key].as_bool().unwrap_or(default)
}

fn conf_str<'a>(conf: &'a Value, key: &str, default: &'a str) -> &'a str {
    conf[key].as_str().unwrap_or(default)
}

pub fn is_quiet(conf: &Value, minute: i64) -> bool {
    let start = hm(conf_str(conf, "quiet_hours_start", "22:00"), 22 * 60);
    let end = hm(conf_str(conf, "quiet_hours_end", "09:00"), 9 * 60);
    if start > end {
        minute >= start || minute < end
    } else {
        (start..end).contains(&minute)
    }
}

pub fn format_duration(minutes: i64) -> String {
    let plural = |n: i64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    if minutes < 60 {
        return plural(minutes, "minute");
    }
    let (hours, mins) = (minutes / 60, minutes % 60);
    if mins == 0 {
        plural(hours, "hour")
    } else {
        format!("{} {}", plural(hours, "hour"), plural(mins, "minute"))
    }
}

// ---- notices (shared with Python's voice_notices.jsonl) -------------------

pub fn notices_path() -> PathBuf {
    data_dir().join("voice_notices.jsonl")
}

fn new_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mixed = nanos ^ (u128::from(std::process::id()) << 64);
    format!("{:012x}", (mixed as u64) & 0xffff_ffff_ffff)
}

pub fn post(text: &str, level: &str) {
    let clock = Local::now();
    let entry = json!({
        "id": new_id(),
        "ts": clock.stamp(clock.utc),
        "text": text,
        "level": level,
        "read": false,
    });
    let path = notices_path();
    crate::append_line(&path, &entry);
    // The file is append-only and the UI reads only the tail; cap it for a 24/7 install.
    if path.metadata().is_ok_and(|m| m.len() > NOTICES_MAX_BYTES)
        && let Ok(text) = std::fs::read_to_string(&path)
    {
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() > NOTICES_KEEP_LINES {
            let kept = lines[lines.len() - NOTICES_KEEP_LINES..].join("\n") + "\n";
            let _ = std::fs::write(&path, kept);
        }
    }
}

pub fn count_unread() -> usize {
    std::fs::read_to_string(notices_path())
        .map(|text| {
            text.lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|n| !n["read"].as_bool().unwrap_or(false))
                .count()
        })
        .unwrap_or(0)
}

// ---- Windows signals -------------------------------------------------------

// Why Windows itself would hold notifications right now: a full-screen app or game, a
// presentation, or Windows' own quiet time, or Windows 11's Do Not Disturb toggle.
pub fn do_not_disturb() -> Option<&'static str> {
    use windows::Win32::UI::Shell::{
        QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_QUIET_TIME, QUNS_RUNNING_D3D_FULL_SCREEN,
        SHQueryUserNotificationState,
    };
    match unsafe { SHQueryUserNotificationState() }.ok()? {
        QUNS_BUSY => Some("a full-screen app"),
        QUNS_RUNNING_D3D_FULL_SCREEN => Some("a full-screen game"),
        QUNS_PRESENTATION_MODE => Some("presentation mode"),
        QUNS_QUIET_TIME => Some("Windows quiet time"),
        _ => windows_dnd_on().then_some("Windows Do Not Disturb"),
    }
}

// Windows 11's Do Not Disturb switches all toasts off in this per-user value (absent while it's
// never been used, so absent means off-duty). ponytail: unverified against a live toggle, and a
// timed Focus session may not write it; a mode with `quiet_minutes` covers that.
fn windows_dnd_on() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let (mut data, mut size) = (1u32, 4u32);
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings"),
            w!("NOC_GLOBAL_SETTING_TOASTS_ENABLED"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && data == 0
}

fn running_processes() -> Vec<String> {
    let mut names = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return names;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
        while ok {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            names.push(String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase());
            ok = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    names
}

// (on_ac, battery percent) or None when Windows can't say.
pub fn power_status() -> Option<(bool, Option<u8>)> {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
    let on_ac = match status.ACLineStatus {
        0 => false,
        1 => true,
        _ => return None,
    };
    let percent = (status.BatteryLifePercent != 255).then_some(status.BatteryLifePercent);
    Some((on_ac, percent))
}

const UNPLUG_LINES: &[&str] = &[
    "Unplugged. {pct}% in the tank, boss.",
    "Running on battery now — {pct}% left.",
    "Cord's out. {pct}% to work with.",
    "On your own power, {pct}% remaining.",
    "Battery it is — {pct}%.",
];
const PLUG_LINES: &[&str] = &[
    "Plugged in at {pct}%.",
    "Back on the cord — {pct}% and climbing.",
    "Charging now. You were at {pct}%.",
    "Power's in, {pct}% and rising.",
    "Tethered again, {pct}%.",
];

pub fn power_line(on_ac: bool, percent: Option<u8>, pick: usize) -> String {
    let Some(pct) = percent else {
        return if on_ac {
            "Plugged in. Charging now."
        } else {
            "Unplugged. Running on battery now."
        }
        .into();
    };
    let pool = if on_ac { PLUG_LINES } else { UNPLUG_LINES };
    pool[pick % pool.len()].replace("{pct}", &pct.to_string())
}

// ---- deadlines (DEADLINES.md, same rules as Python's core/imminent.py) -----

pub struct Deadline {
    pub key: String,
    pub course: String,
    pub title: String,
    pub days: i64,
}

fn active_section(md: &str) -> &str {
    let Some(idx) = md.find("## Active") else {
        return "";
    };
    let start = idx + "## Active".len();
    let end = md[start..].find("\n## ").map_or(md.len(), |i| start + i);
    &md[start..end]
}

pub fn scan_deadlines(md: &str, today: &str) -> Vec<Deadline> {
    active_section(md)
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix('-')?.trim_start();
            let rest = rest.strip_prefix("nogcal:").map_or(rest, str::trim_start);
            let due = rest.get(..10).filter(|d| crate::context::is_date(d))?;
            let rest = rest[10..].trim_start().strip_prefix('—')?.trim();
            let rest = rest.find("<!--").map_or(rest, |i| rest[..i].trim_end());
            let (course, title) = match rest.split_once(" — ") {
                Some((c, t)) => (c.trim().to_string(), t.trim().to_string()),
                None => (String::new(), rest.to_string()),
            };
            let key = sha1_hex(format!("{due}|{course}|{title}").as_bytes())[..12].to_string();
            Some(Deadline {
                key,
                course,
                title,
                days: days_between(today, due)?,
            })
        })
        .collect()
}

fn bucket_threshold(days: i64) -> Option<&'static str> {
    match days {
        d if d < 0 => Some("overdue"),
        0 | 1 => Some("24h"),
        2 | 3 => Some("72h"),
        _ => None,
    }
}

// Not-yet-past deadline rows anywhere in the file, for spoken "Upcoming" lines.
pub fn upcoming_deadlines(md: &str, today: &str) -> Vec<String> {
    md.lines()
        .filter_map(|line| {
            let row = line.trim();
            let rest = row
                .strip_prefix('-')
                .or_else(|| row.strip_prefix('*'))?
                .trim_start();
            let rest = rest.strip_prefix("nogcal:").map_or(rest, str::trim_start);
            let date = rest.get(..10).filter(|d| crate::context::is_date(d))?;
            let after = rest[10..].trim_start();
            let after = after.strip_prefix(['—', '–', '-'])?;
            (after.trim_start().chars().next().is_some() && date >= today).then(|| rest.to_string())
        })
        .collect()
}

pub fn word_match(haystack: &str, keyword: &str) -> bool {
    let (hay, key) = (haystack.to_lowercase(), keyword.to_lowercase());
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    hay.match_indices(&key).any(|(i, _)| {
        !is_word(hay[..i].chars().next_back()) && !is_word(hay[i + key.len()..].chars().next())
    })
}

// Two-way calendar import (Python's deadlines.sync_with_calendar): new deadline-looking events
// become nogcal rows; nogcal rows inside the fetch window whose event vanished are pruned.
pub fn sync_deadlines(
    md: &str,
    events: &[(String, String)],
    keywords: &[String],
    window: (&str, &str),
) -> (String, Vec<String>, Vec<String>) {
    let looks_due = |title: &str| keywords.iter().any(|k| word_match(title, k));
    let current: Vec<(String, String)> = events
        .iter()
        .filter(|(date, title)| {
            crate::context::is_date(date) && !title.is_empty() && looks_due(title)
        })
        .map(|(date, title)| (date.clone(), crate::vault::norm(title)))
        .collect();
    let row_key = |line: &str| -> Option<(String, String)> {
        let row = line.trim();
        if !crate::vault::is_deadline_row(row) {
            return None;
        }
        let rest = row[1..].trim_start();
        let rest = rest.strip_prefix("nogcal:").map_or(rest, str::trim_start);
        let title = rest[10..].trim_start().trim_start_matches('—').trim();
        let title = title.split(" ✓ done ").next().unwrap_or(title);
        Some((rest[..10].to_string(), crate::vault::norm(title)))
    };
    let mut existing: Vec<(String, String)> = md.lines().filter_map(row_key).collect();
    let mut added = Vec::new();
    let mut new_rows = Vec::new();
    for (date, title) in events {
        let key = (date.clone(), crate::vault::norm(title));
        if current.contains(&key) && !existing.contains(&key) {
            existing.push(key);
            new_rows.push(format!("- nogcal: {date} — {title}"));
            added.push(format!("{date} — {title}"));
        }
    }
    let mut text = md.to_string();
    for row in &new_rows {
        text = insert_into_active(&text, row);
    }
    let mut removed = Vec::new();
    let section = active_section(&text).to_string();
    let kept: Vec<&str> = section
        .split('\n')
        .filter(|line| {
            let row = line.trim();
            if row.starts_with("- nogcal:")
                && let Some((date, title)) = row_key(row)
                && window.0 <= date.as_str()
                && date.as_str() <= window.1
                && !current.contains(&(date.clone(), title))
            {
                removed.push(row.trim_start_matches("- nogcal:").trim().to_string());
                return false;
            }
            true
        })
        .collect();
    if !removed.is_empty() {
        text = text.replacen(&section, &kept.join("\n"), 1);
    }
    (text, added, removed)
}

pub fn insert_into_active(md: &str, row: &str) -> String {
    let Some(idx) = md.find("## Active") else {
        return format!("{}\n\n## Active\n\n{row}\n", md.trim_end_matches('\n'));
    };
    let after = idx + "## Active".len();
    let next = md[after..].find("\n## ").map(|i| after + i);
    let (head, tail) = next.map_or((md, ""), |n| (&md[..n], &md[n..]));
    format!("{}\n{row}\n{tail}", head.trim_end_matches('\n'))
}

// `gcal: YYYY-MM-DD | title` tags not yet marked [synced:...].
pub fn gcal_tags(text: &str) -> Vec<(String, String, String)> {
    text.lines()
        .filter(|l| !l.contains("[synced:"))
        .filter_map(|line| {
            let rest = &line[line.find("gcal:")? + 5..];
            let rest = rest.trim_start();
            let date = rest.get(..10).filter(|d| crate::context::is_date(d))?;
            let title = rest[10..].trim_start().strip_prefix('|')?.trim();
            (!title.is_empty()).then(|| (line.to_string(), date.to_string(), title.to_string()))
        })
        .collect()
}

// Plain (non-nogcal) "- YYYY-MM-DD — title" rows, which get pushed to Google Calendar.
pub fn calendar_rows(md: &str) -> Vec<(String, String)> {
    md.lines()
        .filter(|l| !l.contains("nogcal:"))
        .filter_map(|line| {
            let rest = line.trim().strip_prefix('-')?.trim_start();
            let date = rest.get(..10).filter(|d| crate::context::is_date(d))?;
            let title = rest[10..]
                .trim_start()
                .trim_start_matches(['—', '-'])
                .trim();
            (!title.is_empty()).then(|| (date.to_string(), title.to_string()))
        })
        .collect()
}

// Minimal SHA-1, only so deadline keys match the ones Python already stored.
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(v);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

// Most recent nag slot on a grid anchored at briefing time, repeating every interval (local epoch).
pub fn nag_slot(local_now: i64, anchor_minute: i64, interval_min: i64) -> i64 {
    let day_start = local_now - local_now.rem_euclid(86_400);
    let anchor = day_start + anchor_minute * 60;
    let interval = interval_min.max(1) * 60;
    anchor + (local_now - anchor).div_euclid(interval) * interval
}

// ---- the heartbeat ---------------------------------------------------------

impl Heartbeat {
    fn save(&self) {
        let path = data_dir().join("heartbeat_state.json");
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, self.state.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    fn speak(&self, text: &str) {
        (self.out)(Out::Speak(text.to_string()));
    }

    fn post(&self, text: &str, level: &str) {
        post(text, level);
        (self.out)(Out::Notice(text.to_string()));
    }

    // A nag: always posted to notices; with the ambient agent on, it decides whether to say it now,
    // otherwise it's spoken if it always was.
    fn hand_over(&self, text: &str, level: &str, speak_without_agent: bool) {
        post(text, level);
        if enabled(&config::load(), "agent_enabled", true) {
            (self.out)(Out::Fact(text.to_string()));
        } else if speak_without_agent {
            self.speak(text);
        } else {
            (self.out)(Out::Notice(text.to_string()));
        }
    }

    fn say_and_post(&self, text: &str, level: &str) {
        self.speak(text);
        post(text, level);
    }

    fn date_state(&self, key: &str) -> String {
        self.state[key].as_str().unwrap_or("").to_string()
    }

    fn poll(&mut self) {
        let clock = Local::now();
        let gap = self.last_poll.map_or(0, |last| clock.utc - last);
        self.last_poll = Some(clock.utc);
        if config::paused() {
            return;
        }
        // Re-read in case the file changed since our last poll; never write back a stale copy.
        self.state = load_state();
        let conf = config::load();
        self.check_activity(&conf);
        if is_quiet(&conf, clock.minutes_of_day()) {
            if clock.minutes_of_day() >= hm(conf_str(&conf, "nudge_quiet_floor", "07:00"), 7 * 60) {
                self.run_scheduled(&conf, Some("nudges"));
            }
            return;
        }
        self.check_idle_return(&conf, &clock, gap);
        self.check_power(&conf, &clock);
        self.run_scheduled(&conf, None);
    }

    fn run_scheduled(&mut self, conf: &Value, only: Option<&str>) {
        for &(name, default_min, key) in SCHEDULE {
            if only.is_some_and(|o| o != name) {
                continue;
            }
            let minutes = key.and_then(|k| conf[k].as_u64()).unwrap_or(default_min);
            if self
                .last_run
                .get(name)
                .is_some_and(|t| t.elapsed() < Duration::from_secs(minutes * 60))
            {
                continue;
            }
            // Recorded before running: a failing check waits out its interval, not every poll.
            self.last_run.insert(name, Instant::now());
            if let Ok(mut runs) = LAST_RUN.lock() {
                runs.insert(name, crate::clock::epoch_now());
            }
            let clock = Local::now();
            match name {
                "job_alerts" => crate::jobs::scan(conf),
                "morning_briefing" => self.morning_briefing(conf, &clock),
                "evening_wrap" => self.evening_wrap(conf, &clock),
                "nudges" => self.nudges(conf, &clock),
                "gcal_sync" => self.gcal_sync(conf, &clock),
                "github_digest" => self.github_digest(conf, &clock),
                "urgent_email" => self.urgent_email(conf),
                "deadline_import" => self.deadline_import(conf, &clock),
                "deadline_thresholds" => self.deadline_thresholds(conf, &clock),
                "git_todo_summary" => self.git_todo_summary(conf, &clock),
                "build_watch" => self.build_watch(conf, &clock),
                "vault_daily_rollup" => self.vault_rollup(conf, &clock),
                "reminder_nags" => self.reminder_nags(conf, &clock),
                "google_auth" => self.google_auth(conf, &clock),
                "university_intake" => self.university_intake(conf),
                "memory_index" => {
                    if let Err(e) = crate::index::run(conf) {
                        eprintln!("memory index: {e}");
                    }
                }
                // A failure lands in reflect_status.json, which reflection_health reports.
                "memory_reflect" => {
                    let _ = crate::reflect::run(conf);
                }
                "reflection_health" => self.reflection_health(conf, &clock),
                _ => {}
            }
        }
    }

    // A silence_when_running app that's open, by name.
    fn silencing_app(conf: &Value) -> Option<String> {
        if !enabled(conf, "activity_awareness_enabled", false) {
            return None;
        }
        let wanted: Vec<String> = conf["silence_when_running"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|n| n.as_str().map(str::to_lowercase))
                    .collect()
            })
            .unwrap_or_default();
        if wanted.is_empty() {
            return None;
        }
        let running = running_processes();
        let mut hits: Vec<&String> = wanted.iter().filter(|w| running.contains(w)).collect();
        hits.sort();
        hits.first().map(|h| (*h).clone())
    }

    fn check_activity(&mut self, conf: &Value) {
        let hit = Self::silencing_app(conf).or_else(|| {
            enabled(conf, "dnd_fullscreen", true)
                .then(do_not_disturb)
                .flatten()
                .map(str::to_string)
        });
        match (hit.as_ref(), &self.busy_proc) {
            (Some(hit), _) => {
                self.busy_proc = Some(hit.clone());
                if let Ok(mut busy) = BUSY_PROC.lock() {
                    *busy = Some(hit.clone());
                }
                BUSY.store(true, Ordering::Relaxed);
            }
            (None, Some(proc)) => {
                let proc = proc.clone();
                self.busy_proc = None;
                if let Ok(mut busy) = BUSY_PROC.lock() {
                    *busy = None;
                }
                BUSY.store(false, Ordering::Relaxed);
                let unread = count_unread();
                if unread > 0 && !is_quiet(conf, Local::now().minutes_of_day()) {
                    let s = if unread == 1 { "" } else { "s" };
                    self.hand_over(
                        &format!("You're back from {proc} — {unread} notice{s} waiting."),
                        "INFO",
                        true,
                    );
                }
            }
            (None, None) => {}
        }
    }

    fn check_idle_return(&mut self, conf: &Value, clock: &Local, gap: i64) {
        let threshold = (conf["idle_return_threshold_minutes"]
            .as_f64()
            .unwrap_or(20.0)
            * 60.0) as i64;
        // Sleep freezes the idle tick counter, so a long poll gap counts as time away on its own.
        if gap >= threshold {
            let gap_start = clock.utc - gap;
            if self.away_since.is_none_or(|a| a > gap_start) {
                self.away_since = Some(gap_start);
            }
        }
        let idle = sense::idle_seconds() as i64;
        if idle >= threshold {
            self.away_since.get_or_insert(clock.utc - idle);
            return;
        }
        let Some(since) = self.away_since.filter(|_| idle < 5) else {
            return;
        };
        self.away_since = None;
        let cooldown = (conf["idle_return_cooldown_minutes"]
            .as_f64()
            .unwrap_or(15.0)
            * 60.0) as i64;
        let fired = self.state["idle_return_fired"]
            .as_str()
            .and_then(|s| parse_iso(s, clock.offset));
        if fired.is_some_and(|f| clock.utc - f < cooldown) {
            return;
        }
        // The ambient agent already takes a look when the user comes back.
        if enabled(conf, "idle_return_enabled", true) && !enabled(conf, "agent_enabled", true) {
            let mut text = format!(
                "Welcome back — you were away for {}.",
                format_duration((clock.utc - since) / 60)
            );
            let unread = count_unread();
            if unread > 0 {
                text.push_str(&format!(
                    " {unread} notice{} waiting.",
                    if unread == 1 { "" } else { "s" }
                ));
            }
            self.say_and_post(&text, "INFO");
        }
        self.state["idle_return_fired"] = clock.stamp(clock.utc).into();
        self.save();
    }

    fn check_power(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "power_trigger_enabled", true) {
            return;
        }
        let Some((on_ac, percent)) = power_status() else {
            return;
        };
        let Some(last) = self.last_on_ac else {
            self.last_on_ac = Some(on_ac);
            return;
        };
        if on_ac == last {
            return;
        }
        let cooldown = conf["power_trigger_cooldown_seconds"]
            .as_f64()
            .unwrap_or(45.0) as i64;
        let fired = self.state["power_fired"]
            .as_str()
            .and_then(|s| parse_iso(s, clock.offset));
        // A flapping plug leaves last_on_ac alone, so it settles on one line for the final state.
        if fired.is_some_and(|f| clock.utc - f < cooldown) {
            return;
        }
        self.last_on_ac = Some(on_ac);
        self.state["power_fired"] = clock.stamp(clock.utc).into();
        // Said directly: the agent has nothing to add to a plug or unplug.
        self.say_and_post(&power_line(on_ac, percent, clock.utc as usize), "INFO");
        self.save();
    }

    fn deadlines_md(&self, conf: &Value) -> Option<(PathBuf, String)> {
        let path = config::vault_dir(conf)?.join("DEADLINES.md");
        let text = std::fs::read_to_string(&path).ok()?;
        Some((path, text))
    }

    fn morning_briefing(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "briefing_enabled", true)
            || self.date_state("briefing_date") == clock.today()
        {
            return;
        }
        let at = hm(conf_str(conf, "briefing_time", "09:00"), 9 * 60);
        let now = clock.minutes_of_day();
        if now < at {
            return;
        }
        let late_hours = (now - at) as f64 / 60.0;
        let catchup = late_hours > 1.0;
        self.state["briefing_date"] = clock.today().into();
        self.save();
        if catchup
            && (!enabled(conf, "catchup_briefing", true)
                || late_hours > conf["catchup_max_age_hours"].as_f64().unwrap_or(12.0))
        {
            return;
        }
        let today = clock.today();
        let tomorrow = add_days(&today, 1).unwrap_or_default();
        let mut parts = Vec::new();
        if catchup {
            parts.push("While you were away —".to_string());
            let unread = count_unread();
            if unread > 0 {
                parts.push(format!(
                    "{unread} notice{} waiting.",
                    if unread == 1 { "" } else { "s" }
                ));
            }
        } else {
            parts.push("Good morning.".to_string());
        }
        let events = google::events(1, 5, 0);
        let (mut today_items, mut tomorrow_items) = (Vec::new(), Vec::new());
        for e in events.as_deref().unwrap_or_default() {
            let label = if e.start.contains('T') {
                format!("{} at {}", e.summary, e.start.get(11..16).unwrap_or(""))
            } else {
                format!("{} (all day)", e.summary)
            };
            if e.start.get(..10) == Some(today.as_str()) {
                today_items.push(label)
            } else {
                tomorrow_items.push(label)
            }
        }
        for r in google::reminders(2).unwrap_or_default() {
            let label = format!("{} (reminder)", r.title);
            if r.due == today {
                today_items.push(label);
            } else if r.due == tomorrow {
                tomorrow_items.push(label);
            }
        }
        if !today_items.is_empty() {
            parts.push(format!(
                "Today: {}.",
                today_items[..today_items.len().min(3)].join(", ")
            ));
        } else if events.is_ok() {
            parts.push("No events today.".into());
        } else {
            parts.push("Couldn't reach your calendar, so I can't say what's on today.".into());
        }
        if !tomorrow_items.is_empty() {
            parts.push(format!(
                "Tomorrow: {}.",
                tomorrow_items[..tomorrow_items.len().min(3)].join(", ")
            ));
        }
        if let Some((_, md)) = self.deadlines_md(conf) {
            let upcoming = upcoming_deadlines(&md, &today);
            if !upcoming.is_empty() {
                parts.push(format!(
                    "Upcoming: {}.",
                    upcoming[..upcoming.len().min(2)].join("; ")
                ));
            }
        }
        self.say_and_post(&parts.join(" "), "INFO");
    }

    fn evening_wrap(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "briefing_enabled", true) || self.date_state("wrap_date") == clock.today()
        {
            return;
        }
        if clock.minutes_of_day() < hm(conf_str(conf, "wrap_time", "21:00"), 21 * 60) {
            return;
        }
        self.state["wrap_date"] = clock.today().into();
        self.save();
        let tomorrow = add_days(&clock.today(), 1).unwrap_or_default();
        let mut parts = vec!["Evening check-in.".to_string()];
        let events = google::events(2, 10, 0);
        let first = events
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|e| e.start.get(..10) == Some(tomorrow.as_str()));
        let reminders: Vec<String> = google::reminders(2)
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.due == tomorrow)
            .map(|r| r.title)
            .collect();
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let titles = reminders[..reminders.len().min(3)].join(", ");
        if let Some(event) = first {
            if event.start.contains('T') {
                parts.push(format!(
                    "Tomorrow starts with {} at {}.",
                    event.summary,
                    event.start.get(11..16).unwrap_or("")
                ));
            } else {
                parts.push(format!("Tomorrow: {}, all day.", event.summary));
            }
            if !reminders.is_empty() {
                parts.push(format!(
                    "Also {} reminder{}: {titles}.",
                    reminders.len(),
                    plural(reminders.len())
                ));
            }
        } else if !reminders.is_empty() {
            parts.push(format!(
                "Nothing on the calendar tomorrow, but {} reminder{}: {titles}.",
                reminders.len(),
                plural(reminders.len())
            ));
        } else if events.is_ok() {
            parts.push("Nothing scheduled for tomorrow.".into());
        } else {
            parts.push("Couldn't reach your calendar, so I can't say what's on tomorrow.".into());
        }
        if let Some((_, md)) = self.deadlines_md(conf)
            && let Some(first) = upcoming_deadlines(&md, &clock.today()).first()
        {
            parts.push(format!("Don't forget: {first}."));
        }
        self.say_and_post(&parts.join(" "), "INFO");
    }

    fn nudges(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "nudge_enabled", true) {
            return;
        }
        let window = conf["nudge_minutes"].as_f64().unwrap_or(15.0);
        if self.date_state("nudged_date") != clock.today() {
            self.state["nudged"] = json!([]);
            self.state["nudged_date"] = clock.today().into();
            self.save();
        }
        for event in google::events(1, 10, 0).unwrap_or_default() {
            let key = format!("{}|{}", event.start, event.summary);
            let seen = self.state["nudged"]
                .as_array()
                .is_some_and(|a| a.iter().any(|k| k == key.as_str()));
            if seen || !event.start.contains('T') {
                continue;
            }
            let Some(start) = parse_iso(&event.start, clock.offset) else {
                continue;
            };
            let delta = (start - clock.utc) as f64 / 60.0;
            let text = if 0.0 < delta && delta <= window {
                format!(
                    "Heads up — {} starts in {}.",
                    event.summary,
                    format_duration(delta as i64)
                )
            } else if -NUDGE_LATE_MINUTES < delta && delta <= 0.0 {
                // The heads-up window passed while asleep; late still beats silence.
                format!(
                    "{} already started {} ago.",
                    event.summary,
                    format_duration(-delta as i64)
                )
            } else {
                continue;
            };
            if let Some(list) = self.state["nudged"].as_array_mut() {
                list.push(key.into());
            } else {
                self.state["nudged"] = json!([key]);
            }
            self.save();
            self.hand_over(&text, "URGENT", true);
        }
    }

    fn reminder_nags(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "reminder_nag_enabled", true) {
            return;
        }
        let Ok(due) = google::due_reminders() else {
            return;
        };
        if due.is_empty() {
            return;
        }
        let anchor = hm(conf_str(conf, "briefing_time", "09:00"), 9 * 60);
        let interval = conf["reminder_nag_interval_minutes"]
            .as_i64()
            .unwrap_or(120);
        let slot = nag_slot(clock.local(), anchor, interval) - clock.offset;
        let last = self.state["reminder_nag_slot"]
            .as_str()
            .and_then(|s| parse_iso(s, clock.offset));
        if last.is_some_and(|l| slot <= l) {
            return;
        }
        for r in due {
            self.hand_over(
                &format!(
                    "Reminder still open: {}. Say \"mark it done\" once it's handled.",
                    r.title
                ),
                "INFO",
                true,
            );
        }
        self.state["reminder_nag_slot"] = clock.stamp(slot).into();
        self.save();
    }

    fn urgent_email(&mut self, conf: &Value) {
        if !enabled(conf, "urgent_email_enabled", true) {
            return;
        }
        let days = conf["urgent_email_lookback_days"].as_i64().unwrap_or(1);
        let Ok(emails) = google::recent_emails(None, days, 20) else {
            return;
        };
        let seen: Vec<String> = string_list(&self.state["seen_urgent_email_ids"]);
        let fresh: Vec<&google::Email> = emails
            .iter()
            .filter(|e| !seen.contains(&e.id) && google::is_urgent(e))
            .collect();
        if fresh.is_empty() {
            return;
        }
        let lines: Vec<String> = fresh
            .iter()
            .take(3)
            .map(|e| format!("{} — {}", e.from, e.subject))
            .collect();
        let text: String = format!("Urgent email: {}", lines.join("; "))
            .chars()
            .take(280)
            .collect();
        self.hand_over(&text, "URGENT", false);
        let mut ids = seen;
        ids.extend(fresh.iter().map(|e| e.id.clone()));
        self.state["seen_urgent_email_ids"] = json!(keep_last(ids, 500));
        self.save();
    }

    fn deadline_thresholds(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "deadline_threshold_enabled", true) {
            return;
        }
        let Some((_, md)) = self.deadlines_md(conf) else {
            return;
        };
        let mut items = scan_deadlines(&md, &clock.today());
        // Most urgent first, like Python's actionable() ordering.
        items.sort_by_key(|d| match d.days {
            d if d < 0 => 0,
            0 | 1 => 1,
            2 => 2,
            _ => 3,
        });
        let mut changed = false;
        for item in items {
            let Some(threshold) = bucket_threshold(item.days) else {
                continue;
            };
            let fired = &mut self.state["deadline_fired"][&item.key];
            if fired
                .as_array()
                .is_some_and(|a| a.iter().any(|t| t == threshold))
            {
                continue;
            }
            match fired.as_array_mut() {
                Some(list) => list.push(threshold.into()),
                None => *fired = json!([threshold]),
            }
            let label = if item.course.is_empty() {
                item.title.clone()
            } else {
                format!("{} — {}", item.course, item.title)
            };
            let text = format!("Deadline ({threshold}): {label}");
            self.hand_over(
                &text,
                if threshold == "72h" { "INFO" } else { "URGENT" },
                false,
            );
            changed = true;
        }
        if changed {
            self.save();
        }
    }

    fn deadline_import(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "deadline_import_enabled", true) {
            return;
        }
        if self.deadlines_md(conf).is_none() {
            return;
        }
        let days = conf["deadline_import_lookahead_days"]
            .as_i64()
            .unwrap_or(30);
        let back = conf["deadline_import_lookback_days"].as_i64().unwrap_or(3);
        let Ok(events) = google::events(days, 100, back) else {
            return;
        };
        let pairs: Vec<(String, String)> = events
            .iter()
            .map(|e| {
                (
                    e.start.get(..10).unwrap_or("").to_string(),
                    e.summary.trim().to_string(),
                )
            })
            .collect();
        let keywords: Vec<String> = conf["deadline_import_keywords"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| {
                [
                    "due",
                    "deadline",
                    "submission",
                    "submit",
                    "payment",
                    "bill",
                    "renewal",
                    "expires",
                    "application",
                    "interview",
                    "appointment",
                ]
                .map(String::from)
                .to_vec()
            });
        let today = clock.today();
        let window = (
            add_days(&today, -back).unwrap_or_default(),
            add_days(&today, days).unwrap_or_default(),
        );
        // Read after the calendar fetch, so an edit made meanwhile isn't overwritten.
        let Some((path, md)) = self.deadlines_md(conf) else {
            return;
        };
        let (text, added, removed) = sync_deadlines(&md, &pairs, &keywords, (&window.0, &window.1));
        if added.is_empty() && removed.is_empty() {
            return;
        }
        let _ = std::fs::write(&path, text);
        let clip = |s: String| s.chars().take(160).collect::<String>();
        if !added.is_empty() {
            self.post(
                &clip(format!("Deadlines from calendar: {}", added.join("; "))),
                "INFO",
            );
        }
        if !removed.is_empty() {
            self.post(
                &clip(format!(
                    "Deadlines cleared (removed from calendar): {}",
                    removed.join("; ")
                )),
                "INFO",
            );
        }
    }

    fn gcal_sync(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "gcal_sync_enabled", true) {
            return;
        }
        let Some(vault) = config::vault_dir(conf) else {
            return;
        };
        let state_path = data_dir().join("gcal_synced.json");
        let mut synced: Value = std::fs::read_to_string(&state_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        let mut created = 0;
        if let Some((_, md)) = self.deadlines_md(conf) {
            for (date, title) in calendar_rows(&md) {
                let key = format!("{}::{date}", title.trim().to_lowercase());
                if synced.get(&key).is_some() {
                    continue;
                }
                match google::create_event_id(&title, &date, "from DEADLINES.md") {
                    Ok(Some(id)) => {
                        synced[key] = id.into();
                        created += 1;
                    }
                    Ok(None) => synced[key] = "duplicate".into(),
                    Err(_) => {}
                }
            }
            let _ = std::fs::write(
                &state_path,
                serde_json::to_string_pretty(&synced).unwrap_or_default(),
            );
        }
        let today = clock.today();
        let yesterday = add_days(&today, -1).unwrap_or_default();
        for file in [
            vault.join("MEMORY.md"),
            vault.join(format!("daily/{today}.md")),
            vault.join(format!("daily/{yesterday}.md")),
        ] {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let tags = gcal_tags(&text);
            let mut synced_lines = Vec::new();
            if tags.is_empty() {
                continue;
            }
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            for (line, date, title) in tags {
                let id = match google::create_event_id(&title, &date, &format!("from {name}")) {
                    Ok(Some(id)) => {
                        created += 1;
                        id
                    }
                    Ok(None) => "duplicate".into(),
                    Err(_) => continue,
                };
                synced_lines.push((line.clone(), format!("{} [synced:{id}]", line.trim_end())));
            }
            // Re-read after the network calls so edits made meanwhile survive.
            let Ok(mut fresh) = std::fs::read_to_string(&file) else {
                continue;
            };
            for (line, marked) in synced_lines {
                fresh = fresh.replacen(&line, &marked, 1);
            }
            let _ = std::fs::write(&file, fresh);
        }
        if created > 0 {
            self.post(
                &format!(
                    "Calendar sync: created {created} new event{}.",
                    if created == 1 { "" } else { "s" }
                ),
                "INFO",
            );
        }
    }

    fn github_digest(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "github_digest_enabled", true) {
            return;
        }
        let Some(token) = github_token() else { return };
        let events = crate::github::recent_pr_events(&token, clock.utc - 24 * 3600);
        let seen = string_list(&self.state["seen_pr_event_ids"]);
        let fresh: Vec<&crate::github::PrEvent> =
            events.iter().filter(|e| !seen.contains(&e.id)).collect();
        if fresh.is_empty() {
            return;
        }
        let lines: Vec<String> = fresh
            .iter()
            .take(5)
            .map(|e| {
                format!("{}: {}#{} {}", e.kind, e.repo, e.number, e.title)
                    .trim()
                    .to_string()
            })
            .collect();
        self.hand_over(
            &format!("GitHub: {}", lines.join("; "))
                .chars()
                .take(280)
                .collect::<String>(),
            "INFO",
            false,
        );
        let mut ids = seen;
        ids.extend(fresh.iter().map(|e| e.id.clone()));
        self.state["seen_pr_event_ids"] = json!(keep_last(ids, 500));
        self.save();
    }

    fn google_auth(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "google_auth_check_enabled", true) {
            return;
        }
        let mut changed = false;
        for account in google::accounts() {
            let label = account.clone().unwrap_or_else(|| "primary".into());
            match google::auth(account.as_deref()) {
                google::Auth::Dead => {
                    let last = self.state["google_auth_notified"][&label]
                        .as_str()
                        .and_then(|s| parse_iso(s, clock.offset));
                    if last.is_none_or(|l| clock.utc - l >= 24 * 3600) {
                        self.post(&format!("Google sign-in for {label} expired -- reconnect in the Calendar tab."), "URGENT");
                        self.state["google_auth_notified"][&label] = clock.stamp(clock.utc).into();
                        changed = true;
                    }
                }
                google::Auth::Token(_) => {
                    if let Some(map) = self.state["google_auth_notified"].as_object_mut() {
                        changed |= map.remove(&label).is_some();
                    }
                }
                google::Auth::Unavailable(_) => {}
            }
        }
        if changed {
            self.save();
        }
    }

    // Watches reflect.rs's status file, so a reflection that keeps failing gets noticed.
    fn reflection_health(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "reflection_health_enabled", true) {
            return;
        }
        let path = crate::reflect::status_path();
        let Some(status) = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        else {
            return;
        };
        let today = clock.today();
        let last = status["last_reflected_date"].as_str().unwrap_or("");
        let stale = days_between(last, &today).is_none_or(|d| d > 2);
        let failed = status["ok"] == false;
        if (!failed && !stale) || self.date_state("reflect_health_notified") == today {
            return;
        }
        let reason = if failed {
            status["error"].as_str().unwrap_or("it failed").to_string()
        } else {
            format!(
                "last success was {}",
                if last.is_empty() { "None" } else { last }
            )
        };
        self.post(
            &format!(
                "Daily memory reflection isn't working ({reason}). Vesper retries every 30 minutes."
            ),
            "URGENT",
        );
        self.state["reflect_health_notified"] = today.into();
        self.save();
    }

    fn daily_due(
        &mut self,
        conf: &Value,
        clock: &Local,
        key: &str,
        time_key: &str,
        default: &str,
    ) -> bool {
        if self.date_state(key) == clock.today() {
            return false;
        }
        if clock.minutes_of_day() < hm(conf_str(conf, time_key, default), hm(default, 0)) {
            return false;
        }
        self.state[key] = clock.today().into();
        self.save();
        true
    }

    fn git_todo_summary(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "git_todo_summary_enabled", true)
            || !self.daily_due(
                conf,
                clock,
                "git_todo_date",
                "git_todo_summary_time",
                "20:00",
            )
        {
            return;
        }
        let since = crate::clock::iso(clock.utc - 24 * 3600);
        let repos: Vec<PathBuf> = conf["git_todo_repos"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|r| r.as_str().map(PathBuf::from))
                    .collect()
            })
            .unwrap_or_else(|| vec![PathBuf::from("D:/GitHub/vesper-rust")]);
        let commits: usize = repos.iter().map(|repo| commits_since(repo, &since)).sum();
        let todos = config::vault_dir(conf)
            .map(|v| open_todos(&v))
            .unwrap_or_default();
        if commits == 0 && todos.is_empty() {
            return;
        }
        let mut parts = Vec::new();
        if commits > 0 {
            parts.push(format!(
                "{commits} commit{} today",
                if commits == 1 { "" } else { "s" }
            ));
        }
        if !todos.is_empty() {
            let s = if todos.len() == 1 { "" } else { "s" };
            parts.push(format!(
                "{} todo{s} still open: {}",
                todos.len(),
                todos[..todos.len().min(3)].join("; ")
            ));
        }
        self.post(&format!("Daily summary: {}", parts.join("; ")), "INFO");
    }

    // Python ran its own pytest suite; Rust Vesper checks its own build: `cargo test` on this repo.
    fn build_watch(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "build_watch_enabled", true)
            || !self.daily_due(conf, clock, "build_watch_date", "build_watch_time", "07:30")
        {
            return;
        }
        let repo = conf_str(conf, "build_watch_dir", "D:/GitHub/vesper-rust").to_string();
        let cargo = PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default())
            .join(".cargo/bin/cargo.exe");
        if let Ok(output) = Command::new(cargo)
            .args(["test", "-q"])
            .current_dir(&repo)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            let ok = output.status.success();
            self.state["last_test_ok"] = ok.into();
            if !ok {
                let log = String::from_utf8_lossy(&output.stdout);
                let failing = log
                    .lines()
                    .filter(|l| l.contains("FAILED") || l.contains("panicked"))
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("; ");
                self.hand_over(
                    &format!("Build watch: tests failing in {repo} — {failing}")
                        .chars()
                        .take(280)
                        .collect::<String>(),
                    "URGENT",
                    false,
                );
            }
        }
        let release_repo = conf_str(conf, "build_watch_repo", "").to_string();
        if !release_repo.is_empty()
            && let Some(token) = github_token()
            && let Some((conclusion, url)) =
                crate::github::latest_workflow_run(&token, &release_repo)
        {
            if conclusion == "failure" {
                self.hand_over(
                    &format!("Build watch: last release build failed — {url}"),
                    "URGENT",
                    false,
                );
            }
            self.state["last_workflow_conclusion"] = conclusion.into();
        }
        self.save();
    }

    fn vault_rollup(&mut self, conf: &Value, clock: &Local) {
        if !enabled(conf, "vault_rollup_enabled", true) {
            return;
        }
        let today = clock.today();
        let done = self.date_state("vault_rollup_date");
        if done == today {
            return;
        }
        let yesterday = add_days(&today, -1).unwrap_or_default();
        // The app was off at last night's rollup time: roll yesterday up now, into yesterday's note.
        if !done.is_empty() && done < yesterday {
            self.state["vault_rollup_date"] = yesterday.clone().into();
            self.save();
            self.write_rollup(conf, &yesterday, clock);
            return;
        }
        if clock.minutes_of_day() < hm(conf_str(conf, "vault_rollup_time", "23:30"), 23 * 60 + 30) {
            return;
        }
        self.state["vault_rollup_date"] = today.clone().into();
        self.save();
        self.write_rollup(conf, &today, clock);
    }

    fn write_rollup(&self, conf: &Value, day: &str, clock: &Local) {
        let Some(vault) = config::vault_dir(conf) else {
            return;
        };
        let mut sections = Vec::new();
        let transcript: String = self
            .conversation
            .lock()
            .map(|turns| {
                turns
                    .iter()
                    .filter(|t| t.day == day)
                    .map(|t| format!("{}: {}", t.role.to_uppercase(), t.text))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if !transcript.trim().is_empty()
            && let Ok(text) = crate::brain::one_shot(DISTILL_PROMPT, &transcript, "haiku")
            && !text.trim().is_empty()
            && !text.trim().starts_with("_(no durable items)_")
        {
            sections.push(("Voice conversation", text.trim().to_string()));
        }
        let digest: Vec<String> = std::fs::read_to_string(notices_path())
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|n| n["ts"].as_str().is_some_and(|ts| ts.starts_with(day)))
            .map(|n| {
                let ts = n["ts"].as_str().unwrap_or("");
                format!(
                    "- [{}] {}",
                    ts.get(11..16).unwrap_or(""),
                    n["text"].as_str().unwrap_or("")
                )
            })
            .collect();
        if !digest.is_empty() {
            sections.push(("Heartbeat digest", digest.join("\n")));
        }
        let finance = crate::finance::day_summary(&vault, day);
        if !finance.is_empty() {
            sections.push(("Finance", finance));
        }
        let hhmm = crate::clock::iso(clock.local())
            .get(11..16)
            .unwrap_or("")
            .to_string();
        for (label, content) in sections {
            append_daily_block(&vault, day, &hhmm, label, &content);
        }
    }

    fn university_intake(&mut self, conf: &Value) {
        if !enabled(conf, "university_intake_enabled", false) {
            return;
        }
        if let Some(text) = crate::intake::run(conf) {
            self.post(&text, "INFO");
        }
    }
}

// Mirrors the coding-session hooks' distill prompt so the vault daily log reads the same.
const DISTILL_PROMPT: &str = "You are reviewing a day's voice conversation between the user and their \
assistant Vesper before it's dropped from memory. Extract only durable items worth remembering \
tomorrow. Be ruthless — most chatter is not durable.\n\nUse these exact headers, omit any header with \
no items:\n\n### Decisions\n- one line each, with rationale if given\n\n### Lessons\n- what worked, what \
failed, what to do differently next time\n\n### Facts\n- non-obvious things discovered about the user's \
life, work, or projects\n\n### Open todos\n- things the user asked for or implied but that were not \
finished\n\nIf nothing durable happened in this conversation, output exactly: `_(no durable items)_`\n\
No preamble, no commentary, no closing remarks.";

// ponytail: a new daily note gets only its "# day" header; Python's daily.py also adds the
// prev/next timeline links. Port _timeline_block if Rust ever creates most daily notes.
pub fn append_daily_block(vault: &Path, day: &str, hhmm: &str, label: &str, content: &str) {
    let dir = vault.join("daily");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{day}.md"));
    let created = !path.exists();
    if created {
        let _ = std::fs::write(&path, format!("# {day}\n"));
    }
    let sep = if created { "\n" } else { "\n\n" };
    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&path) {
        use std::io::Write;
        let _ = file.write_all(format!("{sep}## [{hhmm}] {label}\n\n{content}\n").as_bytes());
    }
}

fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn keep_last(mut list: Vec<String>, n: usize) -> Vec<String> {
    if list.len() > n {
        list.drain(..list.len() - n);
    }
    list
}

fn commits_since(repo: &Path, since_utc: &str) -> usize {
    Command::new("git")
        .args([
            "log",
            &format!("--since={since_utc}Z"),
            "--pretty=format:%h",
        ])
        .current_dir(repo)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or(0, |o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count()
        })
}

// `- [ ] task` lines in the vault's TODO.md.
pub fn open_todos(vault: &Path) -> Vec<String> {
    std::fs::read_to_string(vault.join("TODO.md"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("- [ ]").map(|t| t.trim().to_string()))
        .filter(|t| !t.is_empty())
        .collect()
}

fn github_token() -> Option<String> {
    google::env_value("GITHUB_TOKEN")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Read-only probes of the real machine and Google account: cargo test -- --ignored
    #[test]
    #[ignore]
    fn live_signals_are_readable() {
        assert!(power_status().is_some(), "power status");
        assert!(
            running_processes().iter().any(|p| p == "explorer.exe"),
            "process list"
        );
        assert!(google::events(1, 5, 0).is_ok(), "calendar");
        assert!(google::due_reminders().is_ok(), "reminders");
        println!("unread notices: {}", count_unread());
    }

    #[test]
    fn sha1_matches_known_vectors() {
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    }

    #[test]
    fn quiet_hours_and_durations() {
        let conf = json!({});
        assert!(is_quiet(&conf, 23 * 60));
        assert!(is_quiet(&conf, 8 * 60 + 59));
        assert!(!is_quiet(&conf, 9 * 60));
        assert!(!is_quiet(
            &json!({"quiet_hours_start": "01:00", "quiet_hours_end": "05:00"}),
            6 * 60
        ));
        assert_eq!(format_duration(1), "1 minute");
        assert_eq!(format_duration(65), "1 hour 5 minutes");
        assert_eq!(format_duration(120), "2 hours");
    }

    #[test]
    fn scan_buckets_and_keys_match_python() {
        let md = "# D\n## Active\n- 2026-11-29 — MPU — Essay\n- nogcal: 2026-12-01 — Lab 3 <!-- note -->\n- 2026-12-02 — Quiz\n- 2026-12-10 — Later thing\n## Done\n- 2026-11-01 — Old\n";
        let items = scan_deadlines(md, "2026-11-30");
        let summary: Vec<(i64, &str, &str)> = items
            .iter()
            .map(|d| (d.days, d.course.as_str(), d.title.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (-1, "MPU", "Essay"),
                (1, "", "Lab 3"),
                (2, "", "Quiz"),
                (10, "", "Later thing")
            ]
        );
        assert_eq!(
            items[0].key,
            sha1_hex("2026-11-29|MPU|Essay".as_bytes())[..12]
        );
        assert_eq!(bucket_threshold(-1), Some("overdue"));
        assert_eq!(bucket_threshold(1), Some("24h"));
        assert_eq!(bucket_threshold(3), Some("72h"));
        assert_eq!(bucket_threshold(4), None);
        assert_eq!(
            upcoming_deadlines(md, "2026-11-30"),
            vec![
                "2026-12-01 — Lab 3 <!-- note -->",
                "2026-12-02 — Quiz",
                "2026-12-10 — Later thing"
            ]
        );
    }

    #[test]
    fn sync_deadlines_adds_and_prunes_like_python() {
        let md = "## Active\n- nogcal: 2026-12-03 — Old assignment due\n- 2026-12-04 — Manual row\n\n## Done\n";
        let events = vec![
            ("2026-12-05".to_string(), "Essay submission".to_string()),
            ("2026-12-06".to_string(), "Lunch with Sam".to_string()),
        ];
        let keywords = vec!["submission".to_string(), "due".to_string()];
        let (text, added, removed) =
            sync_deadlines(md, &events, &keywords, ("2026-11-27", "2026-12-30"));
        assert_eq!(added, vec!["2026-12-05 — Essay submission"]);
        assert_eq!(removed, vec!["2026-12-03 — Old assignment due"]);
        assert!(text.contains("- nogcal: 2026-12-05 — Essay submission"));
        assert!(text.contains("- 2026-12-04 — Manual row"));
        assert!(!text.contains("Lunch"));
        assert!(word_match("Bill payment", "bill") && !word_match("Billy's party", "bill"));
    }

    #[test]
    fn gcal_tags_and_calendar_rows() {
        let text = "x\n- gcal: 2026-12-01 | Dentist\n- gcal: 2026-12-02 | Done [synced:abc]\n";
        assert_eq!(
            gcal_tags(text),
            vec![(
                "- gcal: 2026-12-01 | Dentist".into(),
                "2026-12-01".into(),
                "Dentist".into()
            )]
        );
        let md =
            "- 2026-12-01 — Pay rent\n- nogcal: 2026-12-02 — Imported\n- 2026-12-03 -- Old style\n";
        assert_eq!(
            calendar_rows(md),
            vec![
                ("2026-12-01".into(), "Pay rent".into()),
                ("2026-12-03".into(), "Old style".into())
            ]
        );
    }

    #[test]
    fn nag_slots_follow_the_briefing_grid() {
        let day = 100 * 86_400;
        // 09:00 anchor, every 2 h: 12:30 -> the 11:00 slot; 08:00 -> the 07:00 slot.
        assert_eq!(
            nag_slot(day + 12 * 3600 + 1800, 9 * 60, 120),
            day + 11 * 3600
        );
        assert_eq!(nag_slot(day + 8 * 3600, 9 * 60, 120), day + 7 * 3600);
        assert_eq!(power_line(true, None, 0), "Plugged in. Charging now.");
        assert_eq!(
            power_line(false, Some(40), 1),
            "Running on battery now — 40% left."
        );
    }
}
