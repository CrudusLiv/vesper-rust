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

// Splits finished sentences off the front of a streaming reply. A boundary is . ! ? or …
// (optionally closed by a quote/bracket) followed by whitespace, or a newline, as in
// Python Vesper. Pieces shorter than min_chars merge into the next one.
pub fn split_sentences(buf: &str, min_chars: usize) -> (Vec<String>, String) {
    let mut sentences = Vec::new();
    let mut start = 0;
    let mut chars = buf.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let end = match c {
            '\n' => i + 1,
            '.' | '!' | '?' | '…' => {
                let mut end = i + c.len_utf8();
                if let Some(&(j, q)) = chars.peek()
                    && matches!(q, '"' | '\'' | ')' | ']')
                {
                    end = j + q.len_utf8();
                    chars.next();
                }
                match buf[end..].chars().next() {
                    Some(next) if next.is_whitespace() => end,
                    _ => continue,
                }
            }
            _ => continue,
        };
        let piece = buf[start..end].trim();
        if piece.is_empty() {
            start = end;
        } else if piece.chars().count() >= min_chars {
            sentences.push(piece.to_string());
            start = end;
        }
    }
    (sentences, buf[start..].to_string())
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
    fn split_sentences_emits_finished_sentences_only() {
        assert_eq!(
            split_sentences("Hi. This is a longer sentence here. And a tail", 10),
            (
                vec!["Hi. This is a longer sentence here.".to_string()],
                " And a tail".to_string()
            )
        );
        assert_eq!(
            split_sentences("Pi is 3.14 today.\nNext", 5),
            (vec!["Pi is 3.14 today.".to_string()], "Next".to_string())
        );
        assert_eq!(
            split_sentences("She said \"go.\" Then left", 5),
            (
                vec!["She said \"go.\"".to_string()],
                " Then left".to_string()
            )
        );
        assert_eq!(
            split_sentences("no end yet", 5),
            (vec![], "no end yet".to_string())
        );
    }

    #[test]
    fn speakable_strips_markdown_and_links() {
        assert_eq!(
            speakable("## Today\n**Two** things: `cargo` and [the docs](https://x.y/z)."),
            "Today Two things: cargo and the docs."
        );
        assert_eq!(speakable("plain text"), "plain text");
    }
}
