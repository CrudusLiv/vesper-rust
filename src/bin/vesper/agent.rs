// The ambient agent: cheap checks pick the moments worth a look, then a fresh brain with tools
// decides whether to do anything. Safe tools run on their own; the rest ask through the card.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::brain::{Brain, BrainEvent};
use crate::clock::{self, Local};
use crate::sense::Event;
use crate::{config, google, heartbeat, vault};

const NOTE: &str = "You are running in the background, not in a conversation: the user didn't ask \
you anything. You get a snapshot of what they're doing on their PC. Decide whether there is something \
genuinely useful to do or say right now. Most of the time there isn't, and then reply with exactly \
SKIP and nothing else. If there is, act with your tools when it clearly helps (opening or focusing \
apps, drafts, scratch notes, reminders, reading their notes, calendar or email to prepare something); \
tools that change their records will ask them first. Then reply with SAY: followed by one short \
spoken sentence saying what you did or offering it, e.g. \"SAY: Your essay's due at midnight, want \
me to open it?\". Only text after SAY: is spoken; anything else is thrown away, so never use SAY: to \
explain why you're staying quiet. Never repeat anything under 'Already said today', and don't \
comment on what they're doing just to comment. You can see their screen on demand: front_window and \
read_window say what they're looking at, find_on_screen locates text, and highlight points at it on \
their screen. Only look when it helps with the reason you were woken; never to browse.";
// Only a final message starting with this is spoken; everything else is silence.
const SAY: &str = "SAY:";
// Windows that say nothing about what the user is doing.
const IGNORED: &[&str] = &[
    "vesper.exe",
    "lockapp.exe",
    "searchhost.exe",
    "openwith.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "raycast.exe",
];
// Windows' own shell surfaces (Alt-Tab, tray overflow, taskbar) also report as explorer.exe.
const SHELL_TITLES: &[&str] = &[
    "",
    "Task Switching",
    "System tray overflow window.",
    "Start",
    "Search",
];

// A window title that says something broke: a crash or hang dialog, or one that is just "Error".
fn error_title(title: &str) -> bool {
    const PHRASES: &[&str] = &[
        "not responding",
        "stopped working",
        "has crashed",
        "unhandled exception",
        "fatal error",
    ];
    let t = title.trim().to_lowercase();
    PHRASES.iter().any(|p| t.contains(p)) || t == "error" || t.starts_with("error:")
}

fn ignored(exe: &str, title: Option<&str>) -> bool {
    IGNORED.contains(&exe) || (exe == "explorer.exe" && SHELL_TITLES.contains(&title.unwrap_or("")))
}
const LOOK_TIMEOUT: Duration = Duration::from_secs(180);
const TICK: Duration = Duration::from_secs(60);
const CALENDAR_EVERY: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Moments {
    app: Option<String>,
    // When the current unbroken stretch in `app` began, and whether it was already flagged.
    app_since: Option<Instant>,
    long_told: bool,
    last_look: Option<Instant>,
}

impl Moments {
    // Why this event is worth a look, if it is and the cooldown has passed.
    fn moment(
        &mut self,
        event: &Event,
        now: Instant,
        cooldown: Duration,
        min_away: Duration,
    ) -> Option<String> {
        let reason = match event {
            // A switch only restarts the stretch: most are Discord or Spotify, not worth a look.
            Event::Focus {
                exe: Some(exe),
                title,
            } if !ignored(exe, title.as_deref()) => {
                if self.app.as_deref() != Some(exe) {
                    self.app = Some(exe.clone());
                    self.app_since = Some(now);
                    self.long_told = false;
                }
                // Titles can be set by any web page, so the title never goes into the prompt;
                // the look can read the window itself if it needs the details.
                title.as_deref().filter(|t| error_title(t))?;
                format!("an error or not-responding window came up in {exe}")
            }
            Event::IdleStart => {
                self.app_since = None;
                return None;
            }
            Event::IdleEnd { idle_ms } => {
                self.app_since = Some(now);
                self.long_told = false;
                if Duration::from_millis(*idle_ms as u64) < min_away {
                    return None;
                }
                format!("they're back after {} minutes away", idle_ms / 60_000)
            }
            _ => return None,
        };
        self.cooled(now, cooldown).then_some(reason)
    }

    // A long unbroken stretch in one app, flagged once per stretch.
    fn long_focus(&mut self, now: Instant, after: Duration, cooldown: Duration) -> Option<String> {
        let since = self.app_since?;
        let app = self.app.clone()?;
        if self.long_told || now.duration_since(since) < after || !self.cooled(now, cooldown) {
            return None;
        }
        self.long_told = true;
        Some(format!(
            "they've been in {app} for {} minutes without a break",
            now.duration_since(since).as_secs() / 60
        ))
    }

    fn cooled(&mut self, now: Instant, cooldown: Duration) -> bool {
        if self
            .last_look
            .is_some_and(|t| now.duration_since(t) < cooldown)
        {
            return false;
        }
        self.last_look = Some(now);
        true
    }
}

// Timed events starting 5–15 minutes from now that weren't announced yet; all-day ones never count.
fn meetings_soon(
    events: &[google::Event],
    now: i64,
    announced: &mut HashSet<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for e in events.iter().filter(|e| e.start.contains('T')) {
        let Some(start) = clock::parse_iso(&e.start, 0) else {
            continue;
        };
        let minutes = (start - now) / 60;
        let key = format!("{}|{}", e.start, e.summary);
        if (5..=15).contains(&minutes) && announced.insert(key) {
            out.push(format!("\"{}\" starts in {minutes} minutes", e.summary));
        }
    }
    out
}

// Files that appeared since the last scan, ignoring browsers' in-progress downloads.
fn new_downloads(seen: &mut HashSet<String>, names: Vec<String>) -> Vec<String> {
    const PARTIAL: &[&str] = &[".crdownload", ".part", ".partial", ".tmp", ".download"];
    let fresh: Vec<String> = names
        .iter()
        .filter(|n| !seen.contains(*n))
        .filter(|n| !n.starts_with('~') && !PARTIAL.iter().any(|p| n.to_lowercase().ends_with(p)))
        .cloned()
        .collect();
    seen.extend(names);
    fresh
}

fn downloads() -> Vec<String> {
    let dir = PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Downloads");
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

pub fn spawn(
    events: Receiver<Event>,
    facts: Receiver<String>,
    mcp_config: String,
    out: impl Fn(heartbeat::Out) + Send + 'static,
) {
    thread::spawn(move || {
        let mut moments = Moments::default();
        let mut said: Vec<(String, String)> = Vec::new();
        let mut announced = HashSet::new();
        let mut seen_downloads: HashSet<String> = downloads().into_iter().collect();
        let mut next_calendar = Instant::now();
        loop {
            let event = match events.recv_timeout(TICK) {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let conf = config::load();
            let minutes = |key: &str, default: u64| {
                Duration::from_secs(conf[key].as_u64().unwrap_or(default) * 60)
            };
            let now = Instant::now();
            let cooldown = minutes("agent_cooldown_minutes", 10);
            let mut reasons: Vec<String> = Vec::new();
            match &event {
                Some(event) => reasons.extend(moments.moment(
                    event,
                    now,
                    cooldown,
                    minutes("agent_away_minutes", 15),
                )),
                None => {
                    reasons.extend(moments.long_focus(
                        now,
                        minutes("agent_long_focus_minutes", 90),
                        cooldown,
                    ));
                    // Downloads and meetings are one-off events, so they skip the cooldown.
                    for name in new_downloads(&mut seen_downloads, downloads()) {
                        reasons.push(format!("a download finished: {name}"));
                    }
                    if now >= next_calendar {
                        next_calendar = now + CALENDAR_EVERY;
                        if let Ok(list) = google::events(1, 50, 0) {
                            reasons.extend(meetings_soon(
                                &list,
                                clock::epoch_now(),
                                &mut announced,
                            ));
                        }
                    }
                }
            }
            // Heartbeat nags skip the cooldown: each is new, and already sits in the notices feed.
            for fact in facts.try_iter() {
                reasons.push(format!(
                    "this just came up (already in their notices): {fact}"
                ));
            }
            if reasons.is_empty() {
                continue;
            }
            let clock = Local::now();
            if !conf["agent_enabled"].as_bool().unwrap_or(true)
                || crate::gate::muted(&conf, clock.minutes_of_day()).is_some()
            {
                continue;
            }
            let today = clock.today();
            said.retain(|(day, _)| *day == today);
            let earlier: Vec<&str> = said.iter().map(|(_, s)| s.as_str()).collect();
            let reason = reasons.join("; ");
            let result = look(&reason, &earlier, &mcp_config);
            // Every look, including the quiet ones, so quiet decisions can be tuned.
            let answer = match &result {
                Ok(line) => json!(line),
                Err(e) => json!(format!("error: {e}")),
            };
            crate::append_line(
                &crate::data_dir().join("agent_looks.jsonl"),
                &json!({"ts": crate::utc_now(), "reason": reason, "answer": answer}),
            );
            match result {
                Ok(Some(line)) => {
                    heartbeat::post(&line, "INFO");
                    out(heartbeat::Out::Speak(line.clone()));
                    said.push((today, line));
                }
                Ok(None) => {}
                Err(e) => out(heartbeat::Out::Notice(format!("ambient look failed: {e}"))),
            }
        }
    });
}

fn look(reason: &str, earlier: &[&str], mcp_config: &str) -> Result<Option<String>, String> {
    let dir = crate::data_dir();
    // Its own folder: Brain writes system.md there, which the chat brain re-reads on restart.
    let agent_dir = dir.join("brain").join("agent");
    std::fs::create_dir_all(&agent_dir).map_err(|e| e.to_string())?;
    let system = format!("{}\n\n{NOTE}", crate::system_prompt(&dir));
    // Most looks end in SKIP, so a cheaper model than the chat brain's does the job.
    let model = config::load()["agent_model"]
        .as_str()
        .unwrap_or("sonnet")
        .to_string();
    let (mut brain, replies) = Brain::spawn(&system, mcp_config, &agent_dir, Some(&model), || {})
        .map_err(|e| e.to_string())?;
    let said = if earlier.is_empty() {
        "(nothing yet)".to_string()
    } else {
        earlier.join("\n")
    };
    brain
        .send(&format!(
            "Why you're looking: {reason}.\n\nRecent activity:\n{}\n\nUnread notices: {}\n\nAlready said today:\n{said}",
            recent_activity(15),
            heartbeat::count_unread()
        ))
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + LOOK_TIMEOUT;
    let mut text = String::new();
    loop {
        let wait = deadline.saturating_duration_since(Instant::now());
        match replies.recv_timeout(wait) {
            // Only the final message is the answer; earlier ones precede tool calls.
            Ok(BrainEvent::NewMessage) => text.clear(),
            Ok(BrainEvent::Delta(delta)) => text.push_str(&delta),
            Ok(BrainEvent::Done(usage)) => {
                crate::record_usage(&usage);
                break;
            }
            Ok(BrainEvent::Tool(_)) => {}
            Ok(BrainEvent::Error(e)) => return Err(e),
            Err(_) => return Err("no answer in 3 minutes".into()),
        }
    }
    Ok(answer(&text))
}

// Fails closed: a reply that isn't an explicit SAY: (a "nothing right now", an explanation of
// why it's quiet, a stray tool narration) is never spoken.
fn answer(text: &str) -> Option<String> {
    let text = text.trim();
    let said = text
        .get(..SAY.len())
        .filter(|head| head.eq_ignore_ascii_case(SAY))
        .map(|_| text[SAY.len()..].trim())?;
    let bare = said.trim_matches(|c: char| c == '(' || c == ')' || c == '.' || c == '"');
    let quiet = bare.is_empty()
        || bare.eq_ignore_ascii_case("skip")
        || bare.to_lowercase().starts_with("nothing");
    (!quiet).then(|| said.to_string())
}

// Oldest first, e.g. "12 min ago: using code.exe — main.rs".
fn recent_activity(limit: u32) -> String {
    let path = crate::data_dir().join("sense.db");
    let Ok(db) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return "(no activity log)".into();
    };
    let query = "SELECT CAST((julianday('now') - julianday(ts)) * 1440 AS INTEGER), kind, exe, title, idle_ms
                 FROM events ORDER BY id DESC LIMIT ?1";
    let rows: Vec<String> = db
        .prepare(query)
        .and_then(|mut stmt| {
            stmt.query_map([limit], |r| {
                let ago: i64 = r.get(0)?;
                let kind: String = r.get(1)?;
                let exe: Option<String> = r.get(2)?;
                let title: Option<String> = r.get(3)?;
                let idle: Option<i64> = r.get(4)?;
                let what = match (kind.as_str(), exe, idle) {
                    ("focus", Some(exe), _) => {
                        format!("using {exe} — {}", title.unwrap_or_default())
                    }
                    ("idle_start", ..) => "went idle".into(),
                    ("idle_end", _, Some(ms)) => format!("came back after {} min", ms / 60_000),
                    (kind, ..) => kind.to_string(),
                };
                Ok(format!("{ago} min ago: {what}"))
            })?
            .collect()
        })
        .unwrap_or_default();
    rows.into_iter().rev().collect::<Vec<_>>().join("\n")
}

// ---- action log and undo -----------------------------------------------------

fn actions_path() -> PathBuf {
    crate::data_dir().join("agent_actions.jsonl")
}

// The vault file a workspace write will touch, so its old content can be kept for undo.
fn workspace_target(name: &str, args: &Value) -> Option<String> {
    let arg = |k: &str| args[k].as_str().unwrap_or("").to_string();
    match name {
        "write_draft" => Some(format!("drafts/active/{}", arg("name"))),
        "write_scratch" => Some(format!("scratch/{}", arg("path"))),
        _ => None,
    }
}

// Runs one of the agent's tool calls and records it in agent_actions.jsonl, with what undo needs.
pub fn logged(
    name: &str,
    args: &Value,
    vault: Option<&Path>,
    run: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    logged_to(&actions_path(), name, args, vault, run)
}

fn logged_to(
    log: &Path,
    name: &str,
    args: &Value,
    vault: Option<&Path>,
    run: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    let target = workspace_target(name, args)
        .zip(vault)
        .and_then(|(rel, v)| vault::validate(v, &rel).ok().map(|path| (rel, path)));
    let previous = target
        .as_ref()
        .map(|(_, path)| std::fs::read_to_string(path).ok());
    let result = run();
    if let Ok(output) = &result {
        let undo = match (target, previous) {
            (Some((rel, _)), Some(previous)) if output.starts_with("Wrote") => {
                json!({"path": rel, "previous": previous})
            }
            _ if name == "create_reminder" => json!({"reminder": args["title"]}),
            _ => Value::Null,
        };
        let entry = json!({
            "ts": crate::utc_now(),
            "tool": name,
            "args": args,
            "result": output.chars().take(300).collect::<String>(),
            "undo": undo,
        });
        crate::append_line(log, &entry);
    }
    result
}

// Reverses the agent's most recent undoable action that wasn't undone already.
pub fn undo_last(vault: Option<&Path>) -> String {
    undo_last_in(&actions_path(), vault)
}

fn undo_last_in(log: &Path, vault: Option<&Path>) -> String {
    let mut rows: Vec<Value> = std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let Some(row) = rows
        .iter_mut()
        .rev()
        .find(|r| !r["undo"].is_null() && r["undone"] != true)
    else {
        return "Nothing of mine to undo.".into();
    };
    let undo = &row["undo"];
    let message = if let Some(rel) = undo["path"].as_str() {
        let Some(path) = vault.and_then(|v| vault::validate(v, rel).ok()) else {
            return format!("Can't undo the write to {rel}: no vault.");
        };
        let done = match undo["previous"].as_str() {
            Some(previous) => std::fs::write(&path, previous),
            None => std::fs::remove_file(&path),
        };
        match (done, undo["previous"].is_string()) {
            (Ok(()), true) => format!("Put {rel} back the way it was."),
            (Ok(()), false) => format!("Deleted {rel}, which I'd created."),
            (Err(e), _) => return format!("Couldn't undo the write to {rel}: {e}"),
        }
    } else if let Some(title) = undo["reminder"].as_str() {
        google::complete_reminder(title)
    } else {
        return "That action can't be undone.".into();
    };
    row["undone"] = true.into();
    let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
    let _ = std::fs::write(log, text);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    fn focus(exe: &str) -> Event {
        Event::Focus {
            exe: Some(exe.into()),
            title: Some("t".into()),
        }
    }

    #[test]
    fn a_crash_or_error_window_is_a_moment_once_per_cooldown() {
        let mut g = Moments::default();
        let t0 = Instant::now();
        let (cool, away) = (Duration::from_secs(600), Duration::from_secs(900));
        let titled = |t: &str| Event::Focus {
            exe: Some("code.exe".into()),
            title: Some(t.into()),
        };
        assert!(
            g.moment(&titled("main.rs - Visual Studio Code"), t0, cool, away)
                .is_none()
        );
        let reason = g
            .moment(
                &titled("Visual Studio Code (Not Responding)"),
                t0,
                cool,
                away,
            )
            .unwrap();
        assert!(reason.contains("code.exe"), "{reason}");
        // The raw title is attacker-controlled text and stays out of the prompt.
        assert!(!reason.contains("Not Responding"), "{reason}");
        // Inside the cooldown a second one is not another look.
        let soon = t0 + Duration::from_secs(30);
        assert!(g.moment(&titled("Error"), soon, cool, away).is_none());
        for t in ["Error", "app.exe has stopped working", "Error: disk full"] {
            assert!(error_title(t), "{t}");
        }
        assert!(!error_title("Error handling in Rust - Google Chrome"));
    }

    #[test]
    fn only_long_absences_are_moments_and_switches_just_restart_the_stretch() {
        let mut g = Moments::default();
        let t0 = Instant::now();
        let (cool, away) = (Duration::from_secs(600), Duration::from_secs(900));
        let at = |s: u64| t0 + Duration::from_secs(s);
        // No app switch is a moment, however long since the last look.
        for (exe, s) in [("code.exe", 0), ("chrome.exe", 700), ("discord.exe", 1400)] {
            assert!(g.moment(&focus(exe), at(s), cool, away).is_none(), "{exe}");
        }
        assert_eq!(g.app.as_deref(), Some("discord.exe"));
        // Vesper's own window says nothing about what the user is doing.
        assert!(
            g.moment(&focus("vesper.exe"), at(2000), cool, away)
                .is_none()
        );
        assert_eq!(g.app.as_deref(), Some("discord.exe"));
        let short = Event::IdleEnd { idle_ms: 60_000 };
        assert!(g.moment(&short, at(2000), cool, away).is_none());
        let long = Event::IdleEnd {
            idle_ms: 20 * 60_000,
        };
        let reason = g.moment(&long, at(2000), cool, away).unwrap();
        assert!(reason.contains("20 minutes"), "{reason}");
        // Alt-Tab and the tray are Windows itself, but a real folder window is a switch.
        let alt_tab = Event::Focus {
            exe: Some("explorer.exe".into()),
            title: Some("Task Switching".into()),
        };
        g.moment(&alt_tab, at(5000), cool, away);
        assert_eq!(g.app.as_deref(), Some("discord.exe"));
        let folder = Event::Focus {
            exe: Some("explorer.exe".into()),
            title: Some("Downloads".into()),
        };
        g.moment(&folder, at(5000), cool, away);
        assert_eq!(g.app.as_deref(), Some("explorer.exe"));
    }

    #[test]
    fn only_say_is_spoken() {
        // Real quiet replies the agent gave instead of the keyword; all used to be spoken.
        for quiet in [
            "SKIP",
            "NOTHING",
            "Nothing right now.",
            "(no output — nothing urgent)",
            "(nothing — personal time, no urgent work)",
            "Nothing urgent. Keep going.",
            "Nothing urgent flagged. You're clear to keep going.",
            "",
            "SAY:",
            "SAY: (nothing)",
            "say: Nothing right now.",
        ] {
            assert_eq!(answer(quiet), None, "{quiet:?} should stay quiet");
        }
        assert_eq!(
            answer(" SAY: Opened your notes. "),
            Some("Opened your notes.".into())
        );
        assert_eq!(answer("say: Plug in soon."), Some("Plug in soon.".into()));
    }

    #[test]
    fn long_focus_is_flagged_once_per_stretch() {
        let mut g = Moments::default();
        let t0 = Instant::now();
        let (cool, after) = (Duration::from_secs(600), Duration::from_secs(5400));
        let away = Duration::from_secs(900);
        let at = |s: u64| t0 + Duration::from_secs(s);
        g.moment(&focus("code.exe"), t0, cool, away);
        assert!(g.long_focus(at(3000), after, cool).is_none());
        assert!(
            g.long_focus(at(5400), after, cool)
                .unwrap()
                .contains("90 minutes")
        );
        assert!(g.long_focus(at(9000), after, cool).is_none());
        // A break starts a new stretch.
        g.moment(&Event::IdleStart, at(9000), cool, away);
        assert!(g.long_focus(at(20000), after, cool).is_none());
        g.moment(&Event::IdleEnd { idle_ms: 60_000 }, at(20000), cool, away);
        assert!(g.long_focus(at(25400), after, cool).is_some());
    }

    #[test]
    fn meetings_are_announced_once_5_to_15_minutes_ahead() {
        let now = clock::parse_iso("2026-12-03T10:00:00Z", 0).unwrap();
        let ev = |start: &str| google::Event {
            summary: "Standup".into(),
            start: start.into(),
        };
        let list = vec![
            ev("2026-12-03T18:10:00+08:00"),
            ev("2026-12-03T10:30:00Z"),
            ev("2026-12-03"),
        ];
        let mut announced = HashSet::new();
        assert_eq!(
            meetings_soon(&list, now, &mut announced),
            vec!["\"Standup\" starts in 10 minutes"]
        );
        assert!(meetings_soon(&list, now, &mut announced).is_empty());
    }

    #[test]
    fn only_finished_new_downloads_count() {
        let mut seen: HashSet<String> = ["old.pdf".to_string()].into();
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let fresh = new_downloads(&mut seen, names(&["old.pdf", "a.zip.crdownload", "b.pdf"]));
        assert_eq!(fresh, vec!["b.pdf"]);
        let fresh = new_downloads(&mut seen, names(&["old.pdf", "a.zip", "b.pdf"]));
        assert_eq!(fresh, vec!["a.zip"]);
    }

    #[test]
    fn agent_writes_are_logged_and_undone_newest_first() {
        let dir = std::env::temp_dir().join(format!("vesper-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let vault = dir.join("vault");
        std::fs::create_dir_all(vault.join("scratch")).unwrap();
        std::fs::write(vault.join("scratch/a.md"), "old").unwrap();
        let log = dir.join("actions.jsonl");
        let write = |path: &str, text: &str| {
            let args = json!({"path": path, "text": text});
            logged_to(&log, "write_scratch", &args, Some(&vault), || {
                Ok(vault::write_workspace(
                    &vault,
                    &format!("scratch/{path}"),
                    text,
                ))
            })
            .unwrap();
        };
        write("a.md", "new");
        write("b.md", "fresh");
        let _ = logged_to(&log, "list_windows", &json!({}), Some(&vault), || {
            Ok("w".into())
        });

        assert!(undo_last_in(&log, Some(&vault)).contains("Deleted scratch/b.md"));
        assert!(!vault.join("scratch/b.md").exists());
        assert!(undo_last_in(&log, Some(&vault)).contains("back the way it was"));
        assert_eq!(
            std::fs::read_to_string(vault.join("scratch/a.md")).unwrap(),
            "old"
        );
        assert_eq!(undo_last_in(&log, Some(&vault)), "Nothing of mine to undo.");
        // A path outside the vault is never read into the log.
        let escape = json!({"path": "../../x", "text": "t"});
        let _ = logged_to(&log, "write_scratch", &escape, Some(&vault), || {
            Ok("Error: no".into())
        });
        assert_eq!(undo_last_in(&log, Some(&vault)), "Nothing of mine to undo.");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
