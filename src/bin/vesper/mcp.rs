use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::{Value, json};

use crate::finance::Stamp;
use crate::{config, tools};
use windows::Win32::System::SystemInformation::GetLocalTime;

const APPROVE_PORT_ENV: &str = "VESPER_APPROVE_PORT";
pub const AGENT_ENV: &str = "VESPER_AGENT";

// `vesper.exe --mcp`: claude starts this as a child and speaks JSON-RPC over stdin/stdout.
pub fn serve() {
    let approve = |name: &str, args: &Value| ask_app(name, args);
    let call = |name: &str, args: &Value| {
        // Re-read per call, so config edits and the clock are always current.
        let conf = config::load();
        let t = unsafe { GetLocalTime() };
        let ctx = tools::Ctx {
            agent: std::env::var_os(AGENT_ENV).is_some(),
            vault: config::vault_dir(&conf),
            conf,
            now: Stamp {
                year: t.wYear,
                month: t.wMonth,
                day: t.wDay,
                hour: t.wHour,
                minute: t.wMinute,
            },
        };
        let result = if ctx.agent {
            crate::agent::logged(name, args, ctx.vault.as_deref(), || {
                tools::call(name, args, &ctx, &approve)
            })
        } else {
            tools::call(name, args, &ctx, &approve)
        };
        crate::audit(name, &result);
        result
    };
    let mut out = io::stdout();
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        if let Some(reply) = handle(&line, &call) {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
    }
}

pub fn handle(line: &str, call: &dyn Fn(&str, &Value) -> Result<String, String>) -> Option<Value> {
    let req: Value = serde_json::from_str(line).ok()?;
    let id = req.get("id")?.clone();
    let result = match req["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "vesper", "version": env!("CARGO_PKG_VERSION")},
        }),
        "tools/list" => json!({"tools": tools::list()}),
        "tools/call" => {
            let params = &req["params"];
            let (text, is_error) =
                match call(params["name"].as_str().unwrap_or(""), &params["arguments"]) {
                    Ok(text) => (text, false),
                    Err(text) => (text, true),
                };
            // A screenshot comes back as a PNG data URL; the brain gets it as an image block.
            let content = match text.strip_prefix("data:image/png;base64,") {
                Some(data) if !is_error => {
                    json!({"type": "image", "data": data, "mimeType": "image/png"})
                }
                _ => json!({"type": "text", "text": text}),
            };
            json!({"content": [content], "isError": is_error})
        }
        "ping" => json!({}),
        _ => {
            return Some(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}),
            );
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

// The app owns the window, so approval is asked over a local socket the app opened for us.
fn ask_app(name: &str, args: &Value) -> Result<(), String> {
    let unavailable =
        || "[denied — Vesper's approval prompt isn't reachable; do not retry]".to_string();
    let port: u16 = std::env::var(APPROVE_PORT_ENV)
        .ok()
        .and_then(|p| p.parse().ok())
        .ok_or_else(unavailable)?;
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|_| unavailable())?;
    // The app denies at 30 s; this only guards against the app hanging.
    stream
        .set_read_timeout(Some(Duration::from_secs(40)))
        .map_err(|_| unavailable())?;
    writeln!(stream, "{}", json!({"tool": name, "args": args})).map_err(|_| unavailable())?;
    let mut reply = String::new();
    BufReader::new(stream)
        .read_line(&mut reply)
        .map_err(|_| unavailable())?;
    match serde_json::from_str::<Value>(&reply)
        .ok()
        .and_then(|r| r["outcome"].as_str().map(str::to_string))
        .as_deref()
    {
        Some("approved") => Ok(()),
        Some("paused") => Err("[blocked — Vesper is paused; do not retry until resumed]".into()),
        Some("timeout") => {
            Err("[denied — confirmation timed out; do not retry, mention it needs approval]".into())
        }
        _ => Err("[cancelled by user]".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handle_answers_requests_and_ignores_notifications() {
        let call = |_: &str, _: &Value| Ok::<_, String>("ok".to_string());
        let init = handle(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            &call,
        )
        .unwrap();
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["serverInfo"]["name"], "vesper");

        let tools = handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#, &call).unwrap();
        assert!(
            tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "remember_fact")
        );

        let called = handle(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"x","arguments":{}}}"#, &call).unwrap();
        assert_eq!(
            called["result"],
            json!({"content": [{"type": "text", "text": "ok"}], "isError": false})
        );

        let failing = |_: &str, _: &Value| Err::<String, _>("[cancelled by user]".to_string());
        let denied = handle(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"x"}}"#,
            &failing,
        )
        .unwrap();
        assert_eq!(denied["result"]["isError"], true);

        assert!(
            handle(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                &call
            )
            .is_none()
        );
        assert!(handle("garbage", &call).is_none());
    }
}
