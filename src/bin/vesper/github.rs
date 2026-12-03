use serde_json::Value;

use crate::clock::iso;

const API: &str = "https://api.github.com";

pub struct PrEvent {
    pub id: String,
    pub kind: &'static str,
    pub repo: String,
    pub number: u64,
    pub title: String,
    ts: String,
}

fn get(token: &str, url: &str) -> Option<Value> {
    crate::http()
        .get(url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "vesper")
        .call()
        .ok()?
        .body_mut()
        .read_json()
        .ok()
}

fn at_or_after(stamp: &Value, since: &str) -> bool {
    stamp.as_str().is_some_and(|s| s >= since)
}

// PR opens, merges and new comments across the user's recently pushed repos since `since`,
// with the same stable ids as Python's github_int.recent_pr_events, oldest first.
pub fn recent_pr_events(token: &str, since: i64) -> Vec<PrEvent> {
    let since = format!("{}Z", iso(since));
    let Some(repos) = get(token, &format!("{API}/user/repos?per_page=100&sort=pushed")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for repo in repos.as_array().into_iter().flatten() {
        if !at_or_after(&repo["pushed_at"], &since) && !at_or_after(&repo["updated_at"], &since) {
            continue;
        }
        let Some(full) = repo["full_name"].as_str() else {
            continue;
        };
        let pulls = get(
            token,
            &format!("{API}/repos/{full}/pulls?state=all&sort=updated&direction=desc&per_page=30"),
        );
        for pr in pulls
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if !at_or_after(&pr["updated_at"], &since) {
                break;
            }
            let number = pr["number"].as_u64().unwrap_or(0);
            let title = pr["title"].as_str().unwrap_or("").to_string();
            if at_or_after(&pr["created_at"], &since) {
                out.push(PrEvent {
                    id: format!("open:{full}:{number}"),
                    kind: "pr_opened",
                    repo: full.into(),
                    number,
                    title: title.clone(),
                    ts: pr["created_at"].as_str().unwrap_or("").into(),
                });
            }
            if at_or_after(&pr["merged_at"], &since) {
                out.push(PrEvent {
                    id: format!("merge:{full}:{number}"),
                    kind: "pr_merged",
                    repo: full.into(),
                    number,
                    title,
                    ts: pr["merged_at"].as_str().unwrap_or("").into(),
                });
            }
        }
        let comments = get(
            token,
            &format!("{API}/repos/{full}/issues/comments?since={since}&per_page=50"),
        );
        for comment in comments
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let number = comment["issue_url"]
                .as_str()
                .and_then(|u| u.rsplit('/').next()?.parse().ok())
                .unwrap_or(0);
            out.push(PrEvent {
                id: format!("comment:{}", comment["id"]),
                kind: "pr_comment",
                repo: full.into(),
                number,
                title: String::new(),
                ts: comment["created_at"].as_str().unwrap_or("").into(),
            });
        }
    }
    out.sort_by(|a, b| a.ts.cmp(&b.ts));
    out
}

// (conclusion, html_url) of the latest build.yml run in `repo`.
pub fn latest_workflow_run(token: &str, repo: &str) -> Option<(String, String)> {
    let runs = get(
        token,
        &format!("{API}/repos/{repo}/actions/workflows/build.yml/runs?per_page=1"),
    )?;
    let run = runs["workflow_runs"].get(0)?;
    Some((
        run["conclusion"].as_str().unwrap_or("").to_string(),
        run["html_url"].as_str().unwrap_or("").to_string(),
    ))
}
