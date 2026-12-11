// Clipboard history by voice (opt-in, memory only): the last few things copied, so "what did I
// copy earlier?" and "put the second one back" work. Off unless config.json has
// "clipboard_history": true. Nothing is written to disk, so a restart forgets it. It skips copies
// that password managers mark as private (Windows' own exclusion format) and copies made in
// windows Vesper never reads.
use std::collections::VecDeque;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use windows::Win32::System::DataExchange::{
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, RegisterClipboardFormatW,
};
use windows::core::w;

use crate::{clock, config, hands, screenmem};

const KEEP: usize = 25;
const MAX_CHARS: usize = 2000;
const POLL: Duration = Duration::from_millis(1500);

type History = VecDeque<(i64, String)>;
static HISTORY: Mutex<History> = Mutex::new(VecDeque::new());

// Newest first; copying something again moves it to the front instead of listing it twice.
fn remember(history: &mut History, ts: i64, text: &str) {
    let text: String = text.trim().chars().take(MAX_CHARS).collect();
    if text.is_empty() {
        return;
    }
    history.retain(|(_, t)| *t != text);
    history.push_front((ts, text));
    history.truncate(KEEP);
}

// Tokens, keys and passwords look the same whoever copied them: a known prefix, or one long
// unbroken string of mixed letters and digits. Those never go to the model.
fn looks_secret(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "akia",
        "xox",
        "eyj",
        "-----begin",
        "glpat-",
    ];
    let t = text.trim();
    let lower = t.to_lowercase();
    if PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    t.len() >= 20
        && !t.contains(char::is_whitespace)
        && t.chars().any(|c| c.is_ascii_digit())
        && t.chars().any(|c| c.is_ascii_alphabetic())
        && !t.contains("://")
        && !t.contains('/')
        && !t.contains('\\')
        && !t.contains('.')
}

// Password managers set this format on what they copy, to keep it out of clipboard monitors.
fn excluded() -> bool {
    unsafe {
        let format = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        format != 0 && IsClipboardFormatAvailable(format).is_ok()
    }
}

pub fn spawn() {
    thread::spawn(|| {
        let mut last = unsafe { GetClipboardSequenceNumber() };
        loop {
            thread::sleep(POLL);
            let seq = unsafe { GetClipboardSequenceNumber() };
            // Whatever was copied before it was switched on is not kept.
            let on = config::load()["clipboard_history"].as_bool() == Some(true);
            if seq == last || !on {
                last = seq;
                continue;
            }
            last = seq;
            if excluded() || hands::resolve("front").is_err() {
                continue;
            }
            let Ok(mut board) = arboard::Clipboard::new() else {
                continue;
            };
            if let Ok(text) = board.get_text()
                && let Ok(mut history) = HISTORY.lock()
            {
                remember(&mut history, clock::epoch_now(), &text);
            }
        }
    });
}

const OFF: &str = "clipboard history is off: turn it on with \"clipboard_history\": true in config.json (it only remembers copies made after that, and only in memory).";

fn enabled() -> bool {
    config::load()["clipboard_history"].as_bool() == Some(true)
}

// The last `limit` copies, newest first, numbered for `restore`.
pub fn history(limit: usize) -> Result<String, String> {
    if !enabled() {
        return Err(OFF.into());
    }
    let history = HISTORY.lock().map_err(|e| e.to_string())?;
    if history.is_empty() {
        return Ok("nothing copied since clipboard history was switched on".into());
    }
    let now = clock::epoch_now();
    Ok(history
        .iter()
        .take(limit)
        .enumerate()
        .map(|(i, (ts, text))| {
            let shown: String = if looks_secret(text) {
                "[hidden: looks like a key or password]".into()
            } else {
                text.replace('\n', " ").chars().take(100).collect()
            };
            format!("{}. ({}) {shown}", i + 1, screenmem::ago(now - ts))
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

// Puts entry `n` (1 = newest) back on the clipboard, ready to paste.
pub fn restore(n: usize) -> Result<String, String> {
    if !enabled() {
        return Err(OFF.into());
    }
    let text = HISTORY
        .lock()
        .map_err(|e| e.to_string())?
        .get(n.saturating_sub(1))
        .map(|(_, t)| t.clone())
        .ok_or_else(|| format!("there is no copy number {n}"))?;
    arboard::Clipboard::new()
        .and_then(|mut board| board.set_text(text.clone()))
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "copied entry {n} back ({} characters)",
        text.chars().count()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_tokens_are_recognised_but_ordinary_text_and_links_are_not() {
        for secret in [
            "sk-ant-api03-abcdefghijklmnop",
            "ghp_1234567890abcdefghijklmnopqrstuv",
            "AKIAIOSFODNN7EXAMPLE",
            "-----BEGIN PRIVATE KEY-----",
            "x7Gh29KdLmQp40ZtVb81aWc3",
        ] {
            assert!(looks_secret(secret), "{secret}");
        }
        for fine in [
            "meet at 5pm tomorrow",
            "https://example.com/some/long/path/abc123def456",
            "C:\\Users\\me\\Documents\\report2024final.docx",
            "short1",
            "version1.2.3-release-candidate",
        ] {
            assert!(!looks_secret(fine), "{fine}");
        }
    }

    #[test]
    fn newest_first_no_duplicates_capped_and_blanks_ignored() {
        let mut h = History::new();
        remember(&mut h, 1, "first");
        remember(&mut h, 2, "  second \n");
        remember(&mut h, 3, "   ");
        remember(&mut h, 4, "first");
        let order: Vec<&str> = h.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(order, ["first", "second"]);
        assert_eq!(h[0].0, 4);
        for i in 0..40 {
            remember(&mut h, i, &format!("copy {i}"));
        }
        assert_eq!(h.len(), KEEP);
        assert_eq!(h[0].1, "copy 39");
        remember(&mut h, 0, &"x".repeat(MAX_CHARS * 2));
        assert_eq!(h[0].1.chars().count(), MAX_CHARS);
    }
}
