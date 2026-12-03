// Python Vesper's memory_reflect.py: once a day, each not-yet-reflected daily note is distilled into
// durable MEMORY.md bullets and concept/research notes, grounded in the audit log.
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::clock::{Local, add_days};
use crate::{config, context};

const MAX_CATCHUP_DAYS: usize = 7;
// MEMORY.md is loaded into every session: past MAX its oldest bullets move to the archive, down to TARGET.
const MEMORY_MAX_CHARS: usize = 12000;
const MEMORY_TARGET_CHARS: usize = 9000;
const PROMPT_MEMORY_CHARS: usize = 20000;
const MAX_ITEM_CHARS: usize = 200;
// Python ran at 08:00; before that yesterday may still be getting written.
const RUN_AFTER_MINUTE: i64 = 8 * 60;

const SYSTEM: &str = r#"You curate CrudusLiv's long-term memory.

You receive a daily log, optionally a RAW SIGNALS block (facts taken straight
from the audit log: what was approved or denied, what happened to alerts,
instruction-like text found in tool output), the current MEMORY.md, and the
titles of existing concept/research notes. Output STRICT JSON only -- no
prose, no markdown fences:

{
  "new_decisions": ["one line each -- durable choices made that day"],
  "new_lessons":   ["one line each -- what worked, what didn't, what to do differently"],
  "new_facts":     ["one line each -- non-obvious facts about systems/people/projects"],
  "new_mistakes":  ["one line each -- something Vesper got wrong or a tool that failed"],
  "new_concepts":  [{"title": "...", "note": "..."}],
  "new_research":  [{"title": "...", "note": "..."}],
  "new_stances":   ["one line each -- an opinion/reaction you (Vesper) actually expressed"]
}

Rules:
- Be RUTHLESS. Most chatter is not durable. Empty arrays are correct most days.
- Record ONLY what the log or the RAW SIGNALS block explicitly states. Never
  infer motives, preferences or facts that are not written there. If you are
  unsure, leave it out.
- Don't duplicate items already present in MEMORY.md.
- Each decision/lesson/fact/mistake item <= 100 chars. No headers, no markdown formatting.
- Skip small fixes, debugging steps, and in-the-moment decisions that won't matter
  next month.
- new_decisions/new_lessons/new_facts are about VESPER'S OWN BUILD (the voice
  app, the agent layer, this repo) -- never about CrudusLiv's coursework, life,
  or outside interests.
- new_mistakes: a concrete error Vesper made, a correction CrudusLiv gave, a
  tool call that failed or was denied, or an alert pattern CrudusLiv kept
  dismissing -- only if the log or RAW SIGNALS shows it. Most days this is empty.
- new_concepts: a discrete idea/term/technique CrudusLiv learned or worked
  through (coursework, reading, a side project) -- NOT Vesper's own build.
  If it matches an EXISTING concept title given below, reuse that exact title
  so it gets appended to instead of duplicated.
- new_research: a broader topic/thread CrudusLiv is exploring, worth an
  evolving note rather than a fixed definition. Same reuse-existing-title rule.
- Each concept/research "note" is 1-3 plain sentences: what was learned or
  explored, and why it matters. No markdown formatting.
- new_stances: an opinion, prediction, or reaction YOU (Vesper) actually
  expressed that day -- not a fact about CrudusLiv, not a project decision.
  Only include it if it's something worth bringing up again later (a real
  disagreement, a prediction, a recurring complaint) -- most days this is
  empty. Each item <= 100 chars, plain text, include enough of what it was
  about that reading it cold weeks later still makes sense."#;

pub fn status_path() -> PathBuf {
    crate::data_dir().join("reflect_status.json")
}

fn read_last(path: &Path) -> Option<String> {
    let status: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    status["last_reflected_date"].as_str().map(str::to_string)
}

// Days after the last reflected one up to yesterday, newest seven; just yesterday the first time.
pub fn pending_days(last: Option<&str>, yesterday: &str) -> Vec<String> {
    let Some(mut day) = last.and_then(|l| add_days(l, 1)) else {
        return vec![yesterday.to_string()];
    };
    let mut days = Vec::new();
    while day.as_str() <= yesterday {
        days.push(day.clone());
        let Some(next) = add_days(&day, 1) else { break };
        day = next;
    }
    let skip = days.len().saturating_sub(MAX_CATCHUP_DAYS);
    days.split_off(skip)
}

// The day's audit facts: alert outcomes, gated tools not approved, instruction-like tool output.
fn gather_signals(audit: &str, day: &str) -> String {
    let mut outcomes = Vec::new();
    let mut denied: std::collections::BTreeMap<String, usize> = Default::default();
    let mut injections = Vec::new();
    for e in audit
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        if !e["ts"].as_str().unwrap_or("").starts_with(day) {
            continue;
        }
        let content = e["content"].as_str().unwrap_or("");
        let tool = e["tool"].as_str().unwrap_or("?");
        match (e["role"].as_str(), e["outcome"].as_str()) {
            (Some("outcome"), _) => outcomes.push(format!("- {content}")),
            (Some("tool"), Some(o @ ("cancelled" | "timeout" | "paused"))) => {
                *denied.entry(format!("{tool} {o}")).or_default() += 1;
            }
            (Some("tool"), Some("injection")) => injections.push(format!("- {tool}: {content}")),
            _ => {}
        }
    }
    let mut blocks = Vec::new();
    if !outcomes.is_empty() {
        outcomes.truncate(20);
        blocks.push(format!(
            "What happened to alerts and tasks:\n{}",
            outcomes.join("\n")
        ));
    }
    if !denied.is_empty() {
        let lines: Vec<String> = denied.iter().map(|(k, n)| format!("- {k} x{n}")).collect();
        blocks.push(format!("Confirmations not approved:\n{}", lines.join("\n")));
    }
    if !injections.is_empty() {
        injections.truncate(10);
        blocks.push(format!(
            "Instruction-like text found in tool output:\n{}",
            injections.join("\n")
        ));
    }
    blocks.join("\n\n").chars().take(3000).collect()
}

fn norm(text: &str) -> String {
    let spaced: String = text
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                ' '
            }
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Appends new bullets at the end of `## section`, skipping anything already in the text.
pub fn insert_into_section(
    text: &str,
    section: &str,
    items: &[String],
    date: &str,
    source: Option<&str>,
) -> (String, usize) {
    let marker = format!("## {section}");
    let Some(start) = text.find(&marker) else {
        return (text.to_string(), 0);
    };
    let mut seen = norm(text);
    let mut fresh = Vec::new();
    for item in items {
        let item: String = item.trim().chars().take(MAX_ITEM_CHARS).collect();
        let key = norm(&item);
        if key.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.push(' ');
        seen.push_str(&key);
        fresh.push(item);
    }
    if fresh.is_empty() {
        return (text.to_string(), 0);
    }
    let next = text[start + 1..].find("\n## ").map(|i| i + start + 1);
    let end = next.unwrap_or(text.len());
    let tag = source.map(|s| format!(" ([[{s}]])")).unwrap_or_default();
    let additions: String = fresh
        .iter()
        .map(|i| format!("- {date} — {i}{tag}\n"))
        .collect();
    let mut out = format!(
        "{}{}\n{additions}",
        &text[..start],
        text[start..end].trim_end()
    );
    if next.is_some() {
        out.push('\n');
        out.push_str(text[end..].trim_start_matches('\n'));
    }
    (out, fresh.len())
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

fn strings(items: &Value, key: &str, prefix: &str) -> Vec<String> {
    items[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| format!("{prefix}{s}"))
        .collect()
}

fn append_to_memory(memory: &Path, items: &Value, day: &str) -> usize {
    let Ok(mut text) = std::fs::read_to_string(memory) else {
        return 0;
    };
    let mut added = 0;
    for (section, key, prefix) in [
        ("Decisions", "new_decisions", ""),
        ("Lessons", "new_lessons", ""),
        ("Stances", "new_stances", ""),
        ("Lessons", "new_facts", "(fact) "),
        ("Lessons", "new_mistakes", "(mistake) "),
    ] {
        let (next, n) =
            insert_into_section(&text, section, &strings(items, key, prefix), day, Some(day));
        text = next;
        added += n;
    }
    if added > 0 && write_atomic(memory, &text).is_err() {
        return 0;
    }
    added
}

// Moves the oldest Decisions/Lessons bullets to MEMORY-archive.md (still indexed); deletes nothing.
fn archive_old_memory(memory: &Path, archive: &Path, today: &str) -> usize {
    let Ok(text) = std::fs::read_to_string(memory) else {
        return 0;
    };
    if text.chars().count() <= MEMORY_MAX_CHARS {
        return 0;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut section = "";
    let mut candidates: Vec<(String, usize)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(name) = line.strip_prefix("## ") {
            section = name.trim();
        } else if line.starts_with("- ") && matches!(section, "Decisions" | "Lessons") {
            let date = line
                .get(2..12)
                .filter(|d| context::is_date(d))
                .unwrap_or("9999-99-99");
            candidates.push((date.to_string(), i));
        }
    }
    candidates.sort();
    let mut size = text.chars().count();
    let mut moved = Vec::new();
    for (_, i) in candidates {
        if size <= MEMORY_TARGET_CHARS {
            break;
        }
        size -= lines[i].chars().count() + 1;
        moved.push(i);
    }
    if moved.is_empty() {
        return 0;
    }
    moved.sort();
    let header = if archive.exists() {
        String::new()
    } else {
        "# MEMORY archive\n\n> Older Decisions/Lessons moved out of MEMORY.md to keep the \
         always-loaded context small. Nothing is deleted.\n"
            .to_string()
    };
    let block: Vec<&str> = moved.iter().map(|&i| lines[i]).collect();
    let entry = format!("{header}\n## Archived {today}\n{}\n", block.join("\n"));
    let appended = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(archive)
        .and_then(|mut f| std::io::Write::write_all(&mut f, entry.as_bytes()));
    if appended.is_err() {
        return 0;
    }
    let kept: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !moved.contains(i))
        .map(|(_, l)| *l)
        .collect();
    let _ = write_atomic(memory, &kept.join("\n"));
    moved.len()
}

fn slugify(title: &str) -> String {
    let dashed: String = title
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '-'
            }
        })
        .collect();
    let slug = dashed
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        "untitled".into()
    } else {
        slug
    }
}

fn existing_titles(dir: &Path) -> Vec<String> {
    let mut titles: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    titles.sort();
    titles
}

// Creates concepts|research/<slug>.md, or appends a dated section to it.
fn upsert_note(dir: &Path, title: &str, entry: &str, today: &str, source: &str) -> bool {
    let (title, entry) = (title.trim(), entry.trim());
    if title.is_empty() || entry.is_empty() {
        return false;
    }
    let path = dir.join(format!("{}.md", slugify(title)));
    let section = format!("\n## {today}\n{entry} (from [[{source}]])\n");
    let text = match std::fs::read_to_string(&path) {
        Ok(existing) if existing.contains(&format!("## {today}\n{entry}")) => return false,
        Ok(existing) => {
            let sep = if existing.ends_with('\n') { "" } else { "\n" };
            format!("{existing}{sep}{section}")
        }
        Err(_) => format!("---\ntitle: {title}\ncreated: {today}\n---\n\n# {title}\n{section}"),
    };
    std::fs::create_dir_all(dir).is_ok() && std::fs::write(&path, text).is_ok()
}

fn curate_knowledge(vault: &Path, items: &Value, today: &str, source: &str) -> usize {
    let mut written = 0;
    for (key, dir) in [("new_concepts", "concepts"), ("new_research", "research")] {
        for item in items[key].as_array().into_iter().flatten() {
            let (Some(title), Some(note)) = (item["title"].as_str(), item["note"].as_str()) else {
                continue;
            };
            if upsert_note(&vault.join(dir), title, note, today, source) {
                written += 1;
            }
        }
    }
    written
}

// The model's JSON, tolerating code fences or a remark around it.
fn parse_json(text: &str) -> Option<Value> {
    let text = text.trim();
    let text = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .map(|t| t.trim_end().trim_end_matches("```"))
        .unwrap_or(text)
        .trim();
    if let Ok(value) = serde_json::from_str(text) {
        return Some(value);
    }
    let start = text.find(['{', '['])?;
    serde_json::Deserializer::from_str(&text[start..])
        .into_iter::<Value>()
        .next()?
        .ok()
}

fn reflect_day(vault: &Path, day: &str) -> Result<Value, String> {
    let Ok(log) = std::fs::read_to_string(vault.join("daily").join(format!("{day}.md"))) else {
        return Ok(json!({}));
    };
    let memory = std::fs::read_to_string(vault.join("MEMORY.md")).unwrap_or_default();
    let titles = |dir: &str| {
        let list = existing_titles(&vault.join(dir));
        if list.is_empty() {
            "(none yet)".to_string()
        } else {
            list.join(", ")
        }
    };
    let audit =
        std::fs::read_to_string(crate::data_dir().join("voice_audit.jsonl")).unwrap_or_default();
    let signals = gather_signals(&audit, day);
    let signals = if signals.is_empty() {
        String::new()
    } else {
        format!("RAW SIGNALS (from the audit log):\n\n{signals}\n\n---\n\n")
    };
    let prompt = format!(
        "DAILY LOG ({day}.md):\n\n{log}\n\n---\n\n{signals}CURRENT MEMORY.md:\n\n{}\n\n---\n\n\
         EXISTING CONCEPT NOTE TITLES: {}\nEXISTING RESEARCH NOTE TITLES: {}\n\nReturn JSON per the schema.",
        context::trim_memory(&memory, PROMPT_MEMORY_CHARS),
        titles("concepts"),
        titles("research"),
    );
    let answer = crate::brain::one_shot(SYSTEM, &prompt, "haiku").map_err(|e| e.to_string())?;
    parse_json(&answer)
        .filter(Value::is_object)
        .ok_or_else(|| format!("reflection for {day} returned no JSON"))
}

fn write_status(clock: &Local, last: Option<&str>, error: Option<&str>) {
    let status = json!({
        "last_reflected_date": last,
        "last_run": clock.stamp(clock.utc),
        "ok": error.is_none(),
        "error": error,
    });
    let path = status_path();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, status.to_string()).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

// The heartbeat's memory_reflect task; a no-op once today's reflection is done.
pub fn run(conf: &Value) -> Result<(), String> {
    let vault = config::vault_dir(conf).ok_or("no vault configured")?;
    let clock = Local::now();
    if clock.minutes_of_day() < RUN_AFTER_MINUTE {
        return Ok(());
    }
    let today = clock.today();
    let yesterday = add_days(&today, -1).ok_or("bad date")?;
    // While Python's vesper-reflect task still runs, never redo a day it already did.
    let python = PathBuf::from(crate::PYTHON_VESPER).join(".claude/data/state/reflect_status.json");
    let last = [read_last(&status_path()), read_last(&python)]
        .into_iter()
        .flatten()
        .max();
    let days = pending_days(last.as_deref(), &yesterday);
    if days.is_empty() {
        return Ok(());
    }
    let mut done = last;
    for day in &days {
        match reflect_day(&vault, day) {
            Ok(items) => {
                append_to_memory(&vault.join("MEMORY.md"), &items, day);
                curate_knowledge(&vault, &items, &today, day);
                done = Some(day.clone());
            }
            Err(e) => {
                write_status(&clock, done.as_deref(), Some(&e));
                return Err(e);
            }
        }
    }
    archive_old_memory(
        &vault.join("MEMORY.md"),
        &vault.join("MEMORY-archive.md"),
        &today,
    );
    write_status(&clock, done.as_deref(), None);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_up_at_most_a_week() {
        assert_eq!(pending_days(None, "2026-12-02"), vec!["2026-12-02"]);
        assert_eq!(
            pending_days(Some("2026-12-02"), "2026-12-02"),
            Vec::<String>::new()
        );
        assert_eq!(
            pending_days(Some("2026-11-30"), "2026-12-02"),
            vec!["2026-12-01", "2026-12-02"]
        );
        let long = pending_days(Some("2026-11-01"), "2026-12-02");
        assert_eq!(long.len(), 7);
        assert_eq!(long.last().unwrap(), "2026-12-02");
    }

    #[test]
    fn bullets_land_in_their_section_once() {
        let md = "# Memory\n\n## Decisions\n- old one\n\n## Lessons\n- Use Rust.\n";
        let items = vec!["Ship the agent".to_string(), "use rust".to_string()];
        let (out, n) =
            insert_into_section(md, "Decisions", &items, "2026-12-02", Some("2026-12-02"));
        assert_eq!(n, 1);
        assert_eq!(
            out,
            "# Memory\n\n## Decisions\n- old one\n- 2026-12-02 — Ship the agent ([[2026-12-02]])\n\n## Lessons\n- Use Rust.\n"
        );
        let (again, n) = insert_into_section(&out, "Decisions", &items, "2026-12-03", None);
        assert_eq!((again, n), (out.clone(), 0));
        assert_eq!(insert_into_section(md, "Missing", &items, "d", None).1, 0);
    }

    #[test]
    fn json_is_found_around_fences_and_remarks() {
        assert_eq!(
            parse_json("```json\n{\"a\": 1}\n```"),
            Some(json!({"a": 1}))
        );
        assert_eq!(
            parse_json("Here: {\"a\": 1} That's it."),
            Some(json!({"a": 1}))
        );
        assert_eq!(parse_json("nothing"), None);
    }

    #[test]
    fn signals_summarise_the_day_only() {
        let audit = [
            r#"{"ts":"2026-12-02T10:00:00Z","role":"outcome","content":"notice read after 5m"}"#,
            r#"{"ts":"2026-12-02T11:00:00Z","role":"tool","tool":"log_expense","outcome":"timeout"}"#,
            r#"{"ts":"2026-12-02T12:00:00Z","role":"tool","tool":"log_expense","outcome":"timeout"}"#,
            r#"{"ts":"2026-12-03T10:00:00Z","role":"outcome","content":"other day"}"#,
        ]
        .join("\n");
        let s = gather_signals(&audit, "2026-12-02");
        assert!(s.contains("- notice read after 5m"));
        assert!(s.contains("- log_expense timeout x2"));
        assert!(!s.contains("other day"));
    }

    #[test]
    fn knowledge_notes_are_created_then_appended() {
        let dir = std::env::temp_dir().join(format!("vesper-reflect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(upsert_note(
            &dir,
            "Borrow Checker!",
            "Owns data.",
            "2026-12-03",
            "2026-12-02"
        ));
        assert!(!upsert_note(
            &dir,
            "Borrow Checker!",
            "Owns data.",
            "2026-12-03",
            "2026-12-02"
        ));
        assert!(upsert_note(
            &dir,
            "borrow checker",
            "Lifetimes too.",
            "2026-12-04",
            "2026-12-03"
        ));
        let text = std::fs::read_to_string(dir.join("borrow-checker.md")).unwrap();
        assert!(text.starts_with("---\ntitle: Borrow Checker!\ncreated: 2026-12-03\n---"));
        assert!(text.contains("## 2026-12-04\nLifetimes too. (from [[2026-12-03]])"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oldest_bullets_move_to_the_archive() {
        let dir = std::env::temp_dir().join(format!("vesper-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (memory, archive) = (dir.join("MEMORY.md"), dir.join("MEMORY-archive.md"));
        let mut text = "# Memory\n\n## Decisions\n".to_string();
        for day in 1..=28 {
            text.push_str(&format!("- 2026-11-{day:02} — {}\n", "x".repeat(480)));
        }
        std::fs::write(&memory, &text).unwrap();
        let moved = archive_old_memory(&memory, &archive, "2026-12-03");
        assert!(moved > 0);
        let kept = std::fs::read_to_string(&memory).unwrap();
        assert!(kept.chars().count() <= MEMORY_TARGET_CHARS);
        assert!(kept.contains("2026-11-28") && !kept.contains("2026-11-01"));
        assert!(
            std::fs::read_to_string(&archive)
                .unwrap()
                .contains("- 2026-11-01")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
