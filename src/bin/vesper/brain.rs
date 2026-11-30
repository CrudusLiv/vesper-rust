use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use serde_json::{Value, json};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, PartialEq)]
pub enum BrainEvent {
    Text(String),
    Done,
    Error(String),
}

pub fn parse_line(line: &str) -> Option<BrainEvent> {
    let v: Value = serde_json::from_str(line).ok()?;
    match v["type"].as_str()? {
        "assistant" => {
            let text: String = v["message"]["content"]
                .as_array()?
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect();
            (!text.is_empty()).then_some(BrainEvent::Text(text))
        }
        "result" if v["is_error"] == true => Some(BrainEvent::Error(
            v["result"].as_str().unwrap_or("unknown error").to_string(),
        )),
        "result" => Some(BrainEvent::Done),
        _ => None,
    }
}

pub struct Brain {
    stdin: ChildStdin,
    _child: Child,
}

impl Brain {
    pub fn spawn(
        system: &str,
        mcp_config: &str,
        cwd: &Path,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<(Brain, Receiver<BrainEvent>)> {
        let mut child = Command::new("claude")
            .args(["-p", "--verbose"])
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
            // Gated vesper tools (sends, deletes, launches) still ask through Python's own
            // confirm dialog and deny on timeout; pre-approving here only skips the CLI's prompt.
            .args(["--allowedTools", "WebSearch", "mcp__vesper__*"])
            .args(["--system-prompt", system])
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
            let _ = tx.send(BrainEvent::Error("brain process exited".into()));
            wake();
        });
        Ok((
            Brain {
                stdin,
                _child: child,
            },
            rx,
        ))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_line_maps_cli_stream_json() {
        let text = r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":""},{"type":"text","text":"Hi, "},{"type":"text","text":"I'm Vesper."}]}}"#;
        assert_eq!(
            parse_line(text),
            Some(BrainEvent::Text("Hi, I'm Vesper.".into()))
        );
        let thinking_only =
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":""}]}}"#;
        assert_eq!(parse_line(thinking_only), None);
        let done = r#"{"type":"result","subtype":"success","is_error":false,"result":"Hi"}"#;
        assert_eq!(parse_line(done), Some(BrainEvent::Done));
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
