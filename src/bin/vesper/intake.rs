use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::{clock, config};

// Port of Python Vesper's voice/university_intake.py: walks the coursework folder (read-only)
// into <vault>/coursework/ as linked notes. Same manifest file, so either app can resume.

#[derive(Clone)]
pub struct Parsed {
    category: &'static str,
    program: String,
    semester: u32,
    course: String,
    subpath: String,
    source: PathBuf,
}

pub fn parse_path(path: &Path, root: &Path) -> Option<Parsed> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let kind_ix = parts.iter().position(|s| {
        matches!(
            s.to_lowercase().as_str(),
            "uni assignments" | "uni tutorial"
        )
    })?;
    if parts.len() < kind_ix + 5 {
        return None;
    }
    let category = if parts[kind_ix].eq_ignore_ascii_case("uni assignments") {
        "assignment"
    } else {
        "tutorial"
    };
    let program = parts[kind_ix + 1].clone();
    if !matches!(program.to_lowercase().as_str(), "degree" | "diploma") {
        return None;
    }
    let sem = parts[kind_ix + 2].to_lowercase();
    let semester = sem
        .strip_prefix("sem ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let subpath = parts[kind_ix + 4..].join("/");
    Some(Parsed {
        category,
        program,
        semester,
        course: parts[kind_ix + 3].clone(),
        subpath,
        source: path.to_path_buf(),
    })
}

fn is_denied(path: &Path, deny: &[String], allow: &[String]) -> bool {
    let segment_denied = path
        .components()
        .any(|c| deny.contains(&c.as_os_str().to_string_lossy().to_lowercase()));
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    segment_denied || !allow.contains(&ext)
}

// Text inside the given XML element (w:t for Word, a:t for PowerPoint), one line per paragraph.
fn xml_text(xml: &str, text_tag: &str, paragraph_tag: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    let open = format!("<{text_tag}");
    let close = format!("</{text_tag}>");
    let para_end = format!("</{paragraph_tag}>");
    while let Some(i) = rest.find('<') {
        rest = &rest[i..];
        if rest.starts_with(&para_end) {
            out.push('\n');
            rest = &rest[para_end.len()..];
        } else if rest.starts_with(&open) && rest[open.len()..].starts_with(['>', ' ']) {
            let Some(gt) = rest.find('>') else { break };
            let Some(end) = rest.find(&close) else { break };
            out.push_str(&unescape(&rest[gt + 1..end]));
            rest = &rest[end + close.len()..];
        } else {
            rest = &rest[1..];
        }
    }
    out
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn zip_entries(path: &Path, wanted: impl Fn(&str) -> bool) -> Result<Vec<String>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut names: Vec<String> = archive
        .file_names()
        .filter_map(Result::ok)
        .filter(|n| wanted(n))
        .map(|n| n.into_owned())
        .collect();
    // slide10 must follow slide9, not slide1.
    names.sort_by_key(|n| (n.len(), n.clone()));
    names
        .into_iter()
        .map(|name| {
            let mut xml = String::new();
            archive
                .by_name(&name)
                .map_err(|e| e.to_string())?
                .read_to_string(&mut xml)
                .map_err(|e| e.to_string())?;
            Ok(xml)
        })
        .collect()
}

// (text, error) — an unreadable file still gets a placeholder note, like Python.
pub fn extract_text(path: &Path) -> (String, Option<String>) {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let result = match ext.as_str() {
        "txt" | "md" => std::fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|e| e.to_string()),
        "pdf" => pdf_extract::extract_text(path).map_err(|e| e.to_string()),
        "docx" => zip_entries(path, |n| n == "word/document.xml")
            .map(|xml| xml.iter().map(|x| xml_text(x, "w:t", "w:p")).collect()),
        "pptx" => zip_entries(path, |n| {
            n.starts_with("ppt/slides/slide") && n.ends_with(".xml")
        })
        .map(|xml| {
            xml.iter()
                .map(|x| xml_text(x, "a:t", "a:p"))
                .collect::<Vec<_>>()
                .join("\n")
        }),
        _ => return (String::new(), None),
    };
    match result {
        Ok(text) => (text.trim().to_string(), None),
        Err(e) => (String::new(), Some(e)),
    }
}

pub fn slugify(subpath: &str) -> String {
    let stem = subpath.rsplit_once('.').map_or(subpath, |(s, _)| s);
    let ascii: String = stem
        .nfkd()
        .filter(char::is_ascii)
        .collect::<String>()
        .to_lowercase();
    let dashed: String = ascii
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    dashed
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn file_stem(subpath: &str) -> &str {
    let name = subpath.rsplit('/').next().unwrap_or(subpath);
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

fn summarise(text: &str, p: &Parsed) -> String {
    let words: Vec<&str> = text.split_whitespace().take(60).collect();
    if !words.is_empty() {
        return words.join(" ");
    }
    let file = p.subpath.rsplit('/').next().unwrap_or(&p.subpath);
    format!(
        "{} for {} ({} Sem {}). Source file: {file}. No extractable text.",
        capitalized(p.category),
        p.course,
        p.program,
        p.semester
    )
}

pub fn note_for(
    p: &Parsed,
    text: &str,
    truncated: bool,
    mode: &str,
    today: &str,
) -> (String, String) {
    let course = p.course.to_lowercase();
    if mode == "rollup" {
        let md = format!(
            "## {today} — {}\n\n{}\n\n{text}\n",
            p.subpath,
            summarise(text, p)
        );
        return (format!("coursework/{course}.md"), md);
    }
    let source = p.source.to_string_lossy().replace('\\', "/");
    let front = format!(
        "---\ntype: coursework\ncourse: {}\nprogram: {}\nsemester: {}\ncategory: {}\nsource: {source}\nadded: {today}\ntruncated: {truncated}\n---\n",
        p.course, p.program, p.semester, p.category
    );
    let md = format!(
        "{front}\n# {} — {}: {}\n\n{}\n\n[[{course}]]\n\n---\n\n{text}",
        p.course,
        capitalized(p.category),
        file_stem(&p.subpath),
        summarise(text, p)
    );
    (
        format!("coursework/{course}/{}.md", slugify(&p.subpath)),
        md,
    )
}

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

fn month_number(word: &str) -> Option<u32> {
    MONTHS
        .iter()
        .position(|m| *m == word.to_lowercase())
        .map(|i| i as u32 + 1)
}

fn valid_iso(y: u32, m: u32, d: u32) -> Option<String> {
    let iso = format!("{y:04}-{m:02}-{d:02}");
    // Round-tripping through day arithmetic rejects 2026-02-30 and friends.
    let real = (1..=12).contains(&m)
        && (1..=31).contains(&d)
        && clock::add_days(&iso, 0).as_deref() == Some(iso.as_str());
    real.then_some(iso)
}

// (start, end, ISO date) for date-looking spans: 2026-12-01, 1/12/2026, 1 December 2026, December 1, 2026.
fn date_candidates(text: &str) -> Vec<(usize, usize, String)> {
    let mut tokens: Vec<(usize, &str)> = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        let sep = c.is_whitespace() || c == ',';
        match (sep, start) {
            (true, Some(s)) => {
                tokens.push((s, &text[s..i]));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        tokens.push((s, &text[s..]));
    }
    let trim = |t: &str| t.trim_matches(|c: char| !c.is_alphanumeric()).to_string();
    let mut out = Vec::new();
    for (i, &(begin, tok)) in tokens.iter().enumerate() {
        let clean = tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '/');
        let pieces: Vec<&str> = clean.split(['-', '/']).collect();
        if pieces.len() == 3 {
            let nums: Vec<u32> = pieces.iter().filter_map(|n| n.parse().ok()).collect();
            if nums.len() == 3 {
                let iso = if pieces[0].len() == 4 {
                    valid_iso(nums[0], nums[1], nums[2])
                } else {
                    valid_iso(nums[2], nums[1], nums[0])
                };
                if let Some(iso) = iso {
                    out.push((begin, begin + tok.len(), iso));
                }
            }
            continue;
        }
        let (Some(second), Some(third)) = (tokens.get(i + 1), tokens.get(i + 2)) else {
            continue;
        };
        let end = third.0 + third.1.len();
        let year = trim(third.1).parse::<u32>().ok();
        let iso = match (
            clean.parse::<u32>(),
            month_number(&trim(second.1)),
            month_number(clean),
            trim(second.1).parse::<u32>(),
        ) {
            (Ok(day), Some(month), _, _) => year.and_then(|y| valid_iso(y, month, day)),
            (_, _, Some(month), Ok(day)) => year.and_then(|y| valid_iso(y, month, day)),
            _ => None,
        };
        if let Some(iso) = iso {
            out.push((begin, end, iso));
        }
    }
    out
}

// Up to two upcoming dates near a due/deadline/submit keyword, for assignments only.
pub fn detect_deadlines(text: &str, p: &Parsed, today: &str) -> Vec<(String, String)> {
    if p.category != "assignment" {
        return Vec::new();
    }
    let window: String = text.chars().take(4000).collect();
    let horizon = clock::add_days(today, 180).unwrap_or_default();
    let title = format!("{} — {}", p.course, file_stem(&p.subpath));
    let keyword_near = |start: usize, end: usize| {
        let mut lo = start.saturating_sub(40);
        while !window.is_char_boundary(lo) {
            lo -= 1;
        }
        let mut hi = (end + 40).min(window.len());
        while !window.is_char_boundary(hi) {
            hi += 1;
        }
        let ctx = &window[lo..hi];
        ["due", "deadline", "submission", "submit", "by"]
            .iter()
            .any(|k| crate::heartbeat::word_match(ctx, k))
    };
    let mut seen: Vec<String> = Vec::new();
    for (start, end, iso) in date_candidates(&window) {
        if iso.as_str() < today || iso > horizon || !keyword_near(start, end) || seen.contains(&iso)
        {
            continue;
        }
        seen.push(iso);
        if seen.len() == 2 {
            break;
        }
    }
    seen.into_iter().map(|iso| (iso, title.clone())).collect()
}

struct Outcome {
    added: Vec<String>,
    updated: Vec<String>,
    deadlines: Vec<(String, String)>,
    partial: bool,
}

fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(path),
                Ok(t) if t.is_file() => out.push(path),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

fn strings(conf: &Value, key: &str, default: &[&str]) -> Vec<String> {
    conf[key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_lowercase))
                .collect()
        })
        .unwrap_or_else(|| default.iter().map(|s| s.to_lowercase()).collect())
}

fn claim(note: String, src: &str, claimed: &mut BTreeMap<String, String>) -> String {
    let stem = note.strip_suffix(".md").unwrap_or(&note).to_string();
    let mut candidate = note;
    let mut n = 2;
    loop {
        match claimed.get(&candidate) {
            Some(owner) if owner != src => {
                candidate = format!("{stem}-{n}.md");
                n += 1;
            }
            _ => {
                claimed.insert(candidate.clone(), src.to_string());
                return candidate;
            }
        }
    }
}

fn run_intake(
    root: &Path,
    vault: &Path,
    manifest: &mut Value,
    conf: &Value,
    today: &str,
) -> Outcome {
    let allow = strings(
        conf,
        "university_intake_extensions",
        &[".pdf", ".docx", ".pptx"],
    );
    let deny = strings(
        conf,
        "university_intake_denylist",
        &["Visual Studio", "intern", "Uni General"],
    );
    let mode = conf["university_intake_mode"]
        .as_str()
        .unwrap_or("per-file")
        .to_string();
    let cap = conf["university_intake_max_chars"]
        .as_u64()
        .unwrap_or(20_000) as usize;
    let want_deadlines = conf["university_intake_deadline_detection"]
        .as_bool()
        .unwrap_or(true);
    let max_per_tick = conf["university_intake_max_files_per_tick"]
        .as_u64()
        .unwrap_or(200) as usize;
    let mut out = Outcome {
        added: Vec::new(),
        updated: Vec::new(),
        deadlines: Vec::new(),
        partial: false,
    };

    if manifest["version"].is_null() {
        manifest["version"] = 1.into();
    }
    if !manifest["files"].is_object() {
        manifest["files"] = json!({});
    }
    // note path -> source that owns it, so two sources never overwrite one note.
    let mut claimed: BTreeMap<String, String> = BTreeMap::new();
    if mode != "rollup" {
        for (rel, meta) in manifest["files"].as_object().into_iter().flatten() {
            if let Some(note) = meta["note"].as_str() {
                claimed
                    .entry(note.to_string())
                    .or_insert_with(|| rel.clone());
            }
        }
    }

    let mut written = 0;
    let mut seen = Vec::new();
    for path in walk_files(root) {
        if is_denied(&path, &deny, &allow) {
            continue;
        }
        let Some(parsed) = parse_path(&path, root) else {
            continue;
        };
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        seen.push(rel.clone());
        let prior = manifest["files"].get(&rel).cloned();
        let Ok(meta) = path.metadata() else { continue };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64());
        let size = meta.len();
        if let Some(prior) = &prior
            && prior["mtime"].as_f64() == Some(mtime)
            && prior["size"].as_u64() == Some(size)
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let hash: String = Sha256::digest(&bytes)
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect();
        if let Some(prior) = &prior
            && prior["hash"].as_str() == Some(hash.as_str())
        {
            manifest["files"][&rel]["mtime"] = mtime.into();
            manifest["files"][&rel]["size"] = size.into();
            continue;
        }
        if written >= max_per_tick {
            out.partial = true;
            continue;
        }
        let (text, _err) = extract_text(&path);
        let truncated = text.chars().count() > cap;
        let body: String = if truncated {
            text.chars().take(cap).collect()
        } else {
            text.clone()
        };
        let (note, md) = note_for(&parsed, &body, truncated, &mode, today);
        let note = match prior.as_ref().and_then(|p| p["note"].as_str()) {
            Some(existing) if mode != "rollup" => existing.to_string(),
            _ if mode != "rollup" => claim(note, &rel, &mut claimed),
            _ => note,
        };
        let dest = vault.join(&note);
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let content = match std::fs::read_to_string(&dest) {
            Ok(existing) if mode == "rollup" => format!("{}\n\n{md}", existing.trim_end()),
            _ => md,
        };
        if std::fs::write(&dest, content).is_err() {
            continue;
        }
        if prior.is_some() {
            out.updated.push(note.clone());
        } else {
            out.added.push(note.clone());
        }
        manifest["files"][&rel] =
            json!({ "hash": hash, "mtime": mtime, "size": size, "note": note });
        written += 1;
        if want_deadlines && out.deadlines.len() < 20 {
            out.deadlines
                .extend(detect_deadlines(&text, &parsed, today));
            out.deadlines.truncate(20);
        }
    }
    if let Some(files) = manifest["files"].as_object_mut()
        && (!seen.is_empty() || files.is_empty())
    {
        files.retain(|rel, _| seen.contains(rel));
    }
    write_moc(vault, manifest, root, &mode);
    out
}

fn write_moc(vault: &Path, manifest: &Value, root: &Path, mode: &str) {
    let mut by_course: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for meta in manifest["files"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, m)| m)
    {
        let Some(note) = meta["note"].as_str() else {
            continue;
        };
        let course = note
            .split('/')
            .nth(1)
            .unwrap_or("")
            .split('.')
            .next()
            .unwrap_or("")
            .to_string();
        by_course.entry(course).or_default().push(note.to_string());
    }
    let mut lines = vec!["# Coursework — Map of Content".to_string(), String::new()];
    for (course, notes) in &by_course {
        lines.push(format!("- [[{course}]] — {} note(s)", notes.len()));
    }
    let mut known: Vec<String> = by_course.values().flatten().cloned().collect();
    if mode == "per-file" {
        known.extend(by_course.keys().map(|c| format!("coursework/{c}.md")));
    }
    let coursework = vault.join("coursework");
    let mut on_disk: Vec<String> = walk_files(&coursework)
        .into_iter()
        .filter(|p| {
            p.extension().is_some_and(|e| e == "md")
                && p.file_name().is_some_and(|n| n != "_moc.md")
        })
        .filter_map(|p| {
            p.strip_prefix(vault)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
        })
        .collect();
    on_disk.sort();
    let orphans: Vec<&String> = on_disk.iter().filter(|n| !known.contains(n)).collect();
    if !orphans.is_empty() {
        lines.extend([
            String::new(),
            "## Orphaned".into(),
            String::new(),
            format!("_Source file removed from {}; note kept._", root.display()),
            String::new(),
        ]);
        lines.extend(orphans.iter().map(|n| format!("- {n}")));
    }
    let _ = std::fs::create_dir_all(&coursework);
    let _ = std::fs::write(coursework.join("_moc.md"), lines.join("\n") + "\n");
    if mode == "per-file" {
        for (course, notes) in &by_course {
            let mut notes = notes.clone();
            notes.sort();
            let mut hub = vec![
                "---".to_string(),
                "type: coursework-hub".into(),
                format!("course: {}", course.to_uppercase()),
                "---".into(),
                String::new(),
                format!("# {}", course.to_uppercase()),
                String::new(),
            ];
            hub.extend(
                notes
                    .iter()
                    .map(|n| format!("- [[{}]]", n.strip_suffix(".md").unwrap_or(n))),
            );
            let _ = std::fs::write(
                coursework.join(format!("{course}.md")),
                hub.join("\n") + "\n",
            );
        }
    }
}

// New (date, title) pairs become "- nogcal:" rows under ## Active; returns the rows added.
fn add_deadline_rows(vault: &Path, pairs: &[(String, String)]) -> Vec<String> {
    let path = vault.join("DEADLINES.md");
    let Ok(mut md) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut added = Vec::new();
    for (date, title) in pairs {
        let wanted = crate::vault::norm(title);
        let exists = md.lines().any(|l| {
            let row = l.trim();
            crate::vault::is_deadline_row(row)
                && row.contains(date.as_str())
                && crate::vault::norm(row).contains(&wanted)
        });
        if !exists {
            md = crate::heartbeat::insert_into_active(&md, &format!("- nogcal: {date} — {title}"));
            added.push(format!("{date} — {title}"));
        }
    }
    if !added.is_empty() {
        let _ = std::fs::write(&path, md);
    }
    added
}

pub fn notice(changed: &[String], deadlines_added: usize, partial: bool) -> Option<String> {
    if changed.is_empty() && deadlines_added == 0 {
        return None;
    }
    let mut by_course: BTreeMap<String, usize> = BTreeMap::new();
    for note in changed {
        let course = note
            .split('/')
            .nth(1)
            .unwrap_or("")
            .split('.')
            .next()
            .unwrap_or("")
            .to_uppercase();
        *by_course.entry(course).or_default() += 1;
    }
    let detail = by_course
        .iter()
        .map(|(c, n)| format!("{c} x{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let head = if changed.is_empty() {
        "Coursework:".to_string()
    } else {
        format!("Coursework: +{} notes", changed.len())
    };
    let mut tail = String::new();
    if deadlines_added > 0 {
        let sep = if changed.is_empty() { " " } else { ", " };
        tail += &format!("{sep}+{deadlines_added} deadlines");
    }
    if partial {
        tail += " (… more next tick)";
    }
    // The per-course detail is what gets cut, so the markers at the end always survive 160 chars.
    let budget = 160usize.saturating_sub(head.chars().count() + tail.chars().count() + 3);
    let msg = if detail.is_empty() {
        format!("{head}{tail}")
    } else if detail.chars().count() <= budget {
        format!("{head} ({detail}){tail}")
    } else if budget > 1 {
        format!(
            "{head} ({}…){tail}",
            detail.chars().take(budget - 1).collect::<String>()
        )
    } else {
        format!("{head}{tail}")
    };
    Some(msg.chars().take(160).collect())
}

pub fn run(conf: &Value) -> Option<String> {
    let vault = config::vault_dir(conf)?;
    let root = PathBuf::from(
        conf["university_intake_root"]
            .as_str()
            .unwrap_or("D:/University"),
    );
    if !root.is_dir() {
        return None;
    }
    let manifest_path = crate::data_dir().join("university_intake.json");
    let mut manifest: Value = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({ "version": 1, "files": {} }));
    let today = clock::Local::now().today();
    let outcome = run_intake(&root, &vault, &mut manifest, conf, &today);
    let tmp = manifest_path.with_extension("json.tmp");
    if std::fs::write(&tmp, manifest.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &manifest_path);
    }
    let deadlines_added = add_deadline_rows(&vault, &outcome.deadlines).len();
    let changed: Vec<String> = outcome
        .added
        .iter()
        .chain(&outcome.updated)
        .cloned()
        .collect();
    notice(&changed, deadlines_added, outcome.partial)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(subpath: &str) -> Parsed {
        Parsed {
            category: "assignment",
            program: "Degree".into(),
            semester: 2,
            course: "CSC101".into(),
            subpath: subpath.into(),
            source: PathBuf::from("D:/University/x"),
        }
    }

    #[test]
    fn parse_path_reads_the_folder_convention() {
        let root = Path::new("D:/University");
        let p = parse_path(
            Path::new("D:/University/Uni Assignments/Degree/Sem 2/CSC101/Lab 1/brief.pdf"),
            root,
        )
        .unwrap();
        assert_eq!(
            (
                p.category,
                p.semester,
                p.course.as_str(),
                p.subpath.as_str()
            ),
            ("assignment", 2, "CSC101", "Lab 1/brief.pdf")
        );
        assert!(
            parse_path(
                Path::new("D:/University/Uni Assignments/Masters/Sem 2/CSC101/a.pdf"),
                root
            )
            .is_none()
        );
        assert!(
            parse_path(
                Path::new("D:/University/Uni Tutorial/Degree/Sem x/CSC101/a.pdf"),
                root
            )
            .is_none()
        );
        let deny = vec!["intern".to_string()];
        let allow = vec![".pdf".to_string()];
        assert!(is_denied(
            Path::new("D:/University/intern/a.pdf"),
            &deny,
            &allow
        ));
        assert!(is_denied(Path::new("D:/University/a.exe"), &deny, &allow));
        assert!(!is_denied(Path::new("D:/University/a.PDF"), &deny, &allow));
    }

    #[test]
    fn slugs_and_notes_match_python() {
        assert_eq!(slugify("Lab 1/Café Brief (v2).pdf"), "lab-1-cafe-brief-v2");
        let (rel, md) = note_for(
            &parsed("Lab 1/brief.pdf"),
            "Write a parser",
            false,
            "per-file",
            "2026-11-30",
        );
        assert_eq!(rel, "coursework/csc101/lab-1-brief.md");
        assert!(md.starts_with("---\ntype: coursework\ncourse: CSC101\nprogram: Degree\nsemester: 2\ncategory: assignment\n"));
        assert!(md.contains("added: 2026-11-30\ntruncated: false\n---\n\n# CSC101 — Assignment: brief\n\nWrite a parser\n\n[[csc101]]"));
        let (_, empty) = note_for(&parsed("x/notes.pdf"), "", false, "per-file", "2026-11-30");
        assert!(empty.contains(
            "Assignment for CSC101 (Degree Sem 2). Source file: notes.pdf. No extractable text."
        ));
    }

    #[test]
    fn deadlines_need_a_nearby_keyword_and_a_future_date() {
        let text = "Assignment 2. Submission due 15 December 2026 at noon. Released 2026-11-01. Next: January 5, 2027 deadline.";
        let found = detect_deadlines(text, &parsed("A2/spec.pdf"), "2026-11-30");
        assert_eq!(
            found,
            vec![
                ("2026-12-15".to_string(), "CSC101 — spec".to_string()),
                ("2027-01-05".to_string(), "CSC101 — spec".to_string())
            ]
        );
        let mut tutorial = parsed("t.pdf");
        tutorial.category = "tutorial";
        assert!(detect_deadlines(text, &tutorial, "2026-11-30").is_empty());
    }

    #[test]
    fn office_xml_text_and_notice() {
        let xml = r#"<w:p><w:r><w:t>Hello</w:t></w:r><w:r><w:t xml:space="preserve"> &amp; bye</w:t></w:r></w:p><w:p><w:r><w:t>Two</w:t></w:r></w:p>"#;
        assert_eq!(xml_text(xml, "w:t", "w:p"), "Hello & bye\nTwo\n");
        assert_eq!(
            notice(
                &[
                    "coursework/csc101/a.md".into(),
                    "coursework/csc101/b.md".into()
                ],
                1,
                true
            )
            .as_deref(),
            Some("Coursework: +2 notes (CSC101 x2), +1 deadlines (… more next tick)")
        );
        assert_eq!(notice(&[], 0, false), None);
    }
}
