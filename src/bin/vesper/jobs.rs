use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::google;
use crate::heartbeat::sha1_hex;

// Same file and row shape as Python Vesper's voice/jobs.py (the Jobs panel reads it).
const JOBS_FILE: &str = "jobs.json";

pub struct Posting {
    pub title: String,
    pub company: String,
    pub location: String,
    pub remote: String,
    pub link: String,
    pub source: String,
}

pub fn jobs_path() -> PathBuf {
    crate::data_dir().join(JOBS_FILE)
}

pub fn load_jobs(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

pub fn save_jobs(path: &Path, rows: &[Value]) {
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, Value::from(rows.to_vec()).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

pub fn add_postings(path: &Path, postings: &[Posting], now: &str) -> usize {
    let mut rows = load_jobs(path);
    let mut added = 0;
    for post in postings {
        let link = post.link.trim();
        if link.is_empty() {
            continue;
        }
        let id = sha1_hex(link.as_bytes())[..12].to_string();
        if rows.iter().any(|r| r["id"] == id.as_str()) {
            continue;
        }
        rows.push(json!({
            "id": id, "title": post.title, "company": post.company, "location": post.location,
            "remote": post.remote, "link": link, "source": post.source, "status": "new", "first_seen": now,
        }));
        added += 1;
    }
    if added > 0 {
        save_jobs(path, &rows);
    }
    added
}

// Silent by design, like Python's _check_job_alerts: postings just accumulate for the Jobs panel.
pub fn scan(conf: &Value) {
    if !conf["job_alerts_enabled"].as_bool().unwrap_or(false) {
        return;
    }
    let senders: Vec<String> = conf["job_alert_senders"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let days = conf["job_alert_lookback_days"].as_i64().unwrap_or(3);
    let account = conf["job_alert_account"].as_str().filter(|a| !a.is_empty());
    let Ok(emails) = google::recent_emails(account, days, 50) else {
        return;
    };
    let now = format!("{}+00:00", crate::clock::iso(crate::clock::epoch_now()));
    for email in emails {
        let Some(source) = match_sender(&email.from, &senders) else {
            continue;
        };
        if let Ok(body) = google::email_body(account, &email.id) {
            add_postings(&jobs_path(), &parse_digest(&source, &body), &now);
        }
    }
}

pub fn match_sender(from: &str, senders: &[String]) -> Option<String> {
    let at = from.find('@')?;
    let domain: String = from[at + 1..]
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '-' || *c == '_')
        .collect::<String>()
        .to_lowercase();
    senders.iter().find_map(|s| {
        let base = s.trim().to_lowercase();
        let base = base.trim_start_matches('@');
        (domain == base || domain.ends_with(&format!(".{base}"))).then(|| base.to_string())
    })
}

// ---- digest parsing (hand-written equivalents of Python's regexes) --------

fn urls(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(i) = rest.find("http") {
        let tail = &rest[i..];
        if tail.starts_with("https://") || tail.starts_with("http://") {
            let end = tail
                .find(|c: char| c.is_whitespace() || "<>\"'".contains(c))
                .unwrap_or(tail.len());
            out.push(&tail[..end]);
            rest = &tail[end..];
        } else {
            rest = &tail[4..];
        }
    }
    out
}

fn host_and_path(url: &str) -> (String, &str) {
    let after = url.split_once("://").map_or(url, |(_, a)| a);
    let (host, path) = after
        .find('/')
        .map_or((after, ""), |i| (&after[..i], &after[i..]));
    (host.to_lowercase(), path)
}

fn job_link<'a>(source: &str, line: &'a str) -> Option<&'a str> {
    urls(line).into_iter().find(|url| {
        let (host, path) = host_and_path(url);
        let on = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
        match source {
            "linkedin.com" => {
                on("linkedin.com")
                    && (path.starts_with("/jobs/view/") || path.starts_with("/comm/jobs/view/"))
            }
            "indeed.com" => {
                on("indeed.com")
                    && ["/rc/clk", "/viewjob", "/pagead/clk"]
                        .iter()
                        .any(|p| path.starts_with(p))
            }
            "glassdoor.com" => {
                on("glassdoor.com")
                    && (path.starts_with("/job-listing") || path.starts_with("/partner"))
            }
            _ => false,
        }
    })
}

fn is_separator(line: &str) -> bool {
    line.chars().count() >= 5 && line.chars().all(|c| "-=_*—".contains(c))
}

fn is_noise(line: &str) -> bool {
    let l = line.trim().to_lowercase();
    const PHRASES: &[&str] = &[
        "this company is actively hiring",
        "apply with resume",
        "apply with resume & profile",
        "be an early applicant",
        "actively recruiting",
        "responsive employer",
        "easily apply",
        "promoted",
        "view job",
        "view job:",
    ];
    if PHRASES.contains(&l.as_str()) {
        return true;
    }
    // "3 days ago", "1 hour ago"
    let digits: String = l.chars().take_while(char::is_ascii_digit).collect();
    if !digits.is_empty() {
        let rest = l[digits.len()..].trim_start();
        let units = ["second", "minute", "hour", "day", "week", "month"];
        if let Some(unit) = units.iter().find(|u| rest.starts_with(*u)) {
            let after = rest[unit.len()..].trim_start_matches('s');
            if after.starts_with(char::is_whitespace) && after.trim() == "ago" {
                return true;
            }
        }
    }
    // Salary lines: "RM 5,000 - 7,000", "$80,000/yr", "€50,000"
    ["rm", "myr", "usd", "sgd", "eur", "gbp", "$", "€", "£"]
        .iter()
        .any(|currency| {
            l.strip_prefix(currency)
                .is_some_and(|rest| rest.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        })
}

fn is_field(line: &str) -> bool {
    !line.is_empty() && urls(line).is_empty() && !is_separator(line) && !is_noise(line)
}

fn remote_word(line: &str) -> Option<String> {
    let lower = line.to_lowercase();
    let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
    ["remote", "hybrid", "on-site", "onsite"]
        .iter()
        .find_map(|w| {
            lower.match_indices(w).find_map(|(i, _)| {
                let ok = boundary(lower[..i].chars().next_back())
                    && boundary(lower[i + w.len()..].chars().next());
                ok.then(|| {
                    if w.contains("site") {
                        "onsite".to_string()
                    } else {
                        w.to_string()
                    }
                })
            })
        })
}

fn strip_remote_suffix(location: &str) -> String {
    let trimmed = location.trim();
    let lower = trimmed.to_lowercase();
    for suffix in ["(remote)", "(hybrid)", "(on-site)", "(onsite)"] {
        if lower.ends_with(suffix) {
            return trimmed[..trimmed.len() - suffix.len()].trim().to_string();
        }
    }
    trimmed.to_string()
}

type Fields = (String, String, String, String);

fn with_remote(title: String, company: String, location: String, used: &[&str]) -> Fields {
    let remote = used.iter().find_map(|l| remote_word(l)).unwrap_or_default();
    (title, company, location, remote)
}

// LinkedIn/Glassdoor: up to three field lines above the link; "Company · Location" marks the meta line.
fn backward_fields(lines: &[&str], idx: usize) -> Fields {
    let mut ctx: Vec<&str> = Vec::new();
    for line in lines[..idx].iter().rev() {
        if ctx.len() == 3 || is_separator(line) {
            break;
        }
        if is_field(line) {
            ctx.push(line);
        }
    }
    let (mut title, mut company, mut location) = (String::new(), String::new(), String::new());
    if let Some(meta) = ctx.iter().position(|l| l.contains('·')) {
        ctx.truncate(meta + 2);
        let (c, l) = ctx[meta].split_once('·').unwrap_or((ctx[meta], ""));
        company = c.trim().to_string();
        location = strip_remote_suffix(l);
        if let Some(t) = ctx.get(meta + 1) {
            title = t.to_string();
        }
    } else {
        match ctx.as_slice() {
            [l, c, t] => (location, company, title) = (l.to_string(), c.to_string(), t.to_string()),
            [c, t] => (company, title) = (c.to_string(), t.to_string()),
            [t] => title = t.to_string(),
            _ => {}
        }
    }
    with_remote(title, company, location, &ctx)
}

// Indeed: the block of lines just above the link reads title, "Company - Location", ...
fn indeed_fields(lines: &[&str], idx: usize) -> Fields {
    let start = lines[..idx]
        .iter()
        .rposition(|l| l.is_empty())
        .map_or(0, |i| i + 1);
    let fields: Vec<&str> = lines[start..idx]
        .iter()
        .copied()
        .filter(|l| is_field(l))
        .collect();
    let (mut title, mut company, mut location) = (String::new(), String::new(), String::new());
    if let Some(t) = fields.first() {
        title = t.to_string();
    }
    if let Some(second) = fields.get(1) {
        if let Some((head, tail)) = second.rsplit_once(" - ") {
            company = head.trim().to_string();
            location = strip_remote_suffix(tail);
        } else {
            company = second.to_string();
            if let Some(third) = fields.get(2)
                && third.chars().count() <= 40
                && !third.contains(". ")
            {
                location = strip_remote_suffix(third);
            }
        }
    }
    with_remote(title, company, location, &fields[..fields.len().min(3)])
}

pub fn parse_digest(source: &str, text: &str) -> Vec<Posting> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(raw) = job_link(source, line) else {
            continue;
        };
        let raw = raw.trim_end_matches(['>', '.', ',', ')']);
        let link = if source == "linkedin.com" {
            raw.split('?').next().unwrap_or(raw)
        } else {
            raw
        }
        .to_string();
        if seen.contains(&link) {
            continue;
        }
        seen.push(link.clone());
        let (title, company, location, remote) = if source == "indeed.com" {
            indeed_fields(&lines, i)
        } else {
            backward_fields(&lines, i)
        };
        if title.is_empty() {
            continue;
        }
        out.push(Posting {
            title,
            company,
            location,
            remote,
            link,
            source: source.to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linkedin_digest_reads_meta_line_and_strips_tracking() {
        // LinkedIn digests list the title above the "Company · Location" line.
        let body = "Your job alert\n\nRust Engineer\nAcme Corp · Kuala Lumpur (Hybrid)\n3 days ago\nView job: https://www.linkedin.com/comm/jobs/view/123/?trk=x\n-----\nSolo Title\nhttps://www.linkedin.com/jobs/view/456\n";
        let posts = parse_digest("linkedin.com", body);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].title, "Rust Engineer");
        assert_eq!(posts[0].company, "Acme Corp");
        assert_eq!(posts[0].location, "Kuala Lumpur");
        assert_eq!(posts[0].remote, "hybrid");
        assert_eq!(
            posts[0].link,
            "https://www.linkedin.com/comm/jobs/view/123/"
        );
        assert_eq!(posts[1].title, "Solo Title");
    }

    #[test]
    fn indeed_digest_reads_company_dash_location() {
        let body = "\nBackend Developer\nGlobex - Penang (Remote)\nRM 5,000 - 7,000 a month\nhttps://my.indeed.com/rc/clk?jk=abc\n\nOther\n";
        let posts = parse_digest("indeed.com", body);
        assert_eq!(posts.len(), 1);
        let p = &posts[0];
        assert_eq!(
            (p.title.as_str(), p.company.as_str(), p.location.as_str()),
            ("Backend Developer", "Globex", "Penang")
        );
        assert_eq!(p.remote, "remote");
    }

    #[test]
    fn senders_match_by_domain_suffix_and_noise_is_skipped() {
        let senders = vec!["linkedin.com".to_string(), "my.hiredly.com/".to_string()];
        assert_eq!(
            match_sender("LinkedIn <jobs-noreply@linkedin.com>", &senders).as_deref(),
            Some("linkedin.com")
        );
        assert_eq!(
            match_sender("x@mail.linkedin.com", &senders).as_deref(),
            Some("linkedin.com")
        );
        assert_eq!(match_sender("x@notlinkedin.com", &senders), None);
        assert!(is_noise("3 days ago") && is_noise("Promoted") && is_noise("$80,000/yr"));
        assert!(!is_noise("Data Analyst"));
    }

    #[test]
    fn add_postings_dedupes_by_link_hash() {
        let path = std::env::temp_dir().join(format!("vesper-jobs-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let post = |link: &str| Posting {
            title: "T".into(),
            company: "C".into(),
            location: "L".into(),
            remote: String::new(),
            link: link.into(),
            source: "linkedin.com".into(),
        };
        assert_eq!(
            add_postings(&path, &[post("https://a"), post("https://b")], "now"),
            2
        );
        assert_eq!(add_postings(&path, &[post("https://a")], "now"), 0);
        let rows = load_jobs(&path);
        assert_eq!(rows[0]["id"], sha1_hex(b"https://a")[..12]);
        assert_eq!(rows[0]["status"], "new");
        std::fs::remove_file(&path).unwrap();
    }
}
