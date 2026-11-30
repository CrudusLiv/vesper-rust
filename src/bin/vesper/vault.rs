use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use crate::context::is_date;

// Python's vault/paths.py: restores go through undo, finance through its own tool.
const FORBIDDEN_TOP: &[&str] = &["_trash", "finance"];

// ponytail: Python's actions.py also records an undo log (transactions); Rust writes skip it,
// so Python's undo can't reverse them. Add a shared transactions writer if undo matters.
pub fn validate(vault: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Err("path must be a non-empty string".into());
    }
    if rel.starts_with(['/', '\\']) || rel.as_bytes().get(1) == Some(&b':') {
        return Err(format!("path must be relative, got {rel:?}"));
    }
    let path = Path::new(rel);
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(format!("path must not contain '..', got {rel:?}"));
    }
    // "./finance" and "finance." (Windows drops trailing dots and spaces) are still finance/.
    let top = path
        .components()
        .find(|c| *c != Component::CurDir)
        .map(|c| {
            c.as_os_str()
                .to_string_lossy()
                .trim_end_matches(['.', ' '])
                .to_lowercase()
        });
    if let Some(top) = top
        && FORBIDDEN_TOP.contains(&top.as_str())
    {
        return Err(format!("path under {top}/ is off-limits, got {rel:?}"));
    }
    Ok(vault.join(path))
}

pub fn read_note(vault: &Path, rel: &str) -> String {
    let path = Path::new(rel);
    // On Windows "/x" isn't absolute, but joining it lands at the vault drive's root.
    let escapes = path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    });
    if escapes || rel.starts_with(['/', '\\']) {
        return format!("Error: {rel:?} is outside the vault.");
    }
    std::fs::read_to_string(vault.join(path)).unwrap_or_else(|_| format!("File not found: {rel}"))
}

pub fn append_note(vault: &Path, rel: &str, text: &str) -> String {
    let result = validate(vault, rel).and_then(|target| {
        if !target.is_file() {
            return Err(format!("file not found: {rel}"));
        }
        let mut file = OpenOptions::new()
            .append(true)
            .open(&target)
            .map_err(|e| e.to_string())?;
        file.write_all(text.as_bytes()).map_err(|e| e.to_string())
    });
    match result {
        Ok(()) => format!("Appended {} chars to {rel}.", text.chars().count()),
        Err(e) => format!("Error: {e}"),
    }
}

pub fn create_note(vault: &Path, rel: &str, text: &str) -> String {
    let result = validate(vault, rel).and_then(|target| {
        if target.exists() {
            return Err(format!("{rel} already exists"));
        }
        write_creating_dirs(&target, text)
    });
    match result {
        Ok(()) => format!("Created {rel} ({} bytes).", text.len()),
        Err(e) => format!("Error: {e}"),
    }
}

// drafts/active/ and scratch/ are Vesper's own staging areas: plain overwrite, no undo trail.
pub fn write_workspace(vault: &Path, rel: &str, text: &str) -> String {
    match validate(vault, rel).and_then(|target| write_creating_dirs(&target, text)) {
        Ok(()) => format!("Wrote {} bytes to {rel}.", text.len()),
        Err(e) => format!("Error: {e}"),
    }
}

fn write_creating_dirs(target: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(target, text).map_err(|e| e.to_string())
}

pub fn complete_deadline(vault: &Path, query: &str, today: &str) -> String {
    let path = vault.join("DEADLINES.md");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return "No DEADLINES.md in the vault.".into();
    };
    match complete(&text, query, today) {
        (_, None) => format!("No active deadline matches {query:?}."),
        (new_text, Some(row)) => match std::fs::write(&path, new_text) {
            Ok(()) => format!(
                "Done: {} — moved to Done.",
                row.trim_start_matches(['-', ' '])
            ),
            Err(e) => format!("Error: {e}"),
        },
    }
}

// Moves the first "## Active" row matching `query` (punctuation-insensitive) to "## Done",
// stamped "✓ done <today>". Same rules as Python's deadlines.complete().
pub fn complete(md: &str, query: &str, today: &str) -> (String, Option<String>) {
    let (lo, hi) = active_bounds(md);
    let query = norm(query);
    for line in md[lo..hi].lines() {
        let row = line.trim();
        if is_deadline_row(row) && norm(row).contains(&query) {
            let section = md[lo..hi].replacen(&format!("{line}\n"), "", 1);
            let without = format!("{}{section}{}", &md[..lo], &md[hi..]);
            let stamped = format!("{row} ✓ done {today}");
            return (
                insert_into_section(&without, "## Done", &stamped),
                Some(row.to_string()),
            );
        }
    }
    (md.to_string(), None)
}

fn active_bounds(md: &str) -> (usize, usize) {
    let Some(idx) = md.find("## Active") else {
        return (0, 0);
    };
    let start = idx + "## Active".len();
    let end = md[start..].find("\n## ").map_or(md.len(), |i| start + i);
    (start, end)
}

fn insert_into_section(md: &str, heading: &str, row: &str) -> String {
    let Some(idx) = md.find(heading) else {
        return format!("{}\n\n{heading}\n\n{row}\n", md.trim_end_matches('\n'));
    };
    let next = md[idx + heading.len()..]
        .find("\n## ")
        .map(|i| idx + heading.len() + i);
    let (head, tail) = next.map_or((md, ""), |n| (&md[..n], &md[n..]));
    format!("{}\n{row}\n{tail}", head.trim_end_matches('\n'))
}

// "- [nogcal:] YYYY-MM-DD — title [✓ done YYYY-MM-DD]"
pub fn is_deadline_row(row: &str) -> bool {
    let Some(rest) = row.strip_prefix('-') else {
        return false;
    };
    let rest = rest.trim_start();
    let rest = rest.strip_prefix("nogcal:").map_or(rest, str::trim_start);
    rest.get(..10).is_some_and(is_date) && rest[10..].trim_start().starts_with('—')
}

pub fn norm(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_vault(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vesper-vault-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validate_keeps_writes_inside_the_vault() {
        let v = Path::new("C:/vault");
        assert!(validate(v, "notes/a.md").is_ok());
        assert!(validate(v, "").is_err());
        assert!(validate(v, "/etc/x").is_err());
        assert!(validate(v, "C:/x.md").is_err());
        assert!(validate(v, "notes/../../x.md").is_err());
        assert!(validate(v, "Finance/2026-11.md").is_err());
        assert!(validate(v, "_trash/old.md").is_err());
        assert!(validate(v, "./finance/x.md").is_err());
        assert!(validate(v, "finance./x.md").is_err());
        assert!(validate(v, "\\Windows\\x.md").is_err());
    }

    #[test]
    fn notes_create_append_read_and_workspace_overwrite() {
        let v = temp_vault("notes");
        assert_eq!(
            create_note(&v, "ideas/a.md", "one"),
            "Created ideas/a.md (3 bytes)."
        );
        assert!(create_note(&v, "ideas/a.md", "again").starts_with("Error: "));
        assert_eq!(
            append_note(&v, "ideas/a.md", " two"),
            "Appended 4 chars to ideas/a.md."
        );
        assert!(append_note(&v, "missing.md", "x").starts_with("Error: "));
        assert_eq!(read_note(&v, "ideas/a.md"), "one two");
        assert_eq!(read_note(&v, "nope.md"), "File not found: nope.md");
        assert!(read_note(&v, "../secret.md").contains("outside the vault"));
        assert!(read_note(&v, "/Windows/win.ini").contains("outside the vault"));
        assert!(read_note(&v, "\\Windows\\win.ini").contains("outside the vault"));
        assert!(read_note(&v, "C:/Windows/win.ini").contains("outside the vault"));
        assert_eq!(
            write_workspace(&v, "drafts/active/x.md", "v1"),
            "Wrote 2 bytes to drafts/active/x.md."
        );
        write_workspace(&v, "drafts/active/x.md", "v2");
        assert_eq!(read_note(&v, "drafts/active/x.md"), "v2");
        std::fs::remove_dir_all(&v).unwrap();
    }

    #[test]
    fn complete_moves_matching_active_row_to_done() {
        let md = "# Deadlines\n\n## Active\n- 2026-12-01 — MPU: Reflection submission\n- nogcal: 2026-12-05 — Lab 3\n\n## Done\n- 2026-11-01 — Old ✓ done 2026-11-01\n";
        let (out, row) = complete(md, "mpu reflection", "2026-11-30");
        assert_eq!(
            row.as_deref(),
            Some("- 2026-12-01 — MPU: Reflection submission")
        );
        assert_eq!(
            out,
            "# Deadlines\n\n## Active\n- nogcal: 2026-12-05 — Lab 3\n\n## Done\n- 2026-11-01 — Old ✓ done 2026-11-01\n- 2026-12-01 — MPU: Reflection submission ✓ done 2026-11-30\n"
        );
        assert_eq!(
            complete(md, "nothing like it", "2026-11-30"),
            (md.to_string(), None)
        );
    }
}
