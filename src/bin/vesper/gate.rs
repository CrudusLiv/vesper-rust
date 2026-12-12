// The one gate for unprompted speech: heartbeat lines and the ambient agent both end up here.
// A held line isn't lost: every producer already posts it to the notices feed. Things the user
// asked for (timers) skip the gate through heartbeat::Out::Alert.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::{config, heartbeat};

// Unix seconds until which a mode ("focus", "movie") keeps her quiet; 0 when none is active.
static QUIET_UNTIL: AtomicU64 = AtomicU64::new(0);

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// A mode's "quiet_minutes": no unprompted speech for that long. Timers still go off.
pub fn quiet_for(minutes: u64) {
    QUIET_UNTIL.store(unix_now() + minutes * 60, Ordering::Relaxed);
}

// Why Vesper must stay quiet right now, if she must. Also lets the agent skip a pointless look.
pub fn muted(conf: &Value, minute: i64) -> Option<&'static str> {
    if config::paused() {
        Some("paused")
    } else if heartbeat::is_quiet(conf, minute) {
        Some("quiet hours")
    } else if unix_now() < QUIET_UNTIL.load(Ordering::Relaxed) {
        Some("a mode asked for quiet")
    } else if heartbeat::BUSY.load(Ordering::Relaxed) {
        Some("a full-screen or silenced app is up")
    } else {
        None
    }
}

pub struct Gate {
    // (day, line) for what was spoken today, so the same line never plays twice.
    said: Vec<(String, String)>,
    // When the last unprompted line passed, so a burst of moments isn't a burst of speech.
    last: Option<Instant>,
    gap: Duration,
}

impl Default for Gate {
    fn default() -> Self {
        Gate {
            said: Vec::new(),
            last: None,
            gap: Duration::from_secs(20),
        }
    }
}

impl Gate {
    // Ok to speak `text` now, or why not. Records it when it passes.
    pub fn admit(
        &mut self,
        text: &str,
        conf: &Value,
        minute: i64,
        today: &str,
    ) -> Result<(), &'static str> {
        if let Some(why) = muted(conf, minute) {
            return Err(why);
        }
        self.said.retain(|(day, _)| day == today);
        let line = text.trim().to_lowercase();
        if self.said.iter().any(|(_, said)| *said == line) {
            return Err("already said today");
        }
        if self.last.is_some_and(|at| at.elapsed() < self.gap) {
            return Err("too soon after the last line");
        }
        self.said.push((today.to_string(), line));
        self.last = Some(Instant::now());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repeats_are_held_until_tomorrow() {
        let mut g = Gate {
            gap: Duration::ZERO,
            ..Gate::default()
        };
        let conf = json!({"quiet_hours_start": "22:00", "quiet_hours_end": "09:00"});
        let noon = 12 * 60;
        assert_eq!(g.admit("Plug in soon.", &conf, noon, "2026-12-11"), Ok(()));
        assert_eq!(
            g.admit(" plug in SOON. ", &conf, noon, "2026-12-11"),
            Err("already said today")
        );
        assert_eq!(
            g.admit("Something else.", &conf, noon, "2026-12-11"),
            Ok(())
        );
        assert_eq!(g.admit("Plug in soon.", &conf, noon, "2026-12-12"), Ok(()));
    }

    #[test]
    fn lines_in_a_burst_are_held_and_a_held_line_is_not_recorded() {
        let mut g = Gate::default();
        let conf = json!({"quiet_hours_start": "22:00", "quiet_hours_end": "09:00"});
        let noon = 12 * 60;
        assert_eq!(g.admit("One.", &conf, noon, "2026-12-11"), Ok(()));
        assert_eq!(
            g.admit("Two.", &conf, noon, "2026-12-11"),
            Err("too soon after the last line")
        );
        g.gap = Duration::ZERO;
        assert_eq!(g.admit("Two.", &conf, noon, "2026-12-11"), Ok(()));
    }

    #[test]
    fn quiet_hours_hold_everything() {
        let mut g = Gate {
            gap: Duration::ZERO,
            ..Gate::default()
        };
        let conf = json!({"quiet_hours_start": "22:00", "quiet_hours_end": "09:00"});
        assert_eq!(
            g.admit("Hello.", &conf, 23 * 60, "2026-12-11"),
            Err("quiet hours")
        );
        // A held line isn't recorded, so it can still be said once the quiet ends.
        assert_eq!(g.admit("Hello.", &conf, 10 * 60, "2026-12-11"), Ok(()));
    }
}
