use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use serde_json::{Value, json};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const EXITED: &str = "brain process exited";

#[derive(Debug, PartialEq)]
pub enum BrainEvent {
    // A new assistant message (e.g. the reply after a tool call) starts.
    NewMessage,
    Delta(String),
    // A tool call starts (its name, e.g. mcp__vesper__read_note).
    Tool(String),
    Done(Usage),
    Error(String),
}

#[derive(Debug, PartialEq)]
pub struct Usage {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cost: f64,
}

// Text arrives only as stream deltas; the full "assistant" lines repeat it, so they're ignored.
pub fn parse_line(line: &str) -> Option<BrainEvent> {
    let v: Value = serde_json::from_str(line).ok()?;
    match v["type"].as_str()? {
        "stream_event" => {
            let event = &v["event"];
            match event["type"].as_str()? {
                "message_start" => Some(BrainEvent::NewMessage),
                "content_block_start" if event["content_block"]["type"] == "tool_use" => Some(
                    BrainEvent::Tool(event["content_block"]["name"].as_str()?.to_string()),
                ),
                "content_block_delta" if event["delta"]["type"] == "text_delta" => Some(
                    BrainEvent::Delta(event["delta"]["text"].as_str()?.to_string()),
                ),
                _ => None,
            }
        }
        "result" if v["is_error"] == true => Some(BrainEvent::Error(
            v["result"].as_str().unwrap_or("unknown error").to_string(),
        )),
        "result" => {
            let usage = &v["usage"];
            let tokens = |k: &str| usage[k].as_u64().unwrap_or(0);
            Some(BrainEvent::Done(Usage {
                model: v["modelUsage"]
                    .as_object()
                    .and_then(|m| m.keys().next().cloned())
                    .unwrap_or_else(|| "claude".into()),
                input: tokens("input_tokens")
                    + tokens("cache_creation_input_tokens")
                    + tokens("cache_read_input_tokens"),
                output: tokens("output_tokens"),
                cost: v["total_cost_usd"].as_f64().unwrap_or(0.0),
            }))
        }
        _ => None,
    }
}

pub struct Brain {
    stdin: ChildStdin,
    child: Child,
}

impl Brain {
    pub fn spawn(
        system: &str,
        mcp_config: &str,
        cwd: &Path,
        model: Option<&str>,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<(Brain, Receiver<BrainEvent>)> {
        // A file, not an argument: with memory context the prompt can near Windows' 32k command-line cap.
        let system_file = cwd.join("system.md");
        std::fs::write(&system_file, system)?;
        let mut command = Command::new("claude");
        if let Some(model) = model {
            command.args(["--model", model]);
        }
        let mut child = command
            .args(["-p", "--verbose", "--include-partial-messages"])
            .args([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            // Keeps the user's Claude Code hooks, plugins and MCP servers out of Vesper's brain;
            // --bare would too, but it drops the Max-plan login.
            .args(["--setting-sources", "project", "--strict-mcp-config"])
            .args(["--mcp-config", mcp_config])
            .args(["--tools", "WebSearch"])
            // Gated tools still ask through the app's approval card and deny on timeout;
            // pre-approving here only skips the CLI's own prompt.
            .args(["--allowedTools", "WebSearch", "mcp__vesper__*"])
            .arg("--system-prompt-file")
            .arg(&system_file)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(event) = parse_line(&line) {
                    if tx.send(event).is_err() {
                        return;
                    }
                    wake();
                }
            }
            let _ = tx.send(BrainEvent::Error(EXITED.into()));
            wake();
        });
        Ok((Brain { stdin, child }, rx))
    }

    pub fn send(&mut self, text: &str) -> io::Result<()> {
        let msg = json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": text }] }
        });
        writeln!(self.stdin, "{msg}")?;
        self.stdin.flush()
    }
}

// A brain is never left running behind its owner (a restart, or a finished ambient look).
impl Drop for Brain {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

// One stateless message with arbitrary content blocks (screenshots for screen read).
pub fn one_shot_content(system: &str, content: Value) -> io::Result<String> {
    let dir = crate::data_dir().join("brain");
    std::fs::create_dir_all(&dir)?;
    let system_file = dir.join("one_shot_vision.md");
    std::fs::write(&system_file, system)?;
    let mut child = Command::new("claude")
        .args([
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ])
        .args(["--include-partial-messages", "--tools", ""])
        .args([
            "--setting-sources",
            "project",
            "--strict-mcp-config",
            "--no-session-persistence",
        ])
        .arg("--system-prompt-file")
        .arg(&system_file)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let message = json!({"type": "user", "message": {"role": "user", "content": content}});
    {
        let mut stdin = child.stdin.take().expect("stdin is piped");
        writeln!(stdin, "{message}")?;
    }
    let mut answer = String::new();
    let stdout = child.stdout.take().expect("stdout is piped");
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        match parse_line(&line) {
            Some(BrainEvent::Delta(text)) => answer.push_str(&text),
            Some(BrainEvent::Error(e)) => return Err(io::Error::other(e)),
            Some(BrainEvent::Done(_)) => break,
            _ => {}
        }
    }
    let _ = child.kill();
    Ok(answer.trim().to_string())
}

// A single stateless call (no tools, no session), e.g. distilling the day's conversation.
pub fn one_shot(system: &str, prompt: &str, model: &str) -> io::Result<String> {
    let dir = crate::data_dir().join("brain");
    std::fs::create_dir_all(&dir)?;
    let system_file = dir.join("one_shot_system.md");
    std::fs::write(&system_file, system)?;
    let mut child = Command::new("claude")
        .args([
            "-p",
            "--output-format",
            "text",
            "--model",
            model,
            "--tools",
            "",
        ])
        .args([
            "--setting-sources",
            "project",
            "--strict-mcp-config",
            "--no-session-persistence",
        ])
        .arg("--system-prompt-file")
        .arg(&system_file)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(prompt.as_bytes())?;
    let output = child.wait_with_output()?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_calls_surface_by_name() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"mcp__vesper__read_note","input":{}}}}"#;
        assert_eq!(
            parse_line(line),
            Some(BrainEvent::Tool("mcp__vesper__read_note".into()))
        );
    }

    #[test]
    fn parse_line_maps_cli_stream_json() {
        let start = r#"{"type":"stream_event","event":{"type":"message_start","message":{"model":"claude-haiku-4-5"}}}"#;
        assert_eq!(parse_line(start), Some(BrainEvent::NewMessage));
        let delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"one two"}}}"#;
        assert_eq!(parse_line(delta), Some(BrainEvent::Delta("one two".into())));
        let thinking = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}}"#;
        assert_eq!(parse_line(thinking), None);
        let full =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"one two"}]}}"#;
        assert_eq!(parse_line(full), None);
        let done = r#"{"type":"result","subtype":"success","is_error":false,"result":"Hi","total_cost_usd":0.0009,"usage":{"input_tokens":674,"cache_creation_input_tokens":10,"cache_read_input_tokens":5,"output_tokens":50},"modelUsage":{"claude-haiku-4-5":{}}}"#;
        assert_eq!(
            parse_line(done),
            Some(BrainEvent::Done(Usage {
                model: "claude-haiku-4-5".into(),
                input: 689,
                output: 50,
                cost: 0.0009
            }))
        );
        let failed = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}"#;
        assert_eq!(
            parse_line(failed),
            Some(BrainEvent::Error(
                "Not logged in · Please run /login".into()
            ))
        );
        assert_eq!(parse_line(r#"{"type":"system","subtype":"init"}"#), None);
        assert_eq!(parse_line("not json"), None);
    }
}
