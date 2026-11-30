use std::path::Path;

// Python Vesper's memory.py budgets.
const MEMORY_BUDGET_CHARS: usize = 9000;
const RECENT_DAYS: usize = 2;
const RECENT_DAY_CHARS: usize = 2500;

pub fn load(vault: &Path) -> String {
    let mut parts: Vec<String> = ["USER.md", "MEMORY.md", "ABOUT.md"]
        .iter()
        .filter_map(|name| {
            let text = std::fs::read_to_string(vault.join(name)).ok()?;
            let text = text.trim();
            let text = if *name == "MEMORY.md" {
                trim_memory(text, MEMORY_BUDGET_CHARS)
            } else {
                text.to_string()
            };
            (!text.is_empty()).then_some(text)
        })
        .collect();
    let recent = recent_daily(&vault.join("daily"), RECENT_DAYS, RECENT_DAY_CHARS);
    if !recent.is_empty() {
        parts.push(format!(
            "## Recent days (your own log, newest first)\n\n{recent}"
        ));
    }
    parts.join("\n\n---\n\n")
}

// Bullets are appended chronologically, so the oldest go first. Headings and prose stay.
pub fn trim_memory(text: &str, max_chars: usize) -> String {
    let mut size = text.chars().count();
    if size <= max_chars {
        return text.to_string();
    }
    let note_room = 80;
    let mut dropped = 0;
    let kept: Vec<&str> = text
        .split('\n')
        .filter(|line| {
            if size > max_chars - note_room && line.starts_with("- ") {
                size -= line.chars().count() + 1;
                dropped += 1;
                false
            } else {
                true
            }
        })
        .collect();
    format!(
        "{}\n\n[{dropped} older entries omitted -- search the vault for them]",
        kept.join("\n")
    )
}

// The end of a day is what matters tomorrow, so long notes keep their tail.
pub fn recent_daily(daily_dir: &Path, n: usize, max_chars_each: usize) -> String {
    let Ok(entries) = std::fs::read_dir(daily_dir) else {
        return String::new();
    };
    let mut days: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_day_file)
        })
        .collect();
    days.sort();
    days.iter()
        .rev()
        .take(n)
        .filter_map(|path| {
            let body = strip_timeline(&std::fs::read_to_string(path).ok()?);
            let body = strip_day_heading(body.trim()).trim().to_string();
            if body.is_empty() {
                return None;
            }
            let len = body.chars().count();
            let body = if len > max_chars_each {
                let tail: String = body.chars().skip(len - max_chars_each).collect();
                format!("[earlier part omitted]\n{tail}")
            } else {
                body
            };
            let stem = path.file_stem()?.to_string_lossy();
            Some(format!("### {stem}\n\n{body}"))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn is_day_file(name: &str) -> bool {
    name.len() == 13 && name.ends_with(".md") && is_date(&name[..10])
}

pub fn is_date(s: &str) -> bool {
    s.len() == 10
        && s.char_indices().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == '-'
            } else {
                c.is_ascii_digit()
            }
        })
}

fn strip_day_heading(body: &str) -> &str {
    match body.strip_prefix("# ") {
        Some(rest) if rest.get(..10).is_some_and(is_date) => &rest[10..],
        _ => body,
    }
}

fn strip_timeline(text: &str) -> String {
    const BEGIN: &str = "<!-- timeline:begin -->";
    const END: &str = "<!-- timeline:end -->";
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(BEGIN) {
        let Some(end) = rest[start..].find(END).map(|i| start + i + END.len()) else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = rest[end..].strip_prefix('\n').unwrap_or(&rest[end..]);
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_memory_drops_oldest_bullets_first() {
        let bullet = |k: u32| format!("- k{k}: {}", "x".repeat(44));
        let text = format!(
            "# Memory\n{}\n{}\n{}\n{}",
            bullet(1),
            bullet(2),
            bullet(3),
            bullet(4)
        );
        assert_eq!(trim_memory(&text, 1000), text);
        let trimmed = trim_memory(&text, 200);
        assert!(!trimmed.contains("k1") && !trimmed.contains("k2"));
        assert!(trimmed.starts_with("# Memory\n- k3"));
        assert!(trimmed.ends_with("\n\n[2 older entries omitted -- search the vault for them]"));
    }

    #[test]
    fn recent_daily_takes_newest_notes_tail_first() {
        let dir = std::env::temp_dir().join(format!("vesper-daily-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("2026-11-28.md"), "# 2026-11-28\nold day").unwrap();
        std::fs::write(
            dir.join("2026-11-29.md"),
            "# 2026-11-29\n<!-- timeline:begin -->noise<!-- timeline:end -->\nyesterday",
        )
        .unwrap();
        std::fs::write(dir.join("2026-11-30.md"), "# 2026-11-30\ntoday stuff long").unwrap();
        std::fs::write(dir.join("notes.md"), "not a day").unwrap();
        assert_eq!(
            recent_daily(&dir, 2, 10),
            "### 2026-11-30\n\n[earlier part omitted]\nstuff long\n\n### 2026-11-29\n\nyesterday"
        );
        assert_eq!(recent_daily(&dir.join("missing"), 2, 10), "");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
