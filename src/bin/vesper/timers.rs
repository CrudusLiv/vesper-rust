// Timers and alarms. The tools run in the --mcp process, so timers.json is the hand-off: the tools
// write it, the app's watcher fires and removes due entries.
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::clock::{self, Local};

fn path() -> PathBuf {
    crate::data_dir().join("timers.json")
}

fn load() -> Vec<Value> {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

// ponytail: tools and watcher can race on the file; worst case one timer change is lost.
fn save(timers: &[Value]) -> Result<(), String> {
    let path = path();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, Value::from(timers.to_vec()).to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

// Due time (UTC epoch) for "in N minutes" or "at HH:MM" (next occurrence, local time).
pub fn due(now: &Local, minutes: Option<f64>, at: &str) -> Option<i64> {
    if let Some(m) = minutes.filter(|m| *m > 0.0) {
        return Some(now.utc + (m * 60.0).round() as i64);
    }
    let target = clock::hm(at, -1);
    if !(0..24 * 60).contains(&target) {
        return None;
    }
    let mut wait = (target - now.minutes_of_day()) * 60 - now.local().rem_euclid(60);
    if wait <= 0 {
        wait += 86_400;
    }
    Some(now.utc + wait)
}

fn spoken_in(secs: i64) -> String {
    let minutes = (secs + 30) / 60;
    if minutes < 1 {
        format!("{secs} seconds")
    } else {
        crate::heartbeat::format_duration(minutes)
    }
}

pub fn set(minutes: Option<f64>, at: &str, label: &str) -> Result<String, String> {
    let now = Local::now();
    let due = due(&now, minutes, at).ok_or("Give either minutes or a time as HH:MM.")?;
    let label = if label.trim().is_empty() {
        "Timer"
    } else {
        label.trim()
    };
    let mut timers = load();
    timers.push(json!({"id": format!("{due}-{}", timers.len()), "label": label, "due": due}));
    save(&timers)?;
    let at_local = clock::iso(due + now.offset);
    Ok(format!(
        "{label} set for {} (in {}).",
        &at_local[11..16],
        spoken_in(due - now.utc)
    ))
}

pub fn list() -> String {
    let now = Local::now();
    let timers = load();
    if timers.is_empty() {
        return "No timers running.".into();
    }
    timers
        .iter()
        .map(|t| {
            let due = t["due"].as_i64().unwrap_or(0);
            format!(
                "{}: {} left",
                t["label"].as_str().unwrap_or("Timer"),
                spoken_in((due - now.utc).max(0))
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Cancels timers whose label contains `label`; an empty label cancels them all.
pub fn cancel(label: &str) -> Result<String, String> {
    let needle = label.trim().to_lowercase();
    let mut timers = load();
    let before = timers.len();
    timers.retain(|t| {
        !t["label"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .contains(&needle)
    });
    let gone = before - timers.len();
    save(&timers)?;
    Ok(match gone {
        0 => format!("No timer matching {label:?}."),
        1 => "Cancelled one timer.".into(),
        n => format!("Cancelled {n} timers."),
    })
}

// Checks every second; each due timer is handed to `fire` once and removed.
pub fn spawn(fire: impl Fn(String) + Send + 'static) {
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            let timers = load();
            if timers.is_empty() {
                continue;
            }
            let now = clock::epoch_now();
            let (done, left): (Vec<Value>, Vec<Value>) = timers
                .into_iter()
                .partition(|t| t["due"].as_i64().is_some_and(|d| d <= now));
            if done.is_empty() || save(&left).is_err() {
                continue;
            }
            for t in done {
                fire(t["label"].as_str().unwrap_or("Timer").to_string());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_handles_minutes_and_clock_times() {
        // 10:00:30 local, UTC+8.
        let now = Local {
            utc: 1_000_000 * 86_400 + 2 * 3600 + 30,
            offset: 8 * 3600,
        };
        assert_eq!(now.minutes_of_day(), 600);
        assert_eq!(due(&now, Some(5.0), ""), Some(now.utc + 300));
        assert_eq!(due(&now, Some(0.5), ""), Some(now.utc + 30));
        // Later today, and a time already past rolls to tomorrow.
        assert_eq!(due(&now, None, "10:30"), Some(now.utc + 30 * 60 - 30));
        assert_eq!(due(&now, None, "09:00"), Some(now.utc + 23 * 3600 - 30));
        assert_eq!(due(&now, None, "nonsense"), None);
        assert_eq!(due(&now, Some(0.0), ""), None);
    }
}
