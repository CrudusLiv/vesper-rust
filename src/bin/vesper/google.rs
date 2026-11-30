use std::path::PathBuf;

use serde_json::{Value, json};

use crate::clock::{add_days, epoch_now, iso};
use crate::context::is_date;

const CALENDAR: &str = "https://www.googleapis.com/calendar/v3/calendars/primary/events";
const TASKS: &str = "https://tasks.googleapis.com/tasks/v1/lists/@default/tasks";
const GMAIL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages";
const LIST_SHOWN: usize = 10;
const RECONNECT: &str = "Google isn't connected — reconnect it in Python Vesper's settings";

// Python Vesper's voice/tools/email.py keyword lists.
pub const URGENT_KEYWORDS: &[&str] = &[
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

// ---- auth ------------------------------------------------------------------

// Python Vesper's google_auth.py keeps google-auth "authorized user" files: google_token.json
// for the primary account, google_token_<name>.json for extra ones. Reusing them means no
// second sign-in; the first-time consent flow still lives in Python's settings.
fn token_path(account: Option<&str>) -> PathBuf {
    let data = PathBuf::from(crate::PYTHON_VESPER).join(".claude/data");
    match account {
        None => data.join("google_token.json"),
        Some(name) => data.join(format!("google_token_{name}.json")),
    }
}

pub fn accounts() -> Vec<Option<String>> {
    let data = PathBuf::from(crate::PYTHON_VESPER).join(".claude/data");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(data).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "google_token.json" {
            out.insert(0, None);
        } else if let Some(account) = name
            .strip_prefix("google_token_")
            .and_then(|n| n.strip_suffix(".json"))
        {
            out.push(Some(account.to_string()));
        }
    }
    out
}

pub fn needs_refresh(expiry: Option<&str>, now: i64) -> bool {
    let soon = iso(now + 60);
    expiry
        .and_then(|e| e.get(..19))
        .is_none_or(|e| e <= soon.as_str())
}

pub enum Auth {
    Token(String),
    // Google rejected the refresh token: only a fresh sign-in fixes it.
    Dead,
    Unavailable(String),
}

pub fn auth(account: Option<&str>) -> Auth {
    let path = token_path(account);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Auth::Dead;
    };
    let Ok(mut token) = serde_json::from_str::<Value>(&raw) else {
        return Auth::Dead;
    };
    let now = epoch_now();
    if !needs_refresh(token["expiry"].as_str(), now)
        && let Some(access) = token["token"].as_str()
    {
        return Auth::Token(access.to_string());
    }
    let field = |k: &str| token[k].as_str().unwrap_or("").to_string();
    let token_uri = token["token_uri"]
        .as_str()
        .unwrap_or("https://oauth2.googleapis.com/token")
        .to_string();
    let response = ureq::post(&token_uri).send_form([
        ("client_id", field("client_id")),
        ("client_secret", field("client_secret")),
        ("refresh_token", field("refresh_token")),
        ("grant_type", "refresh_token".to_string()),
    ]);
    let fresh: Value = match response {
        Ok(mut r) => r.body_mut().read_json().unwrap_or_default(),
        Err(ureq::Error::StatusCode(400 | 401)) => return Auth::Dead,
        Err(e) => return Auth::Unavailable(e.to_string()),
    };
    let Some(access) = fresh["access_token"].as_str().map(str::to_string) else {
        return Auth::Dead;
    };
    let expires_in = fresh["expires_in"].as_i64().unwrap_or(3600);
    token["token"] = access.clone().into();
    token["expiry"] = format!("{}.000000Z", iso(now + expires_in)).into();
    let _ = std::fs::write(&path, token.to_string());
    Auth::Token(access)
}

fn access_token(account: Option<&str>) -> Result<String, String> {
    match auth(account) {
        Auth::Token(token) => Ok(token),
        Auth::Dead => Err(RECONNECT.into()),
        Auth::Unavailable(e) => Err(e),
    }
}

fn get_as(account: Option<&str>, url: &str, query: &[(&str, String)]) -> Result<Value, String> {
    let mut request = ureq::get(url).header(
        "Authorization",
        format!("Bearer {}", access_token(account)?),
    );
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

fn get(url: &str, query: &[(&str, String)]) -> Result<Value, String> {
    get_as(None, url, query)
}

fn send(method: &str, url: &str, body: Option<Value>) -> Result<Value, String> {
    let auth = format!("Bearer {}", access_token(None)?);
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

pub struct Event {
    pub summary: String,
    // RFC3339 dateTime for timed events, YYYY-MM-DD for all-day ones.
    pub start: String,
}

fn event_start(event: &Value) -> String {
    let start = &event["start"];
    start["dateTime"]
        .as_str()
        .or(start["date"].as_str())
        .unwrap_or("")
        .to_string()
}

pub fn events(days: i64, max: usize, days_back: i64) -> Result<Vec<Event>, String> {
    let now = epoch_now();
    let query = [
        ("timeMin", format!("{}Z", iso(now - days_back * 86_400))),
        ("timeMax", format!("{}Z", iso(now + days * 86_400))),
        ("maxResults", max.to_string()),
        ("singleEvents", "true".into()),
        ("orderBy", "startTime".into()),
    ];
    Ok(items(&get(CALENDAR, &query)?)
        .iter()
        .map(|e| Event {
            summary: e["summary"].as_str().unwrap_or("").to_string(),
            start: event_start(e),
        })
        .collect())
}

pub fn upcoming_events(days: i64) -> String {
    match events(days, 50, 0) {
        Err(e) => format!("Calendar unavailable: {e}"),
        Ok(events) if events.is_empty() => format!("No events in the next {days} day(s)."),
        Ok(events) => {
            let mut lines = vec![format!(
                "{} event(s) in the next {days} day(s):",
                events.len()
            )];
            for event in events.iter().take(LIST_SHOWN) {
                lines.push(format!("  {}: {}", event.start, event.summary));
            }
            lines.join("\n")
        }
    }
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

// Ok(None) when an event with this title already exists that day (deduped, not created).
pub fn create_event_id(
    title: &str,
    date: &str,
    description: &str,
) -> Result<Option<String>, String> {
    if !matching_events(&events_on(date)?, title, date).is_empty() {
        return Ok(None);
    }
    let mut body = json!({
        "summary": title,
        "start": { "date": date },
        "end": { "date": add_days(date, 1) },
    });
    if !description.is_empty() {
        body["description"] = description.into();
    }
    let created = send("POST", CALENDAR, Some(body))?;
    Ok(Some(
        created["id"].as_str().unwrap_or("created").to_string(),
    ))
}

pub fn create_event(title: &str, date: &str, description: &str) -> String {
    match create_event_id(title, date, description) {
        Ok(Some(_)) => format!("Created calendar event {title:?} on {date}."),
        Ok(None) => format!(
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

// Events with start times in [from, to) — YYYY-MM-DD, UTC midnights — for the calendar grid.
pub fn events_between(from: &str, to: &str) -> Result<Vec<Event>, String> {
    let query = [
        ("timeMin", format!("{from}T00:00:00Z")),
        ("timeMax", format!("{to}T00:00:00Z")),
        ("maxResults", "250".into()),
        ("singleEvents", "true".into()),
        ("orderBy", "startTime".into()),
    ];
    Ok(items(&get(CALENDAR, &query)?)
        .iter()
        .map(|e| Event {
            summary: e["summary"].as_str().unwrap_or("").to_string(),
            start: event_start(e),
        })
        .collect())
}

// ---- sign-in ---------------------------------------------------------------

// Python Vesper's google_auth.SCOPES.
const SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/calendar.events",
    "https://www.googleapis.com/auth/calendar.readonly",
    "https://www.googleapis.com/auth/gmail.readonly",
    "https://www.googleapis.com/auth/tasks",
];

fn env_value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            let env =
                std::fs::read_to_string(PathBuf::from(crate::PYTHON_VESPER).join(".env")).ok()?;
            env.lines().find_map(|line| {
                let value = line
                    .trim()
                    .strip_prefix(key)?
                    .strip_prefix('=')?
                    .trim()
                    .trim_matches(['"', '\'']);
                (!value.is_empty()).then(|| value.to_string())
            })
        })
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = text
            .get(i + 1..i + 3)
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
                continue;
            }
            (b'+', _) => out.push(b' '),
            (byte, _) => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// The authorization code from Google's redirect, only if it carries our state.
pub fn callback_code(request_line: &str, state: &str) -> Result<String, String> {
    let query = request_line
        .split_whitespace()
        .nth(1)
        .and_then(|path| path.split_once('?'))
        .map(|(_, q)| q)
        .ok_or("Google didn't return a sign-in code")?;
    let param = |name: &str| {
        query
            .split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{name}=")))
            .map(percent_decode)
    };
    if param("state").as_deref() != Some(state) {
        return Err("sign-in reply didn't match this attempt; ignored".into());
    }
    param("code").ok_or_else(|| {
        format!(
            "Google sign-in failed: {}",
            param("error").unwrap_or_else(|| "no code".into())
        )
    })
}

// Desktop OAuth with a loopback redirect: opens the consent page, waits for Google to send the
// browser back to us, then writes the same authorized-user file google_auth.py would.
pub fn reconnect(account: Option<&str>) -> Result<String, String> {
    use std::io::{BufRead, BufReader, Write};
    let existing: Value = std::fs::read_to_string(token_path(account))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let client_id = env_value("GOOGLE_CLIENT_ID")
        .or_else(|| existing["client_id"].as_str().map(str::to_string))
        .ok_or("GOOGLE_CLIENT_ID isn't set in Python Vesper's .env")?;
    let client_secret = env_value("GOOGLE_CLIENT_SECRET")
        .or_else(|| existing["client_secret"].as_str().map(str::to_string))
        .ok_or("GOOGLE_CLIENT_SECRET isn't set in Python Vesper's .env")?;
    // Random per attempt: a local page racing to the loopback port can't inject its own code.
    let state = format!(
        "{:x}{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
        std::process::id()
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let redirect = format!(
        "http://127.0.0.1:{}",
        listener.local_addr().map_err(|e| e.to_string())?.port()
    );
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={}",
        percent_encode(&client_id),
        percent_encode(&redirect),
        percent_encode(&SCOPES.join(" ")),
        state
    );
    std::process::Command::new("explorer")
        .arg(&url)
        .spawn()
        .map_err(|e| e.to_string())?;

    // Abandoning the consent page must not leave this thread waiting forever.
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(_) => {
                return Err(
                    "Google sign-in timed out (no answer from the browser in 5 minutes)".into(),
                );
            }
        }
    };
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let mut request_line = String::new();
    BufReader::new(&stream)
        .read_line(&mut request_line)
        .map_err(|e| e.to_string())?;
    let reply = |stream: &mut std::net::TcpStream, page: &str| {
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{page}",
            page.len()
        );
    };
    let code = match callback_code(&request_line, &state) {
        Ok(code) => code,
        Err(e) => {
            reply(
                &mut stream,
                "Vesper couldn't finish connecting Google. You can close this tab.",
            );
            return Err(e);
        }
    };

    let token: Value = ureq::post("https://oauth2.googleapis.com/token")
        .send_form([
            ("code", code),
            ("client_id", client_id.clone()),
            ("client_secret", client_secret.clone()),
            ("redirect_uri", redirect),
            ("grant_type", "authorization_code".to_string()),
        ])
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())?;
    let access = token["access_token"]
        .as_str()
        .ok_or("no access token in Google's reply")?;
    let refresh = token["refresh_token"]
        .as_str()
        .ok_or("no refresh token in Google's reply")?;
    let expires = epoch_now() + token["expires_in"].as_i64().unwrap_or(3600);
    let file = json!({
        "token": access,
        "refresh_token": refresh,
        "token_uri": "https://oauth2.googleapis.com/token",
        "client_id": client_id,
        "client_secret": client_secret,
        "scopes": SCOPES,
        "universe_domain": "googleapis.com",
        "account": "",
        "expiry": format!("{}.000000Z", iso(expires)),
    });
    std::fs::write(token_path(account), file.to_string()).map_err(|e| e.to_string())?;
    reply(
        &mut stream,
        "Vesper is connected to Google. You can close this tab.",
    );
    Ok(format!(
        "Google connected for {}.",
        account.unwrap_or("primary")
    ))
}

// ---- tasks (reminders) -----------------------------------------------------

pub struct Reminder {
    pub title: String,
    // YYYY-MM-DD; every due date is stored as T00:00:00.000Z.
    pub due: String,
}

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

fn to_reminders(mut tasks: Vec<Value>) -> Vec<Reminder> {
    tasks.sort_by(|a, b| due_date(a).cmp(due_date(b)));
    tasks
        .iter()
        .map(|t| Reminder {
            title: t["title"].as_str().unwrap_or("(reminder)").to_string(),
            due: due_date(t).to_string(),
        })
        .collect()
}

// Due from the start of today (UTC) through `days` from now.
pub fn reminders(days: i64) -> Result<Vec<Reminder>, String> {
    let now = epoch_now();
    let today = &iso(now)[..10];
    let query = [
        ("dueMin", format!("{today}T00:00:00.000Z")),
        ("dueMax", format!("{}.000Z", iso(now + days * 86_400))),
    ];
    Ok(to_reminders(open_tasks(&query)?))
}

// Open reminders at or past their due date. dueMax reaches into tomorrow because the
// Tasks API compares whole days.
pub fn due_reminders() -> Result<Vec<Reminder>, String> {
    let tomorrow = add_days(&iso(epoch_now())[..10], 1).unwrap_or_default();
    Ok(to_reminders(open_tasks(&[(
        "dueMax",
        format!("{tomorrow}T00:00:00.000Z"),
    )])?))
}

pub fn upcoming_reminders(days: i64) -> String {
    match reminders(days) {
        Err(e) => format!("Reminders unavailable: {e}"),
        Ok(list) if list.is_empty() => format!("No reminders due in the next {days} day(s)."),
        Ok(list) => {
            let mut lines = vec![format!(
                "{} reminder(s) due in the next {days} day(s):",
                list.len()
            )];
            for r in list.iter().take(LIST_SHOWN) {
                lines.push(format!("  {}: {}", r.due, r.title));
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
    pub id: String,
    pub from: String,
    pub subject: String,
    pub date: String,
    pub snippet: String,
}

pub fn recent_emails(account: Option<&str>, days: i64, max: usize) -> Result<Vec<Email>, String> {
    let listed = get_as(
        account,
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
    ids.into_iter()
        .map(|id| {
            let msg = get_as(
                account,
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
                id,
            })
        })
        .collect()
}

// Full plain-text body of one message (job-alert digests list postings in the body).
pub fn email_body(account: Option<&str>, id: &str) -> Result<String, String> {
    let msg = get_as(
        account,
        &format!("{GMAIL}/{id}"),
        &[("format", "full".into())],
    )?;
    let mut plain = Vec::new();
    let mut html = Vec::new();
    let mut stack = vec![msg["payload"].clone()];
    while let Some(part) = stack.pop() {
        if let Some(children) = part["parts"].as_array() {
            stack.extend(children.iter().rev().cloned());
        }
        let Some(data) = part["body"]["data"].as_str() else {
            continue;
        };
        let text = String::from_utf8_lossy(&base64url(data)).into_owned();
        match part["mimeType"].as_str() {
            Some("text/plain") => plain.push(text),
            Some("text/html") => html.push(text),
            _ => {}
        }
    }
    Ok(if plain.is_empty() {
        html.join("\n")
    } else {
        plain.join("\n")
    })
}

fn base64url(data: &str) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'-' | b'+' => Some(62),
        b'_' | b'/' => Some(63),
        _ => None,
    };
    let sextets: Vec<u8> = data.bytes().filter_map(value).collect();
    sextets
        .chunks(4)
        .flat_map(|c| {
            let n = c.iter().fold(0u32, |acc, &s| acc << 6 | u32::from(s)) << (6 * (4 - c.len()));
            let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
            bytes.into_iter().take(c.len().saturating_sub(1))
        })
        .collect()
}

pub fn is_urgent(e: &Email) -> bool {
    let (subject, snippet) = (e.subject.to_lowercase(), e.snippet.to_lowercase());
    URGENT_KEYWORDS
        .iter()
        .any(|k| subject.contains(k) || snippet.contains(k))
}

pub fn triage_inbox(days: i64) -> String {
    match recent_emails(None, days, 50) {
        Ok(emails) => triage(&emails, days),
        Err(e) => format!("Gmail unavailable: {e}"),
    }
}

pub fn triage(emails: &[Email], days: i64) -> String {
    if emails.is_empty() {
        return format!("No emails in the last {days} day(s).");
    }
    let flagged = emails.iter().filter(|e| is_urgent(e)).count();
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
        let flag = if is_urgent(e) { "!" } else { " " };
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
    match recent_emails(None, days, 30) {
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
    use crate::clock::days_from_civil;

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
            id: "x".into(),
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

    #[test]
    fn oauth_callback_checks_state_and_decodes_code() {
        let line = "GET /?state=abc&code=4%2F0AQl%2Bx&scope=x HTTP/1.1";
        assert_eq!(callback_code(line, "abc"), Ok("4/0AQl+x".to_string()));
        assert!(callback_code(line, "other").is_err());
        assert!(callback_code("GET /?error=access_denied&state=abc HTTP/1.1", "abc").is_err());
        assert_eq!(percent_decode("a%20b+c%2F"), "a b c/");
    }

    #[test]
    fn base64url_decodes_gmail_bodies() {
        assert_eq!(base64url("SGVsbG8sIHdvcmxkIQ"), b"Hello, world!");
        assert_eq!(base64url("YQ"), b"a");
        assert_eq!(base64url("-_8"), vec![0xfb, 0xff]);
    }

    // Read-only call against the real calendar: cargo test -- --ignored
    #[test]
    #[ignore]
    fn reads_the_real_calendar() {
        let out = upcoming_events(7);
        assert!(!out.starts_with("Calendar unavailable"), "{out}");
    }
}
