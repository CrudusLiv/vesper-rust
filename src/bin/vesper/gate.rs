// The one gate for unprompted speech: heartbeat lines and the ambient agent both end up here.
// A held line isn't lost: every producer already posts it to the notices feed. Things the user
// asked for (timers) skip the gate through heartbeat::Out::Alert.
use std::sync::atomic::Ordering;

use serde_json::Value;

use crate::{config, heartbeat};

// Why Vesper must stay quiet right now, if she must. Also lets the agent skip a pointless look.
pub fn muted(conf: &Value, minute: i64) -> Option<&'static str> {
    if config::paused() {
        Some("paused")
    } else if heartbeat::is_quiet(conf, minute) {
        Some("quiet hours")
    } else if heartbeat::BUSY.load(Ordering::Relaxed) {
        Some("a full-screen or silenced app is up")
    } else {
        None
    }
}

#[derive(Default)]
pub struct Gate {
    // (day, line) for what was spoken today, so the same line never plays twice.
    said: Vec<(String, String)>,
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
        self.said.push((today.to_string(), line));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repeats_are_held_until_tomorrow() {
        let mut g = Gate::default();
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
    fn quiet_hours_hold_everything() {
        let mut g = Gate::default();
        let conf = json!({"quiet_hours_start": "22:00", "quiet_hours_end": "09:00"});
        assert_eq!(
            g.admit("Hello.", &conf, 23 * 60, "2026-12-11"),
            Err("quiet hours")
        );
        // A held line isn't recorded, so it can still be said once the quiet ends.
        assert_eq!(g.admit("Hello.", &conf, 10 * 60, "2026-12-11"), Ok(()));
    }
}
