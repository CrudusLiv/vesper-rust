// Python Vesper's ui_server.py: serves orb.html and its /cmd API, and pushes live events over /ws.
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};

use crate::clock::{self, Local};
use crate::{config, finance, google, heartbeat, jobs, vault};

// Fixed so the page keeps its origin (and localStorage) across restarts; Python's is 7070.
const PORT: u16 = 7171;
const MAX_BODY: usize = 1 << 20;

pub enum Cmd {
    Input(String),
    Confirm(String, bool),
    HideBar,
    ExpandBar,
    // Put this text on the clipboard; with `true`, also paste it over the selection it came from.
    BarPaste(String, bool),
}

enum Hub {
    Client(Box<WebSocket<TcpStream>>),
    Event(String),
}

#[derive(Clone)]
pub struct Server {
    pub port: u16,
    hub: Sender<Hub>,
}

struct Shared {
    port: u16,
    token: String,
    conversation: Arc<Mutex<Vec<heartbeat::Turn>>>,
    on_cmd: Box<dyn Fn(Cmd) + Send + Sync>,
    hub: Sender<Hub>,
}

impl Server {
    pub fn start(
        conversation: Arc<Mutex<Vec<heartbeat::Turn>>>,
        on_cmd: impl Fn(Cmd) + Send + Sync + 'static,
    ) -> std::io::Result<Server> {
        let listener =
            TcpListener::bind(("127.0.0.1", PORT)).or_else(|_| TcpListener::bind("127.0.0.1:0"))?;
        let port = listener.local_addr()?.port();
        let (hub, rx) = mpsc::channel();
        thread::spawn(move || run_hub(rx));
        let shared = Arc::new(Shared {
            port,
            token: new_token(),
            conversation,
            on_cmd: Box::new(on_cmd),
            hub: hub.clone(),
        });
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let shared = Arc::clone(&shared);
                thread::spawn(move || handle(stream, &shared));
            }
        });
        Ok(Server { port, hub })
    }

    pub fn post(&self, event: Value) {
        let _ = self.hub.send(Hub::Event(event.to_string()));
    }
}

// 128 bits from std's per-process random hasher keys; no crate needed for a loopback session token.
fn new_token() -> String {
    let a = RandomState::new().hash_one(std::process::id());
    let b = RandomState::new().hash_one(std::time::SystemTime::now());
    format!("{a:016x}{b:016x}")
}

fn would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if io.kind() == ErrorKind::WouldBlock)
}

// One thread owns every socket: broadcasts events and drains the page's keep-alive pings.
fn run_hub(rx: Receiver<Hub>) {
    let mut clients: Vec<Box<WebSocket<TcpStream>>> = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Hub::Client(ws)) => clients.push(ws),
            Ok(Hub::Event(text)) => {
                clients.retain_mut(|ws| match ws.send(Message::text(text.clone())) {
                    Ok(()) => true,
                    Err(e) => would_block(&e),
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        clients.retain_mut(|ws| {
            loop {
                match ws.read() {
                    Ok(_) => continue,
                    Err(e) if would_block(&e) => {
                        break match ws.flush() {
                            Ok(()) => true,
                            Err(e) => would_block(&e),
                        };
                    }
                    Err(_) => break false,
                }
            }
        });
    }
}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Value,
}

fn handle(stream: TcpStream, shared: &Shared) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let Some(request) = read_request(&mut BufReader::new(read_half)) else {
        return;
    };
    let host = request
        .headers
        .get("host")
        .map(String::as_str)
        .unwrap_or("");
    // DNS rebinding: a page on another name resolving to 127.0.0.1 must not reach this API.
    if host != format!("127.0.0.1:{}", shared.port) && host != format!("localhost:{}", shared.port)
    {
        return respond(stream, 403, "text/plain", b"forbidden".to_vec());
    }
    if request.path == "/ws" {
        return upgrade(stream, &request, shared);
    }
    let token_ok = request.headers.get("x-vesper-token") == Some(&shared.token);
    if request.method == "POST" && !token_ok {
        return respond_json(
            stream,
            401,
            json!({"error": "missing or invalid session token"}),
        );
    }
    if request.path == "/" {
        return respond(
            stream,
            200,
            "text/html; charset=utf-8",
            index(&shared.token).into_bytes(),
        );
    }
    if request.path == "/bar" {
        let page = std::fs::read_to_string(ui_dir().join("bar.html"))
            .unwrap_or_else(|e| format!("bar.html missing: {e}"))
            .replace("__VESPER_TOKEN__", &shared.token);
        return respond(stream, 200, "text/html; charset=utf-8", page.into_bytes());
    }
    if request.path == "/cmd/icon" {
        let target = request
            .query
            .get("target")
            .map(String::as_str)
            .unwrap_or("");
        return match crate::apps::icon_png(target) {
            Some(png) => respond(stream, 200, "image/png", png),
            None => respond_json(stream, 404, json!({"error": "icon not found"})),
        };
    }
    if let Some(rel) = request.path.strip_prefix("/static/") {
        return match static_file(rel) {
            Some((bytes, kind)) => respond(stream, 200, kind, bytes),
            None => respond(stream, 404, "text/plain", b"not found".to_vec()),
        };
    }
    let (status, body) = route(&request, shared);
    respond_json(stream, status, body);
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers = HashMap::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((k, v)) = header.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
    if length > MAX_BODY {
        return None;
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let query = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_string(), google::percent_decode(v)))
        .collect();
    Some(Request {
        method,
        path: path.to_string(),
        query,
        headers,
        body: serde_json::from_slice(&body).unwrap_or_default(),
    })
}

fn respond(mut stream: TcpStream, status: u16, kind: &str, body: Vec<u8>) {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        if status < 400 { "OK" } else { "Error" },
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
}

fn respond_json(stream: TcpStream, status: u16, body: Value) {
    respond(
        stream,
        status,
        "application/json",
        body.to_string().into_bytes(),
    );
}

fn upgrade(mut stream: TcpStream, request: &Request, shared: &Shared) {
    let Some(key) = request.headers.get("sec-websocket-key") else {
        return respond(stream, 400, "text/plain", b"not a websocket".to_vec());
    };
    if request.query.get("t") != Some(&shared.token) {
        return respond(stream, 401, "text/plain", b"bad token".to_vec());
    }
    let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if stream.write_all(head.as_bytes()).is_err() || stream.set_nonblocking(true).is_err() {
        return;
    }
    let ws = WebSocket::from_raw_socket(stream, Role::Server, None);
    let _ = shared.hub.send(Hub::Client(Box::new(ws)));
}

// The source checkout's ui/ wins when it exists (a dev build, so edits show without a rebuild);
// installed copies don't have that folder and use the one shipped beside the exe.
pub fn ui_dir() -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("ui")))
        .filter(|d| d.is_dir());
    if source.is_dir() {
        source
    } else {
        beside_exe.unwrap_or(source)
    }
}

fn static_file(rel: &str) -> Option<(Vec<u8>, &'static str)> {
    let rel = google::percent_decode(rel);
    let path = Path::new(&rel);
    if !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let kind = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "glb" => "model/gltf-binary",
        _ => "application/octet-stream",
    };
    Some((std::fs::read(ui_dir().join(path)).ok()?, kind))
}

fn index(token: &str) -> String {
    let conf = config::load();
    let text = |key: &str, default: &str| conf[key].as_str().unwrap_or(default).to_string();
    let face = Path::new(conf["ui_face_png_path"].as_str().unwrap_or("").trim())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "vesper.png".into());
    let mut mode = text("ui_render_mode", "ascii");
    // Missing face art degrades to the orb, as in Python.
    if !matches!(mode.as_str(), "face" | "ascii") || !ui_dir().join("face").join(&face).is_file() {
        mode = "orb".into();
    }
    let hotkeys = json!({
        "dock": text("ui_dock_hotkey", "right"),
        "undock": text("ui_undock_hotkey", "left"),
        "confirmYes": text("ui_confirm_yes_hotkey", "y"),
        "confirmNo": text("ui_confirm_no_hotkey", "n"),
    });
    std::fs::read_to_string(ui_dir().join("orb.html"))
        .unwrap_or_else(|e| format!("orb.html missing from {}: {e}", ui_dir().display()))
        .replace("__VESPER_RENDER_MODE__", &mode)
        .replace("__VESPER_FACE_URL__", &format!("/static/face/{face}"))
        .replace("__VESPER_FACE_MODE__", &text("ui_face_mode", "points"))
        .replace(
            "__VESPER_FACE_POINTS__",
            &conf["ui_face_point_count"]
                .as_i64()
                .unwrap_or(40000)
                .to_string(),
        )
        .replace("__VESPER_HOTKEYS__", &hotkeys.to_string())
        .replace("__VESPER_TOKEN__", token)
}

fn route(request: &Request, shared: &Shared) -> (u16, Value) {
    let q = |key: &str| request.query.get(key).map(String::as_str).unwrap_or("");
    let body = &request.body;
    let conf = config::load();
    let vault = config::vault_dir(&conf);
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/input") => {
            let text = body["text"].as_str().unwrap_or("").trim().to_string();
            if text.is_empty() {
                return (400, json!({"error": "empty text"}));
            }
            (shared.on_cmd)(Cmd::Input(text));
            (202, json!({}))
        }
        ("POST", "/cmd/bar/expand") => {
            (shared.on_cmd)(Cmd::ExpandBar);
            (200, json!({"ok": true}))
        }
        ("POST", "/cmd/bar/paste") => {
            let text = body["text"].as_str().unwrap_or("").to_string();
            if text.is_empty() {
                return (400, json!({"error": "empty text"}));
            }
            (shared.on_cmd)(Cmd::BarPaste(
                text,
                body["replace"].as_bool().unwrap_or(false),
            ));
            (200, json!({"ok": true}))
        }
        ("POST", "/cmd/bar/hide") => {
            (shared.on_cmd)(Cmd::HideBar);
            (200, json!({"ok": true}))
        }
        ("POST", "/cmd/confirm") => {
            let id = body["id"].as_str().unwrap_or("").to_string();
            (shared.on_cmd)(Cmd::Confirm(id, body["approve"].as_bool().unwrap_or(false)));
            (200, json!({"ok": true}))
        }
        ("GET", "/cmd/capabilities") => (200, json!({"vault": vault.is_some(), "scripts": true})),
        ("GET", "/cmd/boot-checks") => {
            let checks: Vec<Value> = crate::boot_problems()
                .into_iter()
                .enumerate()
                .map(|(i, problem)| json!({"id": i, "label": problem, "detail": "", "status": "fail"}))
                .collect();
            (200, json!({ "checks": checks }))
        }
        ("GET", "/cmd/finance") => {
            let Some(vault) = vault else {
                return (500, json!({"error": "no vault configured"}));
            };
            let month = &Local::now().today()[..7];
            let text = std::fs::read_to_string(vault.join(format!("finance/{month}.md")))
                .unwrap_or_default();
            let summary = text
                .split("## Summary")
                .nth(1)
                .and_then(|s| s.split("\n## ").next())
                .map(str::trim)
                .unwrap_or("");
            (
                200,
                json!({"summary": summary, "empty": summary.is_empty()}),
            )
        }
        ("POST", "/cmd/finance") => {
            log_expense(vault.as_deref(), body["entry"].as_str().unwrap_or(""))
        }
        ("GET", "/cmd/llm/status") => (
            200,
            json!({"backend": "claude cli", "model": "", "available": true}),
        ),
        ("GET", "/cmd/llm/detect") => (200, json!({"detected": "claude cli"})),
        ("GET", "/cmd/heartbeat/status") => (200, heartbeat_status()),
        ("GET", "/cmd/jobs/list") => (200, json!({"jobs": jobs::load_jobs(&jobs::jobs_path())})),
        ("POST", "/cmd/jobs/update") => {
            let status = body["status"].as_str().unwrap_or("");
            if !["new", "drafted", "applied", "dismissed"].contains(&status) {
                return (400, json!({"error": format!("invalid status '{status}'")}));
            }
            let path = jobs::jobs_path();
            let mut rows = jobs::load_jobs(&path);
            let Some(row) = rows.iter_mut().find(|r| r["id"] == body["id"]) else {
                return (404, json!({"error": "unknown job id"}));
            };
            row["status"] = status.into();
            jobs::save_jobs(&path, &rows);
            (200, json!({"ok": true}))
        }
        ("POST", "/cmd/jobs/draft") => {
            let job = jobs::load_jobs(&jobs::jobs_path())
                .into_iter()
                .find(|r| r["id"] == body["id"]);
            match job
                .ok_or_else(|| "unknown job id".to_string())
                .and_then(|j| draft_application(&j))
            {
                Ok(name) => (200, json!({"ok": true, "name": name})),
                Err(e) => (400, json!({"ok": false, "error": e})),
            }
        }
        ("GET", "/cmd/calendar") => {
            let days = q("days").parse().unwrap_or(7);
            let back = q("days_back").parse().unwrap_or(0);
            match google::events(days, 500, back) {
                Ok(events) => {
                    let events: Vec<Value> = events
                        .iter()
                        .map(|e| json!({"summary": e.summary, "start": e.start}))
                        .collect();
                    (200, json!({ "events": events }))
                }
                Err(e) => (200, json!({"error": e, "events": []})),
            }
        }
        ("GET", "/cmd/reminders") => {
            let upcoming = match google::reminders(7) {
                Ok(list) => list,
                Err(e) => return (200, json!({"error": e, "reminders": []})),
            };
            // Overdue ones fall outside the 7-day window, so merge them back in.
            let mut all = google::due_reminders().unwrap_or_default();
            for r in upcoming {
                if !all.iter().any(|o| o.title == r.title && o.due == r.due) {
                    all.push(r);
                }
            }
            all.sort_by(|a, b| a.due.cmp(&b.due));
            let reminders: Vec<Value> = all
                .iter()
                .map(|r| json!({"title": r.title, "due": r.due}))
                .collect();
            (200, json!({ "reminders": reminders }))
        }
        ("GET", "/cmd/google/status") => {
            let accounts: Vec<Value> = google::accounts()
                .into_iter()
                .map(|account| {
                    let (dead, detail) = match google::auth(account.as_deref()) {
                        google::Auth::Token(_) => (false, String::new()),
                        google::Auth::Dead => (true, "sign-in expired".into()),
                        google::Auth::Unavailable(e) => (false, e),
                    };
                    json!({
                        "account": account.unwrap_or_else(|| "primary".into()),
                        "needs_reconnect": dead,
                        "detail": detail,
                    })
                })
                .collect();
            (200, json!({ "accounts": accounts }))
        }
        ("POST", "/cmd/google/reconnect") => {
            let account = body["account"].as_str().unwrap_or("primary");
            let label = (account != "primary").then_some(account);
            match google::reconnect(label) {
                Ok(_) => (200, json!({"ok": true, "account": account})),
                Err(e) => (200, json!({"ok": false, "account": account, "error": e})),
            }
        }
        ("GET", "/cmd/tasks") => {
            let Some(vault) = vault else {
                return (
                    200,
                    json!({"tasks": [], "source": null, "vault_configured": false}),
                );
            };
            let path = vault.join("DEADLINES.md");
            let tasks: Vec<Value> = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .filter_map(checkbox)
                .map(|(done, text)| json!({"done": done, "text": text}))
                .collect();
            (
                200,
                json!({"tasks": tasks, "source": path, "vault_configured": true}),
            )
        }
        ("GET", "/cmd/drafts") => list_dir(vault.as_deref(), "drafts/active", q("dir")),
        ("GET", "/cmd/drafts/content") => read_in(vault.as_deref(), "drafts/active", q("name")),
        ("GET", "/cmd/scratch") => list_dir(vault.as_deref(), "scratch", q("dir")),
        ("GET", "/cmd/scratch/content") => read_in(vault.as_deref(), "scratch", q("path")),
        ("GET", "/cmd/weather") => weather(conf["city"].as_str().unwrap_or("").trim()),
        ("GET", "/cmd/settings") => {
            let mut conf = conf;
            conf["wake_trained"] = json!(crate::wakeword::Model::load().is_some());
            (200, conf)
        }
        ("POST", "/cmd/settings") => {
            let key = body["key"].as_str().unwrap_or("");
            // Not a stored setting: the Settings button that erases the enrolled voice templates.
            if key == "wake_forget" {
                crate::wakeword::forget();
                return (200, json!({"ok": true, "key": key}));
            }
            if !SETTINGS_ALLOWED.contains(&key) {
                return (400, json!({"error": format!("key '{key}' not patchable")}));
            }
            match save_setting(key, &body["value"]) {
                Ok(()) => (200, json!({"ok": true, "key": key, "value": body["value"]})),
                Err(e) => (500, json!({ "error": e })),
            }
        }
        ("GET", "/cmd/pc-control/apps") => {
            let apps: Vec<Value> = crate::apps::discover()
                .iter()
                .map(|(name, target)| json!({"name": name, "target": target}))
                .collect();
            (200, json!({ "apps": apps }))
        }
        ("GET", "/cmd/notices") => {
            let mut notices = read_jsonl(&heartbeat::notices_path());
            let start = notices.len().saturating_sub(50);
            notices.drain(..start);
            notices.reverse();
            (200, json!({ "notices": notices }))
        }
        ("POST", "/cmd/notices/dismiss") => dismiss_notices(body, &shared.hub),
        ("GET", "/cmd/killswitch") => (200, json!({"paused": config::paused()})),
        ("POST", "/cmd/killswitch") => {
            let paused = body["paused"].as_bool().unwrap_or(false);
            config::set_paused(paused);
            let event = json!({"type": "killswitch", "paused": paused});
            let _ = shared.hub.send(Hub::Event(event.to_string()));
            (200, json!({ "paused": paused }))
        }
        ("GET", "/cmd/usage") => (200, usage()),
        ("GET", "/cmd/history") => {
            let n = q("n").parse().unwrap_or(50);
            let messages: Vec<Value> = shared
                .conversation
                .lock()
                .map(|turns| {
                    let start = turns.len().saturating_sub(n);
                    turns[start..]
                        .iter()
                        .map(|t| json!({"role": t.role, "content": t.text}))
                        .collect()
                })
                .unwrap_or_default();
            (200, json!({ "messages": messages }))
        }
        _ => (404, json!({"error": "not found"})),
    }
}

// Python's settings whitelist: the keys the orb's Cfg tab may change.
const SETTINGS_ALLOWED: &[&str] = &[
    "user_name",
    "timezone_offset_hours",
    "city",
    "vault_path",
    "tts_engine",
    "tts_voice",
    "tts_chatterbox_device",
    "tts_chatterbox_voice_path",
    "elevenlabs_voice_id",
    "elevenlabs_batch_chars",
    "stt_beam_size",
    "stt_vad_filter",
    "stt_language",
    "llm_backend",
    "llm_ollama_model",
    "llm_lmstudio_model",
    "llm_anthropic_model",
    "heartbeat_interval_minutes",
    "ui_port",
    "quiet_hours_start",
    "quiet_hours_end",
    "proactive_tts",
    "confirm_timeout_seconds",
    "stream_replies",
    "catchup_briefing",
    "clap_enabled",
    "clap_threshold",
    "activity_awareness_enabled",
    "silence_when_running",
    "downloads_triage_enabled",
    "job_alerts_enabled",
    "job_alert_senders",
    "job_alert_lookback_days",
    "job_alert_account",
    "pc_control_apps",
    "ptt_key",
    "audio_duck_enabled",
    "audio_duck_percent",
    "speaking_popup_enabled",
    "speaking_popup_corner",
    "ui_dock_hotkey",
    "ui_undock_hotkey",
    "ui_confirm_yes_hotkey",
    "ui_confirm_no_hotkey",
    "ui_toggle_hotkey",
    "quickbar_hotkey",
    "selection_hotkey",
    "cursor_orb",
    "screen_memory",
    "screen_memory_minutes",
    "screen_memory_days",
    "clipboard_history",
    "wake_word",
    "wake_threshold",
    "wake_train",
    "wake_aliases",
    "wake_forget",
    "phone_webhook_url",
    "phone_after_minutes",
    "discord_user_id",
    "discord_channel_id",
    "discord_voice_replies",
    "auto_update",
    "ui_render_mode",
    "ui_face_mode",
    "ui_face_point_count",
    "ui_face_png_path",
];

// Writes one key into %APPDATA%\Vesper\config.json, keeping everything else; never over a corrupt file.
pub fn save_setting(key: &str, value: &Value) -> Result<(), String> {
    let path = crate::data_dir().join("config.json");
    let mut user: Value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| format!("config.json is unreadable ({e}); fix it first"))?,
        Err(_) => json!({}),
    };
    user[key] = value.clone();
    let text = serde_json::to_string_pretty(&user).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| e.to_string())
}

fn checkbox(line: &str) -> Option<(bool, String)> {
    let rest = line.trim_start().strip_prefix(['-', '*'])?.trim_start();
    let rest = rest.strip_prefix('[')?;
    let mark = rest.chars().next()?;
    let text = rest.get(1..)?.strip_prefix(']')?;
    if !matches!(mark, ' ' | 'x' | 'X') || !text.starts_with(char::is_whitespace) {
        return None;
    }
    Some((mark != ' ', text.trim().to_string()))
}

// "50 food lunch" or "RM12.5 transport grab home", like Python's finance parser.
fn log_expense(vault: Option<&Path>, entry: &str) -> (u16, Value) {
    let Some(vault) = vault else {
        return (500, json!({"error": "no vault configured"}));
    };
    let mut words = entry.split_whitespace();
    let amount = words
        .next()
        .map(|w| w.trim_start_matches("RM").trim_start_matches("rm"))
        .and_then(|w| w.parse::<f64>().ok());
    let Some(amount) = amount.filter(|a| *a > 0.0) else {
        return (
            400,
            json!({"error": "couldn't parse — use: amount category [note]"}),
        );
    };
    let category = words.next().unwrap_or("misc").to_lowercase();
    let note = words.collect::<Vec<_>>().join(" ");
    let t = clock::iso(Local::now().local());
    let stamp = finance::Stamp {
        year: t[..4].parse().unwrap_or(0),
        month: t[5..7].parse().unwrap_or(0),
        day: t[8..10].parse().unwrap_or(0),
        hour: t[11..13].parse().unwrap_or(0),
        minute: t[14..16].parse().unwrap_or(0),
    };
    match finance::log(vault, amount, &category, &note, "expense", &stamp) {
        Ok(message) => (200, json!({ "message": message })),
        Err(e) => (500, json!({ "error": e })),
    }
}

fn list_dir(vault: Option<&Path>, base: &str, dir: &str) -> (u16, Value) {
    let Some(vault) = vault else {
        return (
            500,
            json!({"error": "no vault configured", "entries": [], "dir": dir}),
        );
    };
    let rel = if dir.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{dir}")
    };
    let root = match vault::validate(vault, &rel) {
        Ok(root) => root,
        Err(e) => return (400, json!({"error": e, "entries": [], "dir": dir})),
    };
    let mut entries: Vec<Value> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| json!({"name": e.file_name().to_string_lossy(), "is_dir": e.path().is_dir()}))
        .collect();
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    (200, json!({"entries": entries, "dir": dir}))
}

fn read_in(vault: Option<&Path>, base: &str, name: &str) -> (u16, Value) {
    let Some(vault) = vault else {
        return (500, json!({"error": "no vault configured", "content": ""}));
    };
    (
        200,
        json!({"content": vault::read_note(vault, &format!("{base}/{name}"))}),
    )
}

fn weather(city: &str) -> (u16, Value) {
    if city.is_empty() {
        return (
            400,
            json!({"error": "no city configured — set \"city\" in settings"}),
        );
    }
    let url = format!("https://wttr.in/{}?format=j1", city.replace(' ', "+"));
    let data: Result<Value, String> = crate::http()
        .get(&url)
        .call()
        .map_err(|e| e.to_string())
        .and_then(|mut r| r.body_mut().read_json().map_err(|e| e.to_string()));
    match data {
        Ok(data) => {
            let now = &data["current_condition"][0];
            (
                200,
                json!({
                    "city": city,
                    "temp_c": now["temp_C"],
                    "feels_like_c": now["FeelsLikeC"],
                    "desc": now["weatherDesc"][0]["value"],
                    "humidity": now["humidity"],
                    "wind_kmph": now["windspeedKmph"],
                }),
            )
        }
        Err(e) => (500, json!({ "error": e })),
    }
}

// Python's heartbeat.status_snapshot(): every scheduled task with its cadence and last run.
fn heartbeat_status() -> Value {
    let conf = config::load();
    let runs = heartbeat::LAST_RUN
        .lock()
        .map(|r| r.clone())
        .unwrap_or_default();
    let now = clock::epoch_now();
    let tasks: Vec<Value> = heartbeat::SCHEDULE
        .iter()
        .map(|&(name, default_min, key)| {
            let minutes = key.and_then(|k| conf[k].as_u64()).unwrap_or(default_min) as i64;
            let last = runs.get(name).copied();
            json!({
                "name": name,
                "enabled": true,
                "interval_minutes": minutes,
                "cadence_label": format!("every {minutes}m"),
                "last_run": last.map(|t| format!("{}Z", clock::iso(t))),
                "due_in_seconds": last.map_or(0, |t| (t + minutes * 60 - now).max(0)),
            })
        })
        .collect();
    let proc = heartbeat::BUSY_PROC.lock().ok().and_then(|p| p.clone());
    json!({"busy": heartbeat::BUSY.load(std::sync::atomic::Ordering::Relaxed), "busy_proc": proc, "tasks": tasks})
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn dismiss_notices(body: &Value, hub: &Sender<Hub>) -> (u16, Value) {
    let all = body["all"].as_bool().unwrap_or(false);
    let id = body["id"].as_str().unwrap_or("");
    if !all && id.is_empty() {
        return (400, json!({"error": "id or all required"}));
    }
    let path = heartbeat::notices_path();
    let mut notices = read_jsonl(&path);
    // Legacy rows have no id, so the page sends their ts instead.
    let matches = |n: &Value| all || n["id"] == id || n["ts"] == id;
    let dismissed = if body["delete"].as_bool().unwrap_or(false) {
        let before = notices.len();
        notices.retain(|n| !matches(n));
        before - notices.len()
    } else {
        let mut count = 0;
        for n in notices.iter_mut().filter(|n| matches(n)) {
            if !n["read"].as_bool().unwrap_or(false) {
                count += 1;
            }
            n["read"] = true.into();
        }
        count
    };
    let text: String = notices.iter().map(|n| format!("{n}\n")).collect();
    if let Err(e) = std::fs::write(&path, text) {
        return (500, json!({ "error": e.to_string() }));
    }
    let event = if all {
        json!({"type": "notice_read", "all": true})
    } else {
        json!({"type": "notice_read", "id": id})
    };
    let _ = hub.send(Hub::Event(event.to_string()));
    (200, json!({"ok": true, "dismissed": dismissed}))
}

// Python's usage.summary(): today's and the last 7 days' totals from usage.jsonl.
pub fn usage() -> Value {
    let today = Local::now().today();
    let week_start = clock::add_days(&today, -6).unwrap_or_default();
    let (mut cost, mut input, mut output, mut turns, mut week) = (0.0, 0, 0, 0, 0.0);
    for row in read_jsonl(&crate::data_dir().join("usage.jsonl")) {
        // ts is UTC; close enough to the local day for a tally.
        let day = row["ts"]
            .as_str()
            .unwrap_or("")
            .get(..10)
            .unwrap_or("")
            .to_string();
        let c = row["cost"].as_f64().unwrap_or(0.0);
        if day >= week_start {
            week += c;
        }
        if day == today {
            cost += c;
            turns += 1;
            input += row["in"].as_u64().unwrap_or(0);
            output += row["out"].as_u64().unwrap_or(0);
        }
    }
    json!({
        "today": {"cost_usd": cost, "input_tokens": input, "output_tokens": output, "turns": turns},
        "week": {"cost_usd": week},
    })
}

// Python Vesper's jobs.draft_application: a tailored email from the resume note, saved as a draft.
const DRAFT_SYSTEM: &str = "You write tailored job-application emails. Use only facts from the candidate's resume \
note — never invent experience, employers, dates, or qualifications. Output only the email: a Subject: line, a \
greeting, 2-3 short paragraphs matching the resume to the posting, and a sign-off. No commentary, no placeholders. \
Write like a person, not a language model: no em-dashes, no stock filler phrases (\"I hope this finds you well\", \
\"I'm excited to\", \"furthermore\"), no rhetorical X-Y-and-Z triplets.";

fn slug(text: &str) -> String {
    let dashed: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let joined = dashed
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if joined.is_empty() {
        "job".into()
    } else {
        joined
    }
}

// Returns the draft's file name under drafts/active/.
fn draft_application(job: &Value) -> Result<String, String> {
    let vault = config::vault_dir(&config::load()).ok_or("No vault configured.")?;
    let resume = std::fs::read_to_string(vault.join("profile/RESUME.md")).unwrap_or_default();
    if resume.trim().is_empty() {
        return Err("profile/RESUME.md is missing or empty — fill it in before drafting".into());
    }
    let field = |k: &str| job[k].as_str().unwrap_or("").to_string();
    let remote = if field("remote").is_empty() {
        "unstated".into()
    } else {
        field("remote")
    };
    let prompt = format!(
        "Job posting:\n  Title: {}\n  Company: {}\n  Location: {}\n  Remote: {remote}\n  Link: {}\n\nCandidate resume note:\n{}\n\nWrite the application email for this posting.",
        field("title"),
        field("company"),
        field("location"),
        field("link"),
        resume.trim()
    );
    let text = crate::brain::one_shot(DRAFT_SYSTEM, &prompt, "sonnet")
        .map_err(|e| format!("Draft failed: {e}"))?;
    if text.is_empty() {
        return Err("The brain returned no draft.".into());
    }
    let name = format!("{}-{}.md", slug(&field("company")), slug(&field("title")));
    let result = vault::write_workspace(&vault, &format!("drafts/active/{name}"), &text);
    if !result.starts_with("Wrote") {
        return Err(result);
    }
    let path = jobs::jobs_path();
    let mut rows = jobs::load_jobs(&path);
    for row in rows.iter_mut().filter(|r| r["id"] == job["id"]) {
        row["status"] = "drafted".into();
    }
    jobs::save_jobs(&path, &rows);
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_for_draft_names() {
        assert_eq!(slug("Acme Corp."), "acme-corp");
        assert_eq!(
            slug("Senior Rust Engineer (Remote)"),
            "senior-rust-engineer-remote"
        );
        assert_eq!(slug("!!!"), "job");
    }

    #[test]
    fn deadline_checkboxes_parse_like_python() {
        assert_eq!(checkbox("- [ ] essay"), Some((false, "essay".into())));
        assert_eq!(checkbox("* [x] lab 3"), Some((true, "lab 3".into())));
        assert_eq!(checkbox("  - [X] quiz"), Some((true, "quiz".into())));
        assert_eq!(checkbox("- [] nope"), None);
        assert_eq!(checkbox("plain line"), None);
    }

    #[test]
    fn static_files_stay_inside_the_ui_folder() {
        assert!(static_file("../Cargo.toml").is_none());
        assert!(static_file("..%2FCargo.toml").is_none());
        assert!(static_file("C:/Windows/win.ini").is_none());
        assert!(static_file("three.module.js").is_some());
    }

    // Starts the real server and drives it like the page does.
    #[test]
    fn serves_the_page_and_checks_the_token() {
        let (tx, rx) = mpsc::channel();
        let server = Server::start(Arc::new(Mutex::new(Vec::new())), move |cmd| {
            if let Cmd::Input(text) = cmd {
                let _ = tx.send(text);
            }
        })
        .unwrap();
        let http = |raw: String| {
            let mut s = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
            s.write_all(raw.as_bytes()).unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out
        };
        let host = format!("127.0.0.1:{}", server.port);
        let page = http(format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert!(
            page.starts_with("HTTP/1.1 200"),
            "{}",
            &page[..page.len().min(200)]
        );
        let token = page
            .split("const VESPER_TOKEN = \"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        assert_eq!(token.len(), 32);

        let post = |token: &str| {
            let body = r#"{"text":"hi"}"#;
            http(format!(
                "POST /input HTTP/1.1\r\nHost: {host}\r\nX-Vesper-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ))
        };
        assert!(post("wrong").starts_with("HTTP/1.1 401"));
        assert!(post(token).starts_with("HTTP/1.1 202"));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "hi");

        let rebound = http("GET /cmd/settings HTTP/1.1\r\nHost: evil.example\r\n\r\n".into());
        assert!(rebound.starts_with("HTTP/1.1 403"));

        let socket = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        assert!(tungstenite::client(format!("ws://{host}/ws?t=wrong"), socket).is_err());
        let socket = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let (mut ws, _) = tungstenite::client(format!("ws://{host}/ws?t={token}"), socket).unwrap();
        ws.send(Message::text("ping")).unwrap();
        // The hub may not have registered the socket yet, so keep posting until one arrives.
        let got = (0..25).find_map(|_| {
            server.post(json!({"type": "state", "value": "idle"}));
            ws.read().ok()
        });
        assert_eq!(
            got.unwrap().into_text().unwrap().as_str(),
            r#"{"type":"state","value":"idle"}"#
        );
    }
}
