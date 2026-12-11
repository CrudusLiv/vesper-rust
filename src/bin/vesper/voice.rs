use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::Ordering;
use std::time::Instant;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use serde_json::Value;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use crate::{config, keys};

// cpal puts a thread with no COM mode into STA, where opening the mic can fail with
// "Cannot change thread mode". Claim MTA first, like the speaker thread does.
fn init_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

const WHISPER_RATE: u32 = 16_000;
// Shorter presses are accidental taps, not speech.
const MIN_SAMPLES: usize = WHISPER_RATE as usize / 4;

pub enum VoiceEvent {
    Listening,
    Transcribing,
    Heard(String),
    Error(String),
}

// Peak of the latest mic chunk while push-to-talk is held, as f32 bits.
static LEVEL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn level() -> f32 {
    f32::from_bits(LEVEL.load(Ordering::Relaxed))
}

pub fn spawn(model: PathBuf, wake: impl Fn() + Send + 'static) -> Receiver<VoiceEvent> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let send = |event| {
            let _ = tx.send(event);
            wake();
        };
        init_com();
        if let Err(e) = run(&model, &send) {
            send(VoiceEvent::Error(format!("voice stopped: {e}")));
        }
    });
    rx
}

fn run(model: &Path, send: &dyn Fn(VoiceEvent)) -> Result<(), String> {
    whisper_rs::install_logging_hooks();
    let ctx = WhisperContext::new_with_params(model, WhisperContextParameters::default())
        .map_err(|e| format!("loading {}: {e}", model.display()))?;

    // The talk key is swallowed by the keyboard hook, so this loop must outlive a bad press
    // (a headset unplugged, the default mic changed): report it and wait for the next one.
    loop {
        wait_for_key(true);
        if let Err(e) = listen_once(&ctx, send) {
            crate::logfile::line(&format!("voice: {e}"));
            send(VoiceEvent::Error(format!("voice: {e}")));
            wait_for_key(false);
        }
    }
}

// One press: record while the talk key is held, then transcribe. The mic is looked up per press,
// so a changed default device is picked up without a restart.
fn listen_once(ctx: &WhisperContext, send: &dyn Fn(VoiceEvent)) -> Result<(), String> {
    let mic = cpal::default_host()
        .default_input_device()
        .ok_or("no microphone found")?;
    let config = mic.default_input_config().map_err(|e| e.to_string())?;
    let (channels, rate) = (config.channels(), config.sample_rate());
    send(VoiceEvent::Listening);
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&recorded);
    let stream = mic
        .build_input_stream(
            config.config(),
            move |data: &[f32], _: &_| {
                let peak = data.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                LEVEL.store(peak.to_bits(), Ordering::Relaxed);
                sink.lock().unwrap().extend_from_slice(data);
            },
            |_| {},
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    wait_for_key(false);
    drop(stream);

    let audio = to_mono_16k(&recorded.lock().unwrap(), channels, rate);
    if audio.len() < MIN_SAMPLES {
        send(VoiceEvent::Heard(String::new()));
        return Ok(());
    }
    send(VoiceEvent::Transcribing);
    send(VoiceEvent::Heard(transcribe(ctx, &audio)?));
    Ok(())
}

fn transcribe(ctx: &WhisperContext, audio: &[f32]) -> Result<String, String> {
    let mut state = ctx.create_state().map_err(|e| e.to_string())?;
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_language(Some("en"));
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    state.full(params, audio).map_err(|e| e.to_string())?;
    let text: String = state
        .as_iter()
        .filter_map(|segment| segment.to_str_lossy().ok().map(|s| s.into_owned()))
        .collect();
    Ok(text.trim().to_string())
}

// Polled like sense: no keyboard hook to install. The key isn't swallowed, so a held
// backtick still reaches whatever app has focus.
// The keyboard hook swallows the key and flips PTT_DOWN; paused Vesper never opens the mic.
fn wait_for_key(down: bool) {
    while (keys::PTT_DOWN.load(Ordering::Relaxed) && !config::paused()) != down {
        thread::sleep(Duration::from_millis(20));
    }
}

// Python Vesper's clap_detector: two sharp peaks within the window interrupt Vesper mid-reply.
pub fn spawn_clap_detector(conf: &Value, on_clap: impl Fn() + Send + 'static) {
    if !conf["clap_enabled"].as_bool().unwrap_or(false) {
        return;
    }
    let threshold = conf["clap_threshold"].as_f64().unwrap_or(0.7) as f32;
    let window = Duration::from_secs_f64(conf["clap_window_s"].as_f64().unwrap_or(0.8));
    let cooldown = Duration::from_millis(150);
    thread::spawn(move || {
        init_com();
        let Some(mic) = cpal::default_host().default_input_device() else {
            return;
        };
        let Ok(config) = mic.default_input_config() else {
            return;
        };
        let mut claps: Vec<Instant> = Vec::new();
        let stream = mic.build_input_stream(
            config.config(),
            move |data: &[f32], _: &_| {
                // While push-to-talk records, the user's own voice must not count as claps.
                if keys::PTT_DOWN.load(Ordering::Relaxed) {
                    claps.clear();
                    return;
                }
                if data.iter().fold(0f32, |m, s| m.max(s.abs())) < threshold {
                    return;
                }
                let now = Instant::now();
                claps.retain(|t| now.duration_since(*t) <= window);
                if claps
                    .last()
                    .is_some_and(|t| now.duration_since(*t) < cooldown)
                {
                    return;
                }
                claps.push(now);
                if claps.len() >= 2 {
                    claps.clear();
                    on_clap();
                }
            },
            |_| {},
            None,
        );
        if let Ok(stream) = stream
            && stream.play().is_ok()
        {
            loop {
                thread::park();
            }
        }
    });
}

// ponytail: linear interpolation without a low-pass filter; fine for speech into Whisper,
// swap in a proper resampler if accuracy on 44.1/48 kHz mics suffers.
pub fn to_mono_16k(samples: &[f32], channels: u16, rate: u32) -> Vec<f32> {
    let mono: Vec<f32> = samples
        .chunks(channels as usize)
        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
        .collect();
    let step = rate as f64 / WHISPER_RATE as f64;
    let len = (mono.len() as f64 / step) as usize;
    (0..len)
        .map(|i| {
            let pos = i as f64 * step;
            let j = pos as usize;
            let next = mono.get(j + 1).copied().unwrap_or(mono[j]);
            mono[j] + (next - mono[j]) * (pos - j as f64) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_mono_16k_downmixes_and_resamples() {
        // 48 kHz stereo; each L/R pair averages to 0, 1, 2, 3, 4, 5.
        let stereo = [0.0, 0.0, 1.0, 1.0, 1.5, 2.5, 3.0, 3.0, 4.0, 4.0, 5.0, 5.0];
        assert_eq!(to_mono_16k(&stereo, 2, 48_000), vec![0.0, 3.0]);
        assert_eq!(to_mono_16k(&[0.0, 1.0], 1, 8_000), vec![0.0, 0.5, 1.0, 1.0]);
        assert_eq!(to_mono_16k(&[], 2, 48_000), Vec::<f32>::new());
    }

    // Needs the real model plus a 16 kHz mono 16-bit WAV: VESPER_TEST_WAV=path cargo test -- --ignored
    #[test]
    #[ignore]
    fn transcribes_a_real_wav() {
        let wav = std::fs::read(std::env::var("VESPER_TEST_WAV").unwrap()).unwrap();
        let audio: Vec<f32> = wav[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        let model =
            PathBuf::from(std::env::var("APPDATA").unwrap()).join("Vesper/models/ggml-base.en.bin");
        let ctx =
            WhisperContext::new_with_params(&model, WhisperContextParameters::default()).unwrap();
        let text = transcribe(&ctx, &audio).unwrap().to_lowercase();
        assert!(text.contains("calendar"), "heard: {text}");
    }
}
