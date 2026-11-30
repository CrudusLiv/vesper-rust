use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WORKER: &str = include_str!("chatterbox_worker.py");

// The user's cloned voice: Chatterbox Turbo is PyTorch-only, so it runs as a small Python worker.
pub struct Chatterbox {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pub rate: u32,
}

impl Chatterbox {
    // Blocks while the model loads (several seconds), so call it from the speech thread.
    pub fn start(device: &str, voice_path: &str) -> Result<Chatterbox, String> {
        let script = crate::data_dir().join("brain").join("chatterbox_worker.py");
        std::fs::create_dir_all(script.parent().unwrap_or(&script)).map_err(|e| e.to_string())?;
        std::fs::write(&script, WORKER).map_err(|e| e.to_string())?;
        let mut child = Command::new("python")
            .arg(&script)
            .args([device, voice_path])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("couldn't start python: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("no stdout")?);
        let ready = read_header(&mut stdout)?;
        let rate = ready["rate"].as_u64().ok_or("chatterbox didn't start")? as u32;
        Ok(Chatterbox {
            child,
            stdin,
            stdout,
            rate,
        })
    }

    pub fn synth(&mut self, text: &str) -> Result<Vec<f32>, String> {
        writeln!(self.stdin, "{}", json!({ "text": text })).map_err(|e| e.to_string())?;
        self.stdin.flush().map_err(|e| e.to_string())?;
        let header = read_header(&mut self.stdout)?;
        let count = header["samples"]
            .as_u64()
            .ok_or("bad reply from chatterbox")? as usize;
        let mut bytes = vec![0u8; count * 4];
        self.stdout
            .read_exact(&mut bytes)
            .map_err(|e| e.to_string())?;
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect())
    }
}

impl Drop for Chatterbox {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn read_header(stdout: &mut BufReader<ChildStdout>) -> Result<Value, String> {
    let mut line = String::new();
    if stdout.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
        return Err("chatterbox worker exited (is chatterbox-tts installed?)".into());
    }
    serde_json::from_str(&line).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Loads the real model with the user's reference clip: cargo test -- --ignored
    #[test]
    #[ignore]
    fn speaks_with_the_cloned_voice() {
        let voice = crate::config::load()["tts_chatterbox_voice_path"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let mut tts = Chatterbox::start("cuda", &voice).unwrap();
        let audio = tts.synth("Hello, I'm Vesper.").unwrap();
        assert!(
            audio.len() > tts.rate as usize / 2,
            "{} samples",
            audio.len()
        );
    }
}
