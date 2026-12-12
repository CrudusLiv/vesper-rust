use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

// Python's tools/filesearch.py limits.
const MAX_FILE_BYTES: u64 = 2_000_000;
const MAX_OUTPUT_CHARS: usize = 6000;
pub const MAX_RESULTS: usize = 50;
const LINE_CLIP: usize = 200;
const SEARCH_BUDGET: Duration = Duration::from_secs(20);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn find_files(conf: &Value, name_glob: &str, limit: usize) -> String {
    let roots = roots(conf);
    if roots.is_empty() {
        return "no search roots configured or none exist".into();
    }
    let deny = denylist(conf);
    let limit = limit.clamp(1, MAX_RESULTS);
    let mut hits = Vec::new();
    walk(&roots, &deny, &mut |path, name| {
        if glob_match(name_glob, name) {
            hits.push(path.display().to_string());
        }
        hits.len() < limit
    });
    if hits.is_empty() {
        format!("no files matching {name_glob:?}")
    } else {
        hits.join("\n")
    }
}

pub fn search_files(conf: &Value, query: &str, path_glob: &str, limit: usize) -> String {
    let roots = roots(conf);
    if roots.is_empty() {
        return "no search roots configured or none exist".into();
    }
    let deny = denylist(conf);
    let limit = limit.clamp(1, MAX_RESULTS);
    let lines = rg_search(&roots, &deny, query, path_glob, limit)
        .unwrap_or_else(|| scan_search(&roots, &deny, query, path_glob, limit));
    if lines.is_empty() {
        return format!("no matches for {query:?}");
    }
    let text = lines.join("\n");
    if text.chars().count() <= MAX_OUTPUT_CHARS {
        text
    } else {
        let cut: String = text.chars().take(MAX_OUTPUT_CHARS).collect();
        format!("{}\n… (truncated)", cut.trim_end())
    }
}

// ripgrep when it's installed: far faster across big trees like D:\GitHub.
fn rg_search(
    roots: &[PathBuf],
    deny: &[String],
    query: &str,
    path_glob: &str,
    limit: usize,
) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for root in roots {
        let output = Command::new("rg")
            .args([
                "--line-number",
                "--no-heading",
                "--color=never",
                "--max-filesize",
            ])
            .arg(MAX_FILE_BYTES.to_string())
            .args(["--glob", path_glob, "--fixed-strings", "-e", query, "."])
            .current_dir(root)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        for raw in String::from_utf8_lossy(&output.stdout).lines() {
            let mut parts = raw.splitn(3, ':');
            let (Some(rel), Some(line), Some(text)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let rel = Path::new(rel.trim_start_matches(".\\").trim_start_matches("./"));
            if denied(rel, deny) {
                continue;
            }
            out.push(format_hit(&root.join(rel), line, text));
            if out.len() >= limit {
                return Some(out);
            }
        }
    }
    Some(out)
}

fn scan_search(
    roots: &[PathBuf],
    deny: &[String],
    query: &str,
    path_glob: &str,
    limit: usize,
) -> Vec<String> {
    let started = Instant::now();
    let mut out = Vec::new();
    walk(roots, deny, &mut |path, name| {
        let small = path.metadata().is_ok_and(|m| m.len() <= MAX_FILE_BYTES);
        if small
            && glob_match(path_glob, name)
            && let Ok(bytes) = std::fs::read(path)
        {
            for (n, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
                if line.contains(query) {
                    out.push(format_hit(path, &(n + 1).to_string(), line));
                    if out.len() >= limit {
                        return false;
                    }
                }
            }
        }
        started.elapsed() < SEARCH_BUDGET
    });
    out
}

// Best folder or file for a spoken name, breadth-first so the shallowest hit wins: an exact name
// beats a name that merely contains it. Used by open_path; ponytail: depth 5 and 3s cap, bump
// them if deep trees go unfound.
pub fn find_path(conf: &Value, name: &str) -> Option<PathBuf> {
    let needle = name.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let deny = denylist(conf);
    let started = Instant::now();
    let mut partial: Option<PathBuf> = None;
    let mut level: Vec<PathBuf> = roots(conf);
    for _ in 0..5 {
        let mut next = Vec::new();
        for dir in &level {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let file = entry.file_name().to_string_lossy().to_lowercase();
                if file.starts_with('.')
                    || denied(Path::new(&file), &deny)
                    || crate::safety::is_secret(&path)
                {
                    continue;
                }
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if file == needle || stem == needle {
                    return Some(path);
                }
                if partial.is_none() && file.contains(&needle) {
                    partial = Some(path.clone());
                }
                if path.is_dir() {
                    next.push(path);
                }
            }
            if started.elapsed() > Duration::from_secs(3) {
                return partial;
            }
        }
        level = next;
    }
    partial
}

fn format_hit(path: &Path, line: &str, text: &str) -> String {
    let text: String = text.trim().chars().take(LINE_CLIP).collect();
    format!("{}:{line}: {text}", path.display())
}

fn roots(conf: &Value) -> Vec<PathBuf> {
    let configured: Vec<PathBuf> = conf["filesearch_roots"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| p.as_str().map(PathBuf::from))
                .collect()
        })
        .unwrap_or_default();
    let raw = if configured.is_empty() {
        let home = PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default());
        vec![
            home.join("Desktop"),
            home.join("Documents"),
            home.join("Downloads"),
            PathBuf::from("D:/GitHub"),
            PathBuf::from("D:/University"),
        ]
    } else {
        configured
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for path in raw.into_iter().filter(|p| p.is_dir()) {
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

// Credentials the brain must never read, on top of the user's configurable denylist.
const ALWAYS_DENIED: &[&str] = &["google_token*", ".claude", "*.json.tmp", ".env", ".ssh"];

fn denylist(conf: &Value) -> Vec<String> {
    let user: Vec<String> = conf["filesearch_denylist"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| p.as_str().map(str::to_lowercase))
                .collect()
        })
        .unwrap_or_default();
    user.into_iter()
        .chain(ALWAYS_DENIED.iter().map(|d| d.to_string()))
        .collect()
}

// True if the file name or any path segment (relative to its root) matches a denylist glob.
fn denied(rel: &Path, deny: &[String]) -> bool {
    rel.components().any(|c| {
        let segment = c.as_os_str().to_string_lossy();
        deny.iter().any(|pattern| glob_match(pattern, &segment))
    })
}

// Calls `visit(path, file_name)` for every allowed file; stops when it returns false.
fn walk(roots: &[PathBuf], deny: &[String], visit: &mut dyn FnMut(&Path, &str) -> bool) {
    for root in roots {
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let rel = path.strip_prefix(root).unwrap_or(&path);
                if denied(rel, deny) || crate::safety::is_secret(&path) {
                    continue;
                }
                let hidden = entry.file_name().to_string_lossy().starts_with('.');
                match entry.file_type() {
                    Ok(t) if t.is_dir() && !hidden => stack.push(path),
                    Ok(t) if t.is_file() => {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if !visit(&path, &name) {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

// Case-insensitive fnmatch with `*` and `?`, enough for "*.pdf" / "resume*" style globs.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while ni < n.len() {
        match p.get(pi) {
            Some('*') => {
                backtrack = Some((pi, ni));
                pi += 1;
            }
            Some(&c) if c == '?' || c == n[ni] => {
                pi += 1;
                ni += 1;
            }
            _ => match backtrack {
                Some((star, matched)) => {
                    pi = star + 1;
                    ni = matched + 1;
                    backtrack = Some((star, matched + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn glob_match_handles_star_and_question() {
        assert!(glob_match("*.pdf", "Resume.PDF"));
        assert!(glob_match("resume*", "resume_final.docx"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("*.pdf", "notes.txt"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("*.key", "server.key"));
    }

    #[test]
    fn find_path_prefers_exact_names_and_skips_secrets() {
        let root = std::env::temp_dir().join(format!("vesper-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work/vesper-rust")).unwrap();
        std::fs::create_dir_all(root.join("vesper-rust-old")).unwrap();
        std::fs::write(root.join("Resume.pdf"), "x").unwrap();
        std::fs::write(root.join(".env"), "x").unwrap();
        let conf = json!({"filesearch_roots": [root]});
        assert_eq!(
            find_path(&conf, "vesper-rust"),
            Some(root.join("work/vesper-rust"))
        );
        assert_eq!(find_path(&conf, "resume"), Some(root.join("Resume.pdf")));
        assert_eq!(find_path(&conf, ".env"), None);
        assert_eq!(find_path(&conf, "nope"), None);
    }

    #[test]
    fn find_and_search_respect_roots_and_denylist() {
        let root = std::env::temp_dir().join(format!("vesper-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::create_dir_all(root.join(".ssh")).unwrap();
        std::fs::write(root.join("a.pdf"), "pdf").unwrap();
        std::fs::write(root.join("notes/b.txt"), "first\nhello world\n").unwrap();
        std::fs::write(root.join(".env"), "hello secret").unwrap();
        std::fs::write(root.join(".ssh/id"), "hello key").unwrap();
        std::fs::create_dir_all(root.join(".claude/data")).unwrap();
        std::fs::write(
            root.join(".claude/data/google_token.json"),
            "hello refresh_token",
        )
        .unwrap();
        std::fs::write(root.join("google_token_jobs.json"), "hello refresh_token").unwrap();
        // The user's denylist omits secrets; the built-in ones still apply.
        let conf = json!({"filesearch_roots": [root], "filesearch_denylist": [".env", ".ssh"]});
        assert!(find_files(&conf, "google_token*", 10).starts_with("no files matching"));
        assert!(search_files(&conf, "refresh_token", "*", 10).starts_with("no matches"));

        assert_eq!(
            find_files(&conf, "*.pdf", 10),
            root.join("a.pdf").display().to_string()
        );
        assert!(find_files(&conf, ".env", 10).starts_with("no files matching"));
        let scanned = scan_search(&roots(&conf), &denylist(&conf), "hello", "*", 10);
        assert_eq!(
            scanned,
            vec![format!(
                "{}:2: hello world",
                root.join("notes").join("b.txt").display()
            )]
        );
        assert!(search_files(&conf, "hello", "*", 10).contains("hello world"));
        assert!(!search_files(&conf, "hello", "*", 10).contains("secret"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
