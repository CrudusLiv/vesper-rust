// One-way push to the user's phone: when they've stepped away from the PC, what Vesper would have
// said aloud (timers, reminders, nags) is also posted to a webhook they set up, so it reaches
// them. A Discord webhook URL gets Discord's JSON; any other https URL (ntfy.sh/<topic>, say) gets
// the text as the body. Off unless config.json has "phone_webhook_url". Replies from the phone
// need the Discord bot instead (discord.rs); when it's set up, pushes go through it and the
// webhook is ignored. The URL is a secret, so it never goes into the log.
use std::thread;

use serde_json::{Value, json};

const DEFAULT_AWAY_MINUTES: u64 = 10;
// Discord caps a message at 2000 characters.
const MAX_CHARS: usize = 1500;

// The webhook to use right now, if there is one and the user has been away long enough.
fn away_secs(conf: &Value) -> u64 {
    conf["phone_after_minutes"]
        .as_u64()
        .unwrap_or(DEFAULT_AWAY_MINUTES)
        * 60
}

fn target(conf: &Value, idle_secs: u64) -> Option<String> {
    let url = conf["phone_webhook_url"].as_str()?.trim();
    (url.starts_with("https://") && idle_secs >= away_secs(conf)).then(|| url.to_string())
}

fn is_discord(url: &str) -> bool {
    [
        "https://discord.com/api/webhooks/",
        "https://discordapp.com/api/webhooks/",
    ]
    .iter()
    .any(|p| url.starts_with(p))
}

pub fn push(conf: &Value, text: &str, idle_secs: u64) {
    if crate::discord::ready(conf) {
        if idle_secs >= away_secs(conf) {
            crate::discord::push(conf, &text.chars().take(MAX_CHARS).collect::<String>());
        }
        return;
    }
    let Some(url) = target(conf, idle_secs) else {
        return;
    };
    let text: String = text.chars().take(MAX_CHARS).collect();
    thread::spawn(move || {
        let sent = if is_discord(&url) {
            crate::http().post(&url).send_json(json!({"content": text}))
        } else {
            crate::http()
                .post(&url)
                .header("Title", "Vesper")
                .send(text.as_str())
        };
        if let Err(e) = sent {
            let why = e.to_string().replace(&url, "[webhook]");
            crate::logfile::line(&format!("phone push failed: {why}"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_only_pushes_when_set_up_secure_and_the_user_is_away() {
        let conf = json!({"phone_webhook_url": " https://ntfy.sh/mytopic "});
        // Default: away for 10 minutes.
        assert_eq!(target(&conf, 599), None);
        assert_eq!(
            target(&conf, 600).as_deref(),
            Some("https://ntfy.sh/mytopic")
        );
        let soon = json!({"phone_webhook_url": "https://ntfy.sh/t", "phone_after_minutes": 1});
        assert!(target(&soon, 60).is_some());
        // Not set up, or not https: nothing leaves the PC.
        assert_eq!(target(&json!({}), 9999), None);
        assert_eq!(
            target(&json!({"phone_webhook_url": "http://ntfy.sh/t"}), 9999),
            None
        );
    }

    #[test]
    fn discord_urls_get_json_and_others_plain_text() {
        assert!(is_discord("https://discord.com/api/webhooks/1/abc"));
        assert!(!is_discord("https://ntfy.sh/topic"));
        assert!(!is_discord(
            "https://evil.example/https://discord.com/api/webhooks/1/abc"
        ));
    }
}
