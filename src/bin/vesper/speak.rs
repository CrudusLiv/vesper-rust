use std::sync::mpsc::{self, Sender};
use std::thread;

use windows::Win32::Media::Speech::{
    ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SpVoice,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::{HSTRING, PCWSTR};

pub enum Say {
    Text(String),
    Stop,
}

// ponytail: Windows' built-in SAPI voice, zero extra crates; swap the engine here
// (Chatterbox, Kokoro, ...) once the user picks one.
pub fn spawn() -> Result<Sender<Say>, String> {
    let (tx, rx) = mpsc::channel::<Say>();
    let (ready_tx, ready_rx) = mpsc::channel();
    // COM objects belong to the thread that created them, so the voice lives and dies here.
    thread::spawn(move || {
        let voice = match open_voice() {
            Ok(voice) => {
                let _ = ready_tx.send(Ok(()));
                voice
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };
        for say in rx {
            let _ = unsafe {
                match say {
                    Say::Text(text) => voice.Speak(
                        &HSTRING::from(speakable(&text)),
                        (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32,
                        None,
                    ),
                    Say::Stop => voice.Speak(PCWSTR::null(), SPF_PURGEBEFORESPEAK.0 as u32, None),
                }
            };
        }
    });
    ready_rx.recv().map_err(|e| e.to_string())?.map(|()| tx)
}

fn open_voice() -> Result<ISpVoice, String> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|e| e.to_string())?;
        CoCreateInstance(&SpVoice, None, CLSCTX_ALL).map_err(|e| e.to_string())
    }
}

pub fn speakable(text: &str) -> String {
    let mut plain = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let link = rest[open..]
            .find("](")
            .map(|i| open + i)
            .and_then(|close| rest[close..].find(')').map(|i| (close, close + i)));
        match link {
            Some((close, end)) => {
                plain.push_str(&rest[..open]);
                plain.push_str(&rest[open + 1..close]);
                rest = &rest[end + 1..];
            }
            None => {
                plain.push_str(&rest[..=open]);
                rest = &rest[open + 1..];
            }
        }
    }
    plain.push_str(rest);
    plain
        .split_whitespace()
        .map(|word| word.trim_matches(|c| matches!(c, '*' | '#' | '`' | '_')))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speakable_strips_markdown_and_links() {
        assert_eq!(
            speakable("## Today\n**Two** things: `cargo` and [the docs](https://x.y/z)."),
            "Today Two things: cargo and the docs."
        );
        assert_eq!(speakable("plain text"), "plain text");
    }
}
