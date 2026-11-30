use std::path::PathBuf;

use serde_json::{Value, json};
use windows::Win32::System::SystemInformation::GetSystemTime;

use crate::context::is_date;

const CALENDAR: &str = "https://www.googleapis.com/calendar/v3/calendars/primary/events";
const TASKS: &str = "https://tasks.googleapis.com/tasks/v1/lists/@default/tasks";
const GMAIL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages";
const LIST_SHOWN: usize = 10;

// Python Vesper's voice/tools/email.py keyword lists.
const URGENT_KEYWORDS: &[&str] = &[
    "urgent",
    "asap",
    "deadline",
    "overdue",
    "action required",
    "respond by",
    "reply needed",
    "important",
    "follow up",
];
const SUBSCRIPTION_HINTS: &[&str] = &[
    "unsubscribe",
    "newsletter",
    "noreply",
    "no-reply",
    "marketing",
    "promo",
    "notification",
    "digest",
    "weekly",
];

// ---- time ------------------------------------------------------------------

// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

pub fn add_days(date: &str, n: i64) -> Option<String> {
    if !is_date(date) {
        return None;
    }
    let part = |r: std::ops::Range<usize>| date[r].parse::<i64>().ok();
    let days = days_from_civil(part(0..4)?, part(5..7)?, part(8..10)?) + n;
    let (y, m, d) = civil_from_days(days);
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

fn epoch_now() -> i64 {
    let t = unsafe { GetSystemTime() };
    days_from_civil(t.wYear.into(), t.wMonth.into(), t.wDay.into()) * 86_400
        + i64::from(t.wHour) * 3600
        + i64::from(t.wMinute) * 60
        + i64::from(t.wSecond)
}

// "YYYY-MM-DDTHH:MM:SS" in UTC.
fn iso(epoch: i64) -> String {
    let (y, m, d) = civil_from_days(epoch.div_euclid(86_400));
    let secs = epoch.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

// ---- auth ------------------------------------------------------------------

// Python Vesper's google_auth.py keeps a google-auth "authorized user" file; reusing it
// means no second sign-in. The first-time consent flow still lives in Python's settings.
fn token_path() -> PathBuf {
    PathBuf::from(crate::PYTHON_VESPER).join(".claude/data/google_token.json")
}

pub fn needs_refresh(expiry: Option<&str>, now: i64) -> bool {
    let soon = iso(now + 60);
    expiry
        .and_then(|e| e.get(..19))
        .is_none_or(|e| e <= soon.as_str())
}

fn access_token() -> Result<String, String> {
    let path = token_path();
    let reconnect = "Google isn't connected — reconnect it in Python Vesper's settings";
    let raw = std::fs::read_to_string(&path).map_err(|_| reconnect.to_string())?;
    let mut token: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let now = epoch_now();
    if !needs_refresh(token["expiry"].as_str(), now)
        && let Some(access) = token["token"].as_str()
    {
        return Ok(access.to_string());
    }
    let field = |k: &str| token[k].as_str().unwrap_or("").to_string();
    let token_uri = token["token_uri"]
        .as_str()
        .unwrap_or("https://oauth2.googleapis.com/token")
        .to_string();
    let fresh: Value = ureq::post(&token_uri)
        .send_form([
            ("client_id", field("client_id")),
            ("client_secret", field("client_secret")),
            ("refresh_token", field("refresh_token")),
            ("grant_type", "refresh_token".to_string()),
        ])
        .map_err(|e| format!("{reconnect} ({e})"))?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())?;
    let access = fresh["access_token"].as_str().ok_or(reconnect)?.to_string();
    let expires_in = fresh["expires_in"].as_i64().unwrap_or(3600);
    token["token"] = access.clone().into();
    token["expiry"] = format!("{}.000000Z", iso(now + expires_in)).into();
    let _ = std::fs::write(&path, token.to_string());
    Ok(access)
}

fn get(url: &str, query: &[(&str, String)]) -> Result<Value, String> {
    let mut request = ureq::get(url).header("Authorization", format!("Bearer {}", access_token()?));
    for (key, value) in query {
        request = request.query(*key, value);
    }
    request
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())
}

fn send(method: &str, url: &str, body: Option<Value>) -> Result<Value, String> {
    let auth = format!("Bearer {}", access_token()?);
    let response = match method {
        "POST" => ureq::post(url)
            .header("Authorization", auth)
            .send_json(body.unwrap_or_default()),
        "PATCH" => ureq::patch(url)
            .header("Authorization", auth)
            .send_json(body.unwrap_or_default()),
        _ => ureq::delete(url).header("Authorization", auth).call(),
    };
    let mut response = response.map_err(|e| e.to_string())?;
    Ok(response.body_mut().read_json().unwrap_or_default())
}

fn items(response: &Value) -> Vec<Value> {
    response["items"].as_array().cloned().unwrap_or_default()
}

fn same_title(a: &Value, title: &str) -> bool {
    a.as_str()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case(title.trim())
}

// ---- calendar --------------------------------------------------------------

pub fn upcoming_events(days: i64) -> String {
    let now = epoch_now();
    let query = [
        ("timeMin", format!("{}Z", iso(now))),
        ("timeMax", format!("{}Z", iso(now + days * 86_400))),
        ("maxResults", "50".into()),
        ("singleEvents", "true".into()),
        ("orderBy", "startTime".into()),
    ];
    match get(CALENDAR, &query) {
        Err(e) => format!("Calendar unavailable: {e}"),
        Ok(response) => {
            let events = items(&response);
            if events.is_empty() {
                return format!("No events in the next {days} day(s).");
            }
            let mut lines = vec![format!(
                "{} event(s) in the next {days} day(s):",
                events.len()
            )];
            for event in events.iter().take(LIST_SHOWN) {
                lines.push(format!(
                    "  {}: {}",
                    event_start(event),
                    event["summary"].as_str().unwrap_or("?")
                ));
            }
            lines.join("\n")
        }
    }
}

fn event_start(event: &Value) -> String {
    let start = &event["start"];
    start["dateTime"]
        .as_str()
        .or(start["date"].as_str())
        .unwrap_or("?")
        .to_string()
}

fn events_on(date: &str) -> Result<Vec<Value>, String> {
    let next = add_days(date, 1).ok_or("date must be YYYY-MM-DD")?;
    let query = [
        ("timeMin", format!("{date}T00:00:00Z")),
        ("timeMax", format!("{next}T00:00:00Z")),
        ("singleEvents", "true".into()),
    ];
    Ok(items(&get(CALENDAR, &query)?))
}

fn matching_events(events: &[Value], title: &str, date: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|e| same_title(&e["summary"], title) && event_start(e).get(..10) == Some(date))
        .cloned()
        .collect()
}

pub fn create_event(title: &str, date: &str, description: &str) -> String {
    let result = events_on(date).and_then(|existing| {
        if !matching_events(&existing, title, date).is_empty() {
            return Ok(false);
        }
        let mut body = json!({
            "summary": title,
            "start": { "date": date },
            "end": { "date": add_days(date, 1) },
        });
        if !description.is_empty() {
            body["description"] = description.into();
        }
        send("POST", CALENDAR, Some(body)).map(|_| true)
    });
    match result {
        Ok(true) => format!("Created calendar event {title:?} on {date}."),
        Ok(false) => format!(
            "An event titled {title:?} already exists on {date} — didn't create a duplicate."
        ),
        Err(e) => format!("Calendar unavailable: {e}"),
    }
}

// Deletes only on exactly one title+date match; never guesses between several.
pub fn delete_event(title: &str, date: &str) -> String {
    let existing = match events_on(date) {
        Ok(existing) => existing,
        Err(e) => return format!("Calendar unavailable: {e}"),
    };
    match matching_events(&existing, title, date).as_slice() {
        [] => format!("No event titled {title:?} found on {date}."),
        [event] => {
            let id = event["id"].as_str().unwrap_or("");
            match send("DELETE", &format!("{CALENDAR}/{id}"), None) {
                Ok(_) => format!("Deleted calendar event {title:?} on {date}."),
                Err(e) => format!("Calendar unavailable: {e}"),
            }
        }
        many => format!(
            "Can't delete — {} events match {title:?} on {date}.",
            many.len()
        ),
    }
}

// ---- tasks (reminders) -----------------------------------------------------

fn open_tasks(extra: &[(&str, String)]) -> Result<Vec<Value>, String> {
    let mut query = vec![
        ("showCompleted", "false".to_string()),
        ("maxResults", "100".to_string()),
    ];
    query.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
    Ok(items(&get(TASKS, &query)?))
}

fn due_date(task: &Value) -> &str {
    task["due"]
        .as_str()
        .and_then(|d| d.get(..10))
        .unwrap_or("?")
}

pub fn upcoming_reminders(days: i64) -> String {
    let now = epoch_now();
    // dueMin floors to the start of today: every due date is stored as T00:00:00.000Z.
    let today = &iso(now)[..10];
    let query = [
        ("dueMin", format!("{today}T00:00:00.000Z")),
        ("dueMax", format!("{}.000Z", iso(now + days * 86_400))),
    ];
    match open_tasks(&query) {
        Err(e) => format!("Reminders unavailable: {e}"),
        Ok(mut tasks) => {
            if tasks.is_empty() {
                return format!("No reminders due in the next {days} day(s).");
            }
            tasks.sort_by(|a, b| due_date(a).cmp(due_date(b)));
            let mut lines = vec![format!(
                "{} reminder(s) due in the next {days} day(s):",
                tasks.len()
            )];
            for task in tasks.iter().take(LIST_SHOWN) {
                lines.push(format!(
                    "  {}: {}",
                    due_date(task),
                    task["title"].as_str().unwrap_or("?")
                ));
            }
            lines.join("\n")
        }
    }
}

pub fn create_reminder(title: &str, date: &str, description: &str) -> String {
    if !is_date(date) {
        return "Reminders unavailable: date must be YYYY-MM-DD".into();
    }
    let result = open_tasks(&[]).and_then(|tasks| {
        if tasks
            .iter()
            .any(|t| same_title(&t["title"], title) && due_date(t) == date)
        {
            return Ok(false);
        }
        let mut body = json!({ "title": title, "due": format!("{date}T00:00:00.000Z") });
        if !description.is_empty() {
            body["notes"] = description.into();
        }
        send("POST", TASKS, Some(body)).map(|_| true)
    });
    match result {
        Ok(true) => format!("Created reminder {title:?} on {date}."),
        Ok(false) => format!("A reminder titled {title:?} already exists on {date}."),
        Err(e) => format!("Reminders unavailable: {e}"),
    }
}

pub fn complete_reminder(title: &str) -> String {
    let tasks = match open_tasks(&[]) {
        Ok(tasks) => tasks,
        Err(e) => return format!("Reminders unavailable: {e}"),
    };
    let matches: Vec<&Value> = tasks
        .iter()
        .filter(|t| same_title(&t["title"], title))
        .collect();
    match matches.as_slice() {
        [] => format!("No reminder titled {title:?} found."),
        [task] => {
            let id = task["id"].as_str().unwrap_or("");
            match send(
                "PATCH",
                &format!("{TASKS}/{id}"),
                Some(json!({ "status": "completed" })),
            ) {
                Ok(_) => format!("Marked {title:?} done."),
                Err(e) => format!("Reminders unavailable: {e}"),
            }
        }
        many => format!(
            "Can't mark it done — {} reminders match {title:?}.",
            many.len()
        ),
    }
}

// ---- gmail -----------------------------------------------------------------

pub struct Email {
    pub from: String,
    pub subject: String,
    pub date: String,
    pub snippet: String,
}

fn recent_emails(days: i64, max: usize) -> Result<Vec<Email>, String> {
    let listed = get(
        GMAIL,
        &[
            ("q", format!("newer_than:{days}d")),
            ("maxResults", max.to_string()),
        ],
    )?;
    let ids: Vec<String> = listed["messages"]
        .as_array()
        .map(|m| {
            m.iter()
                .filter_map(|x| x["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    ids.iter()
        .map(|id| {
            let msg = get(
                &format!("{GMAIL}/{id}"),
                &[
                    ("format", "metadata".into()),
                    ("metadataHeaders", "Subject".into()),
                    ("metadataHeaders", "From".into()),
                    ("metadataHeaders", "Date".into()),
                ],
            )?;
            let header = |name: &str| {
                msg["payload"]["headers"]
                    .as_array()
                    .and_then(|hs| hs.iter().find(|h| h["name"] == name))
                    .and_then(|h| h["value"].as_str())
                    .unwrap_or("")
                    .to_string()
            };
            Ok(Email {
                from: header("From"),
                subject: header("Subject"),
                date: header("Date"),
                snippet: msg["snippet"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

pub fn triage_inbox(days: i64) -> String {
    match recent_emails(days, 50) {
        Ok(emails) => triage(&emails, days),
        Err(e) => format!("Gmail unavailable: {e}"),
    }
}

pub fn triage(emails: &[Email], days: i64) -> String {
    if emails.is_empty() {
        return format!("No emails in the last {days} day(s).");
    }
    let urgent = |e: &Email| {
        let (subject, snippet) = (e.subject.to_lowercase(), e.snippet.to_lowercase());
        URGENT_KEYWORDS
            .iter()
            .any(|k| subject.contains(k) || snippet.contains(k))
    };
    let flagged = emails.iter().filter(|e| urgent(e)).count();
    let mut lines = vec![format!(
        "{} email(s) in last {days}d — {flagged} flagged urgent.",
        emails.len()
    )];
    for e in emails {
        let subject = if e.subject.is_empty() {
            "(no subject)"
        } else {
            &e.subject
        };
        let from = if e.from.is_empty() { "?" } else { &e.from };
        let flag = if urgent(e) { "!" } else { " " };
        lines.push(format!("[{flag}] {}  {from}  —  {subject}", e.date));
        if !e.snippet.is_empty() {
            lines.push(format!(
                "     {}",
                e.snippet.chars().take(120).collect::<String>()
            ));
        }
    }
    lines.join("\n")
}

pub fn filter_subscriptions(days: i64) -> String {
    match recent_emails(days, 30) {
        Ok(emails) => subscriptions(&emails),
        Err(e) => format!("Gmail unavailable: {e}"),
    }
}

pub fn subscriptions(emails: &[Email]) -> String {
    let subs: Vec<&Email> = emails
        .iter()
        .filter(|e| {
            let (from, snippet) = (e.from.to_lowercase(), e.snippet.to_lowercase());
            SUBSCRIPTION_HINTS
                .iter()
                .any(|k| from.contains(k) || snippet.contains(k))
        })
        .collect();
    if subs.is_empty() {
        return "No obvious subscription emails found.".into();
    }
    let mut lines = vec![format!("{} subscription-like email(s):", subs.len())];
    lines.extend(
        subs.iter()
            .map(|e| format!("  {}  —  {}", e.from, e.subject)),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_math_round_trips() {
        assert_eq!(add_days("2026-11-30", 1).as_deref(), Some("2026-12-01"));
        assert_eq!(add_days("2028-02-28", 1).as_deref(), Some("2028-02-29"));
        assert_eq!(add_days("2026-12-31", 1).as_deref(), Some("2027-01-01"));
        assert_eq!(add_days("not a date", 1), None);
        assert_eq!(iso(0), "1970-01-01T00:00:00");
        assert_eq!(
            iso(days_from_civil(2026, 11, 30) * 86_400 + 3661),
            "2026-11-30T01:01:01"
        );
    }

    #[test]
    fn token_refreshes_a_minute_before_expiry() {
        let now = days_from_civil(2026, 11, 30) * 86_400 + 10 * 3600;
        assert!(!needs_refresh(Some("2026-11-30T10:05:00.123456Z"), now));
        assert!(needs_refresh(Some("2026-11-30T10:00:30.000000Z"), now));
        assert!(needs_refresh(None, now));
    }

    #[test]
    fn event_matching_needs_title_and_date() {
        let events = vec![
            json!({"id": "a", "summary": "Lab 3", "start": {"date": "2026-12-05"}}),
            json!({"id": "b", "summary": "lab 3 ", "start": {"dateTime": "2026-12-05T09:00:00+08:00"}}),
            json!({"id": "c", "summary": "Lab 3", "start": {"date": "2026-12-06"}}),
        ];
        let matched = matching_events(&events, "LAB 3", "2026-12-05");
        let ids: Vec<&str> = matched.iter().map(|e| e["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[test]
    fn triage_flags_urgent_and_spots_subscriptions() {
        let mail = |from: &str, subject: &str, snippet: &str| Email {
            from: from.into(),
            subject: subject.into(),
            date: "Mon".into(),
            snippet: snippet.into(),
        };
        let emails = vec![
            mail("prof@uni.edu", "Assignment deadline moved", "see below"),
            mail("news@shop.com", "Weekly deals", "click to unsubscribe"),
        ];
        let out = triage(&emails, 3);
        assert!(out.starts_with("2 email(s) in last 3d — 1 flagged urgent."));
        assert!(out.contains("[!] Mon  prof@uni.edu  —  Assignment deadline moved"));
        assert!(out.contains("[ ] Mon  news@shop.com  —  Weekly deals"));
        assert_eq!(
            subscriptions(&emails),
            "1 subscription-like email(s):\n  news@shop.com  —  Weekly deals"
        );
        assert_eq!(triage(&[], 3), "No emails in the last 3 day(s).");
    }

    // Read-only call against the real calendar: cargo test -- --ignored
    #[test]
    #[ignore]
    fn reads_the_real_calendar() {
        let out = upcoming_events(7);
        assert!(!out.starts_with("Calendar unavailable"), "{out}");
    }
}
