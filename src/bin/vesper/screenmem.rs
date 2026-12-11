// Screen memory (opt-in): every few minutes the text of the front window is read with Windows OCR
// and kept in a small local full-text database, so "what was that error I saw earlier?" can be
// answered. Off unless config.json has "screen_memory": true. It never reads password managers,
// private-browsing windows or Vesper herself (hands::resolve refuses those), pauses while Vesper
// is paused or a full-screen app is up, and forgets after `screen_memory_days`. The text stays on
// this PC; only a search the user asks for sends any of it to the brain.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use rusqlite::{Connection, params};

use crate::{clock, config, hands, heartbeat, search};

const MAX_TEXT: usize = 4000;
// Less than this is a blank page, a login box or noise.
const MIN_TEXT: usize = 20;

fn db_path() -> PathBuf {
    crate::data_dir().join("screen_memory.db")
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS snaps USING fts5(text, exe UNINDEXED, title UNINDEXED, ts UNINDEXED);",
    )?;
    Ok(conn)
}

fn save(conn: &Connection, ts: i64, exe: &str, title: &str, text: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO snaps (text, exe, title, ts) VALUES (?1, ?2, ?3, ?4)",
        params![text, exe, title, ts.to_string()],
    )
    .map(|_| ())
}

fn prune(conn: &Connection, before: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM snaps WHERE CAST(ts AS INTEGER) < ?1",
        params![before],
    )
}

pub(crate) fn ago(secs: i64) -> String {
    match secs {
        s if s < 90 => "just now".into(),
        s if s < 5400 => format!("{} min ago", s / 60),
        s if s < 172_800 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

fn find(conn: &Connection, query: &str, limit: usize, now: i64) -> Result<String, String> {
    let q = search::fts_safe(query);
    if q.is_empty() {
        return Err("nothing to search for".into());
    }
    let mut stmt = conn
        .prepare(
            "SELECT ts, exe, title, snippet(snaps, 0, '[', ']', '…', 24) FROM snaps \
             WHERE snaps MATCH ?1 ORDER BY rank LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![q, limit as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let lines: Vec<String> = rows
        .flatten()
        .map(|(ts, exe, title, snip)| {
            let secs = now - ts.parse::<i64>().unwrap_or(now);
            format!(
                "{} in {exe} ({title}): {}",
                ago(secs),
                snip.replace('\n', " ")
            )
        })
        .collect();
    if lines.is_empty() {
        Ok(format!(
            "nothing on screen matched {query:?} (screen memory only holds what was on screen while it was switched on)."
        ))
    } else {
        Ok(lines.join("\n"))
    }
}

pub fn search(query: &str, limit: usize) -> Result<String, String> {
    let conn = open(&db_path()).map_err(|e| e.to_string())?;
    find(&conn, query, limit, clock::epoch_now())
}

// Forgets everything.
pub fn clear() -> Result<String, String> {
    let path = db_path();
    if !path.exists() {
        return Ok("screen memory was already empty".into());
    }
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    Ok("screen memory erased".into())
}

fn digest(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

// One look at the front window; nothing is saved if it reads the same as last time.
fn capture(conn: &Connection, last: &mut u64) -> Result<(), String> {
    let win = hands::resolve("front")?;
    let text = hands::ocr_text(&win)?;
    let text: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_TEXT)
        .collect();
    let seen = digest(&text);
    if text.chars().count() < MIN_TEXT || seen == *last {
        return Ok(());
    }
    *last = seen;
    save(conn, clock::epoch_now(), &win.exe, &win.title, &text).map_err(|e| e.to_string())
}

pub fn spawn() {
    thread::spawn(|| {
        let mut last = 0;
        loop {
            let minutes = config::load()["screen_memory_minutes"]
                .as_u64()
                .unwrap_or(5)
                .max(1);
            thread::sleep(Duration::from_secs(minutes * 60));
            let conf = config::load();
            if conf["screen_memory"].as_bool() != Some(true)
                || config::paused()
                || heartbeat::BUSY.load(Ordering::Relaxed)
            {
                continue;
            }
            let Ok(conn) = open(&db_path()) else { continue };
            let days = conf["screen_memory_days"].as_i64().unwrap_or(14).max(1);
            let _ = prune(&conn, clock::epoch_now() - days * 86_400);
            // A refused window (private, password manager) or an OCR hiccup just skips this look.
            let _ = capture(&conn, &mut last);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE snaps USING fts5(text, exe UNINDEXED, title UNINDEXED, ts UNINDEXED);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn what_was_on_screen_can_be_found_and_old_looks_are_forgotten() {
        let conn = memory();
        let now = 1_800_000_000;
        save(
            &conn,
            now - 7200,
            "code.exe",
            "main.rs",
            "error[E0425]: cannot find function frobnicate",
        )
        .unwrap();
        save(
            &conn,
            now - 30 * 86_400,
            "chrome.exe",
            "docs",
            "frobnicate the widgets",
        )
        .unwrap();
        let hit = find(&conn, "frobnicate", 5, now).unwrap();
        assert!(hit.contains("2 h ago in code.exe (main.rs)"), "{hit}");
        assert!(hit.contains("[frobnicate]"), "{hit}");
        assert_eq!(prune(&conn, now - 14 * 86_400).unwrap(), 1);
        let after = find(&conn, "frobnicate", 5, now).unwrap();
        assert!(!after.contains("chrome.exe"), "{after}");
        assert!(
            find(&conn, "zzz", 5, now)
                .unwrap()
                .contains("nothing on screen")
        );
        assert!(find(&conn, "  !! ", 5, now).is_err());
    }

    // Reads whatever window is in front, so it only runs on request: cargo test live -- --ignored
    #[test]
    #[ignore]
    fn live_capture_reads_the_front_window() {
        let conn = memory();
        let mut last = 0;
        capture(&conn, &mut last).unwrap();
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM snaps", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        let text: String = conn
            .query_row("SELECT text FROM snaps", [], |r| r.get(0))
            .unwrap();
        println!(
            "read {} chars: {}",
            text.len(),
            &text[..text.len().min(200)]
        );
    }

    #[test]
    fn times_read_naturally() {
        assert_eq!(ago(10), "just now");
        assert_eq!(ago(600), "10 min ago");
        assert_eq!(ago(7200), "2 h ago");
        assert_eq!(ago(3 * 86_400), "3 days ago");
    }
}
