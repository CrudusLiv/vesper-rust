use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::kokoro::Kokoro;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use serde_json::Value;
use windows::Win32::Media::Audio::{
    IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume,
    MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::Media::Speech::{
    ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SPRS_IS_SPEAKING, SPVOICESTATUS,
    SpVoice,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::{HSTRING, Interface, PCWSTR};

const KOKORO_RATE: u32 = 24_000;

pub enum Say {
    Text(String),
    // Speak this to a file, not the speakers: the samples and their rate come back on the sender
    // (None when the engine can't hand audio over).
    Render(String, Sender<Option<(Vec<f32>, u32)>>),
    Stop,
}

// True while audio is queued or playing; the orb shows a speaking state from it.
pub static SPEAKING: AtomicBool = AtomicBool::new(false);

enum Engine {
    // Kokoro renders audio itself, so playback (and barge-in) goes through our own queue.
    // The user's cloned voice (Python Vesper's default engine), run as a worker process.
    Chatterbox {
        tts: Box<crate::chatterbox::Chatterbox>,
        player: Player,
    },
    Kokoro {
        tts: Box<Kokoro>,
        player: Player,
    },
    // Fallback when the Kokoro model is missing or fails to load.
    Sapi(ISpVoice),
    // Neither works: replies still show in the window, they just aren't spoken.
    Silent,
}

// Plays mono 24 kHz samples on the default output device; dropping queued samples stops speech.
struct Player {
    queue: Arc<Mutex<VecDeque<f32>>>,
    rate: u32,
    channels: usize,
    _stream: cpal::Stream,
}

impl Player {
    fn open() -> Result<Player, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no speakers found")?;
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        let (rate, channels) = (config.sample_rate(), usize::from(config.channels()));
        let queue: Arc<Mutex<VecDeque<f32>>> = Arc::default();
        let source = Arc::clone(&queue);
        let stream = device
            .build_output_stream(
                config.config(),
                move |out: &mut [f32], _: &_| {
                    let mut queue = source.lock().unwrap();
                    for sample in out.iter_mut() {
                        *sample = queue.pop_front().unwrap_or(0.0);
                    }
                    SPEAKING.store(!queue.is_empty(), Ordering::Relaxed);
                },
                |_| {},
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Player {
            queue,
            rate,
            channels,
            _stream: stream,
        })
    }

    fn push(&self, mono: &[f32], source_rate: u32) {
        let step = source_rate as f64 / self.rate as f64;
        let len = (mono.len() as f64 / step) as usize;
        let mut queue = self.queue.lock().unwrap();
        for i in 0..len {
            let pos = i as f64 * step;
            let j = pos as usize;
            let next = mono.get(j + 1).copied().unwrap_or(mono[j]);
            let sample = mono[j] + (next - mono[j]) * (pos - j as f64) as f32;
            queue.extend(std::iter::repeat_n(sample, self.channels));
        }
        SPEAKING.store(!queue.is_empty(), Ordering::Relaxed);
    }

    fn stop(&self) {
        self.queue.lock().unwrap().clear();
        SPEAKING.store(false, Ordering::Relaxed);
    }
}

fn kokoro_dir() -> std::path::PathBuf {
    crate::data_dir().join("models").join("kokoro")
}

fn open_engine(conf: &Value) -> Engine {
    let dir = kokoro_dir();
    let model = ["model_quantized.onnx", "model.onnx"]
        .iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file());
    if conf["tts_engine"].as_str().unwrap_or("chatterbox") == "chatterbox" {
        let device = conf["tts_chatterbox_device"].as_str().unwrap_or("cuda");
        let voice = conf["tts_chatterbox_voice_path"].as_str().unwrap_or("");
        if let (Ok(tts), Ok(player)) = (
            crate::chatterbox::Chatterbox::start(device, voice),
            Player::open(),
        ) {
            return Engine::Chatterbox {
                tts: Box::new(tts),
                player,
            };
        }
    }
    let kokoro = model.and_then(|model| {
        let wanted = conf["tts_kokoro_voice"].as_str().unwrap_or("bf_isabella");
        let voice = if dir.join("voices").join(format!("{wanted}.bin")).is_file() {
            wanted
        } else {
            "af_heart"
        };
        let tts = Box::new(Kokoro::load(&dir, &model, voice).ok()?);
        let player = Player::open().ok()?;
        Some(Engine::Kokoro { tts, player })
    });
    kokoro.unwrap_or_else(|| {
        let sapi = unsafe { CoCreateInstance(&SpVoice, None, CLSCTX_ALL) };
        sapi.map_or(Engine::Silent, Engine::Sapi)
    })
}

pub fn spawn(conf: &Value) -> Result<Sender<Say>, String> {
    let (tx, rx) = mpsc::channel::<Say>();
    let conf = conf.clone();
    // COM objects belong to the thread that created them, so the engine lives and dies here.
    thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut engine = open_engine(&conf);
        let duck_ratio = conf["audio_duck_enabled"]
            .as_bool()
            .unwrap_or(false)
            .then(|| {
                (conf["audio_duck_percent"].as_f64().unwrap_or(25.0) / 100.0).clamp(0.0, 1.0) as f32
            });
        loop {
            let first = match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(say) => say,
                Err(RecvTimeoutError::Timeout) => {
                    if let Engine::Sapi(voice) = &engine {
                        SPEAKING.store(sapi_speaking(voice), Ordering::Relaxed);
                    }
                    if !SPEAKING.load(Ordering::Relaxed) {
                        restore_all();
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    restore_all();
                    break;
                }
            };
            // Everything queued before the latest Stop is stale: the user talked over Vesper.
            let mut batch = vec![first];
            batch.extend(rx.try_iter());
            if let Some(last_stop) = batch.iter().rposition(|s| matches!(s, Say::Stop)) {
                batch.drain(..=last_stop);
                stop(&engine);
            }
            for say in batch {
                let text = match say {
                    Say::Text(text) => text,
                    Say::Render(text, back) => {
                        let _ = back.send(render(&mut engine, &speakable(&text)));
                        continue;
                    }
                    Say::Stop => continue,
                };
                let text = speakable(&text);
                if text.is_empty() || crate::config::paused() {
                    continue;
                }
                if let Some(ratio) = duck_ratio {
                    duck(ratio);
                }
                speak(&mut engine, &text);
            }
        }
    });
    Ok(tx)
}

fn render(engine: &mut Engine, text: &str) -> Option<(Vec<f32>, u32)> {
    if text.is_empty() {
        return None;
    }
    match engine {
        Engine::Chatterbox { tts, .. } => tts.synth(text).ok().map(|a| (a, tts.rate)),
        Engine::Kokoro { tts, .. } => tts.synth(&strip_tags(text)).ok().map(|a| (a, KOKORO_RATE)),
        // Windows' own voice speaks straight to the speakers; there are no samples to send.
        Engine::Sapi(_) | Engine::Silent => None,
    }
}

fn speak(engine: &mut Engine, text: &str) {
    match engine {
        Engine::Chatterbox { tts, player } => {
            if let Ok(audio) = tts.synth(text) {
                player.push(&audio, tts.rate);
            }
        }
        Engine::Kokoro { tts, player } => {
            if let Ok(audio) = tts.synth(&strip_tags(text)) {
                player.push(&audio, KOKORO_RATE);
            }
        }
        Engine::Sapi(voice) => unsafe {
            let _ = voice.Speak(
                &HSTRING::from(strip_tags(text)),
                (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32,
                None,
            );
            SPEAKING.store(true, Ordering::Relaxed);
        },
        Engine::Silent => {}
    }
}

fn sapi_speaking(voice: &ISpVoice) -> bool {
    let mut status = SPVOICESTATUS::default();
    unsafe { voice.GetStatus(&mut status, std::ptr::null_mut()) }.is_ok()
        && status.dwRunningState & SPRS_IS_SPEAKING.0 as u32 != 0
}

fn stop(engine: &Engine) {
    match engine {
        Engine::Kokoro { player, .. } | Engine::Chatterbox { player, .. } => player.stop(),
        Engine::Sapi(voice) => unsafe {
            let _ = voice.Speak(PCWSTR::null(), SPF_PURGEBEFORESPEAK.0 as u32, None);
        },
        Engine::Silent => {}
    }
}

// Lowers every other app's audio session while Vesper talks (Python's audio_duck.py).
// Tracked by process id so Quit (any thread) can put the volumes back.
static DUCKED: Mutex<Vec<(u32, f32)>> = Mutex::new(Vec::new());

fn for_each_session(mut visit: impl FnMut(u32, &ISimpleAudioVolume)) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(devices) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return;
        };
        let Ok(speakers) = devices.GetDefaultAudioEndpoint(eRender, eConsole) else {
            return;
        };
        let Ok(manager) = speakers.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return;
        };
        let Ok(sessions) = manager.GetSessionEnumerator() else {
            return;
        };
        for i in 0..sessions.GetCount().unwrap_or(0) {
            let Ok(control) = sessions.GetSession(i) else {
                continue;
            };
            let pid = control
                .cast::<IAudioSessionControl2>()
                .and_then(|c| c.GetProcessId())
                .unwrap_or(0);
            if let Ok(volume) = control.cast::<ISimpleAudioVolume>() {
                visit(pid, &volume);
            }
        }
    }
}

fn duck(ratio: f32) {
    let Ok(mut ducked) = DUCKED.lock() else {
        return;
    };
    if !ducked.is_empty() {
        return;
    }
    let own = std::process::id();
    for_each_session(|pid, volume| unsafe {
        if pid == 0 || pid == own {
            return;
        }
        if let Ok(original) = volume.GetMasterVolume()
            && volume
                .SetMasterVolume(original * ratio, std::ptr::null())
                .is_ok()
        {
            ducked.push((pid, original));
        }
    });
}

pub fn restore_all() {
    let Ok(mut ducked) = DUCKED.lock() else {
        return;
    };
    if ducked.is_empty() {
        return;
    }
    for_each_session(|pid, volume| {
        if let Some(&(_, original)) = ducked.iter().find(|(p, _)| *p == pid) {
            let _ = unsafe { volume.SetMasterVolume(original, std::ptr::null()) };
        }
    });
    ducked.clear();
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

// Chatterbox Turbo's paralinguistic tokens: performed by the cloned voice, but noise on screen or
// in Kokoro/SAPI, which would read the word out.
const EXPRESSION_TAGS: [&str; 5] = ["[chuckle]", "[laugh]", "[sigh]", "[gasp]", "[clear throat]"];

pub fn strip_tags(text: &str) -> String {
    let mut out = text.to_string();
    for tag in EXPRESSION_TAGS {
        out = out.replace(&format!("{tag} "), "").replace(tag, "");
    }
    out.trim().to_string()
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

    #[test]
    fn strip_tags_drops_expression_tags_only() {
        assert_eq!(
            strip_tags("[sigh] Okay, fine. That's [laugh] funny."),
            "Okay, fine. That's funny."
        );
        assert_eq!(strip_tags("See [the docs] here"), "See [the docs] here");
        assert!(speakable("Oh [chuckle] right.").contains("[chuckle]"));
    }
}
