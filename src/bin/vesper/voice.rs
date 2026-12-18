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

use crate::{config, keys, wakeword};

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
    // Said after "hey Vesper": anyone in earshot (or a video) can say it, so it never answers an
    // approval card; only push-to-talk or a click can.
    HeardWake(String),
    Error(String),
}

// Peak of the latest mic chunk while push-to-talk is held, as f32 bits.
static LEVEL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn level() -> f32 {
    f32::from_bits(LEVEL.load(Ordering::Relaxed))
}

pub fn spawn(model: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Receiver<VoiceEvent> {
    let (tx, rx) = mpsc::channel();
    let wake = Arc::new(wake);
    thread::spawn(move || {
        // Push-to-talk and the wake-word thread report through the same channel.
        let sender = move || {
            let (tx, wake) = (tx.clone(), Arc::clone(&wake));
            move |event| {
                let _ = tx.send(event);
                wake();
            }
        };
        let send = sender();
        init_com();
        if let Err(e) = run(&model, &send, sender()) {
            send(VoiceEvent::Error(format!("voice stopped: {e}")));
        }
    });
    rx
}

fn run(
    model: &Path,
    send: &dyn Fn(VoiceEvent),
    wake_send: impl Fn(VoiceEvent) + Send + 'static,
) -> Result<(), String> {
    whisper_rs::install_logging_hooks();
    let ctx = Arc::new(
        WhisperContext::new_with_params(model, WhisperContextParameters::default())
            .map_err(|e| format!("loading {}: {e}", model.display()))?,
    );
    let _ = SHARED.set(Arc::clone(&ctx));
    // The wake-word thread idles until `wake_word` is switched on, so Settings can start it live.
    {
        let ctx = Arc::clone(&ctx);
        thread::spawn(move || wake_listener(&ctx, &wake_send));
    }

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

// ---- Wake word: "hey Vesper", alongside push-to-talk. Opt-in with `wake_word` in config.json.
// The mic is only open while it's on. Speech is cut into utterances by loudness, each is
// transcribed on this PC with the same Whisper model, and only one that starts "hey Vesper" does
// anything; everything else is dropped unheard. Silent while she speaks, while push-to-talk is
// held and while paused, so she can't wake herself.

const GREETINGS: &[&str] = &["hey", "hi", "okay", "ok", "yo"];
// After a bare "hey Vesper", how long the follow-up request may take to start.
const FOLLOW_UP: Duration = Duration::from_secs(8);
const SPOKEN_ECHO: Duration = Duration::from_millis(800);

// The word after "hey": `wakeword_keyword` in config.json, "vesper" unless changed.
fn wake_name() -> String {
    config::load()["wakeword_keyword"]
        .as_str()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "vesper".into())
}

// Whisper often hears a name a letter or two off ("vesber", "jesper"), so a near miss counts.
fn same_name(heard: &str, name: &str) -> bool {
    let allowed = match name.chars().count() {
        0..=3 => 0,
        4..=5 => 1,
        _ => 2,
    };
    edit_distance(heard, name) <= allowed
}

// Edit distance, one row at a time.
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = (up + 1).min(row[j] + 1).min(diag + usize::from(x != y));
            diag = up;
        }
    }
    row[b.len()]
}

fn plain(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

// What follows "hey <name>" in `heard` if it opens that way (empty for a bare wake phrase).
// `aliases` are phrases Whisper is known to write for this user's "hey <name>" (see training).
fn after_wake(heard: &str, name: &str, aliases: &[String]) -> Option<String> {
    let words: Vec<&str> = heard.split_whitespace().collect();
    let low: Vec<String> = words.iter().map(|w| plain(w)).collect();
    let (at, len) = (0..3).find_map(|i| {
        if i + 1 < words.len()
            && GREETINGS.contains(&low[i].as_str())
            && same_name(&low[i + 1], name)
        {
            return Some((i, 2));
        }
        aliases.iter().find_map(|alias| {
            let n = alias.split(' ').count();
            (low.get(i..i + n)?.join(" ") == *alias).then_some((i, n))
        })
    })?;
    let rest = words[at + len..].join(" ");
    Some(
        rest.trim_start_matches(|c: char| !c.is_alphanumeric())
            .to_string(),
    )
}

fn aliases() -> Vec<String> {
    config::load()["wake_aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str().map(str::to_string))
        .collect()
}

// ---- Enrollment: `wake_train` in config.json (the Settings button). You say the phrase
// TRAIN_SAMPLES times; each recording becomes a template (see wakeword.rs) and nothing said while
// it is on is acted on. Only numbers are saved: no audio, no transcript. It switches itself off
// when it has enough recordings or after TRAIN_FOR.
const TRAIN_SAMPLES: usize = 8;
const TRAIN_MIN: usize = 4;
const TRAIN_FOR: Duration = Duration::from_secs(120);
// "hey vesper" takes about a second; much longer is a sentence or two phrases run together.
const PHRASE_SECS: std::ops::RangeInclusive<f32> = 0.3..=1.8;

struct Enrolling {
    templates: Vec<Vec<wakeword::Frame>>,
    started: Instant,
}

impl Enrolling {
    fn new() -> Self {
        Enrolling {
            templates: Vec::new(),
            started: Instant::now(),
        }
    }

    // One utterance (16 kHz mono) while training, or None to just check the clock; true once over.
    fn hear(&mut self, utterance: Option<(&[f32], f32)>) -> bool {
        if let Some((audio, loudness)) = utterance
            && let Some(range) = wakeword::span(audio, loudness)
        {
            let secs = range.len() as f32 / WHISPER_RATE as f32;
            if PHRASE_SECS.contains(&secs) {
                self.templates.push(wakeword::features(&audio[range]));
                crate::toast::show(
                    "Vesper",
                    &format!(
                        "Heard it ({} of {TRAIN_SAMPLES}). Say \"hey {}\" again.",
                        self.templates.len(),
                        wake_name()
                    ),
                );
            } else {
                crate::logfile::line(&format!(
                    "wake training: skipped a {secs:.1} s recording, a phrase is about 1 s"
                ));
            }
        }
        let done = self.templates.len() >= TRAIN_SAMPLES || self.started.elapsed() > TRAIN_FOR;
        if done {
            let _ = crate::server::save_setting("wake_train", &serde_json::json!(false));
            let count = self.templates.len();
            let (log, toast) = if count < TRAIN_MIN {
                (
                    format!("wake training: only {count} usable recordings, nothing saved"),
                    "Not enough clear recordings. Try again somewhere quieter.".to_string(),
                )
            } else {
                match wakeword::Model::save(std::mem::take(&mut self.templates)) {
                    Ok(t) => (
                        format!("wake training: saved {count} recordings, match limit {t:.1}"),
                        "Wake word training finished.".to_string(),
                    ),
                    Err(e) => (
                        format!("wake training: couldn't save: {e}"),
                        "Couldn't save the wake word training.".to_string(),
                    ),
                }
            };
            crate::logfile::line(&log);
            crate::toast::show("Vesper", &toast);
        }
        done
    }
}

// Cuts a stream of mono samples into utterances: starts when a chunk is loud, ends after 0.7 s of
// quiet or 8 s, keeps a little lead-in so the first word isn't clipped, and drops blips.
struct Segmenter {
    threshold: f32,
    rate: usize,
    buf: Vec<f32>,
    active: bool,
    voiced: usize,
    quiet: usize,
}

impl Segmenter {
    fn new(threshold: f32, rate: usize) -> Self {
        Segmenter {
            threshold,
            rate,
            buf: Vec::new(),
            active: false,
            voiced: 0,
            quiet: 0,
        }
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.active = false;
        self.voiced = 0;
        self.quiet = 0;
    }

    fn push(&mut self, mono: &[f32]) -> Option<Vec<f32>> {
        let rms = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len().max(1) as f32).sqrt();
        let loud = rms > self.threshold;
        self.buf.extend_from_slice(mono);
        if !self.active {
            let lead_in = self.rate * 3 / 10;
            if self.buf.len() > lead_in {
                self.buf.drain(..self.buf.len() - lead_in);
            }
            if loud {
                self.active = true;
                self.voiced = mono.len();
                self.quiet = 0;
            }
            return None;
        }
        if loud {
            self.voiced += mono.len();
            self.quiet = 0;
        } else {
            self.quiet += mono.len();
        }
        if self.quiet < self.rate * 7 / 10 && self.buf.len() < self.rate * 8 {
            return None;
        }
        let voiced = self.voiced;
        let done = std::mem::take(&mut self.buf);
        self.reset();
        (voiced >= self.rate * 4 / 10).then_some(done)
    }
}

fn train_on() -> bool {
    config::load()["wake_train"].as_bool() == Some(true)
}

// Training needs the mic open even when the wake word itself is off.
fn wake_on() -> bool {
    config::load()["wake_word"].as_bool() == Some(true) || train_on()
}

fn wake_listener(ctx: &WhisperContext, send: &dyn Fn(VoiceEvent)) {
    init_com();
    loop {
        if !wake_on() {
            thread::sleep(Duration::from_secs(3));
            continue;
        }
        if let Err(e) = wake_session(ctx, send) {
            crate::logfile::line(&format!("wake word: {e}"));
            thread::sleep(Duration::from_secs(10));
        }
    }
}

// One open mic, until it fails or the setting is switched off.
fn wake_session(ctx: &WhisperContext, send: &dyn Fn(VoiceEvent)) -> Result<(), String> {
    let mic = cpal::default_host()
        .default_input_device()
        .ok_or("no microphone found")?;
    let config = mic.default_input_config().map_err(|e| e.to_string())?;
    let (channels, rate) = (config.channels() as usize, config.sample_rate());
    let (chunks_tx, chunks) = mpsc::channel::<Vec<f32>>();
    let stream = mic
        .build_input_stream(
            config.config(),
            move |data: &[f32], _: &_| {
                let mono = data
                    .chunks(channels)
                    .map(|f| f.iter().sum::<f32>() / f.len() as f32)
                    .collect();
                let _ = chunks_tx.send(mono);
            },
            |_| {},
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    // Loudness is 0 to 1, so a typo like 10 would make nothing count as speech: use the default.
    let threshold = config::load()["wake_threshold"]
        .as_f64()
        .filter(|t| (0.005..=0.1).contains(t))
        .unwrap_or(0.02) as f32;
    crate::logfile::line(&format!(
        "wake word: listening ({channels} ch, {rate} Hz, speech above {threshold})"
    ));
    let mut segmenter = Segmenter::new(threshold, rate as usize);
    // While training, the loudest the mic got in the last few seconds goes to the log (levels only,
    // never speech), so a threshold set too high or a dead mic shows up.
    let (mut peak, mut reported, mut utterances) = (0.0f32, Instant::now(), 0usize);
    let mut mute_until = Instant::now();
    let mut awaiting: Option<Instant> = None;
    // The recordings so far while Settings' training is on.
    let mut training: Option<Enrolling> = None;
    loop {
        let chunk = match chunks.recv_timeout(Duration::from_secs(2)) {
            Ok(chunk) => chunk,
            Err(mpsc::RecvTimeoutError::Timeout) if wake_on() => {
                // Silence still ends a training that ran out of time.
                if !train_on() {
                    training = None;
                }
                if training.as_mut().is_some_and(|t| t.hear(None)) {
                    training = None;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("the mic stopped".into()),
        };
        peak = peak.max(chunk.iter().fold(0.0f32, |m, s| m.max(s.abs())));
        if reported.elapsed() > Duration::from_secs(5) {
            if train_on() {
                crate::logfile::line(&format!(
                    "wake training: mic peak {peak:.3}, speaking {}, talk key {}, utterances {utterances}",
                    crate::speak::SPEAKING.load(Ordering::Relaxed),
                    keys::PTT_DOWN.load(Ordering::Relaxed)
                ));
            }
            (peak, reported) = (0.0, Instant::now());
        }
        // Her own voice, push-to-talk and a paused Vesper never count (nor the echo after).
        if crate::speak::SPEAKING.load(Ordering::Relaxed)
            || keys::PTT_DOWN.load(Ordering::Relaxed)
            || config::paused()
        {
            mute_until = Instant::now() + SPOKEN_ECHO;
        }
        if Instant::now() < mute_until {
            segmenter.reset();
            continue;
        }
        let Some(utterance) = segmenter.push(&chunk) else {
            continue;
        };
        let audio = to_mono_16k(&utterance, 1, rate);
        utterances += 1;
        if train_on() {
            // Learning, not obeying: nothing said now is acted on, and nothing is transcribed.
            let state = training.get_or_insert_with(Enrolling::new);
            if state.hear(Some((&audio, threshold))) {
                training = None;
            }
            continue;
        }
        training = None;
        if awaiting.take().is_some_and(|t| t.elapsed() < FOLLOW_UP) {
            send(VoiceEvent::HeardWake(transcribe(ctx, &audio)?));
        } else if let Some(model) = wakeword::Model::load() {
            // Matched by sound, not spelling. Only the score is logged: no text, no audio.
            let Some((score, end)) = model.detect(&audio, threshold) else {
                continue;
            };
            let hit = score <= model.threshold;
            crate::logfile::line(&format!(
                "wake word: {} (score {score:.1}, needs {:.1} or less)",
                if hit { "matched" } else { "no match" },
                model.threshold
            ));
            if hit {
                // The request is whatever follows the phrase; it alone goes to Whisper.
                let rest = &audio[end.min(audio.len())..];
                if wakeword::span(rest, threshold)
                    .is_some_and(|r| r.len() >= WHISPER_RATE as usize / 2)
                {
                    send(VoiceEvent::HeardWake(transcribe(ctx, rest)?));
                } else {
                    send(VoiceEvent::Listening);
                    awaiting = Some(Instant::now());
                }
            }
        } else {
            // Not enrolled yet: fall back to reading the words.
            let heard = transcribe(ctx, &audio)?;
            match after_wake(&heard, &wake_name(), &aliases()) {
                Some(command) if command.is_empty() => {
                    send(VoiceEvent::Listening);
                    awaiting = Some(Instant::now());
                }
                Some(command) => send(VoiceEvent::HeardWake(command)),
                None => {}
            }
        }
        if !wake_on() {
            return Ok(());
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

// The loaded model, shared so other threads (a phone voice message) can transcribe without
// loading a second copy.
static SHARED: std::sync::OnceLock<Arc<WhisperContext>> = std::sync::OnceLock::new();

// 16 kHz mono samples to text.
pub fn transcribe_clip(audio: &[f32]) -> Result<String, String> {
    let ctx = SHARED.get().ok_or("the speech model isn't loaded")?;
    if audio.len() < MIN_SAMPLES {
        return Ok(String::new());
    }
    transcribe(ctx, audio)
}

fn transcribe(ctx: &WhisperContext, audio: &[f32]) -> Result<String, String> {
    let mut state = ctx.create_state().map_err(|e| e.to_string())?;
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_language(Some("en"));
    // Spelling hint, so her name isn't heard as some common word. Not the wake phrase itself, which
    // Whisper might echo back on a mumble.
    let hint = format!("Names: {}.", wake_name());
    params.set_initial_prompt(&hint);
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

#[cfg(test)]
mod wake_tests {
    use super::*;

    #[test]
    fn the_wake_phrase_opens_an_utterance_and_the_rest_is_the_request() {
        let wake = |heard: &str| after_wake(heard, "vesper", &[]);
        assert_eq!(
            wake("Hey, Vesper. What's the time?").as_deref(),
            Some("What's the time?")
        );
        assert_eq!(wake("okay vesper").as_deref(), Some(""));
        assert_eq!(
            wake("Hi Vesper, open spotify").as_deref(),
            Some("open spotify")
        );
        // Whisper's near misses still wake her; other words don't.
        assert_eq!(
            wake("Hey Jesper, open spotify").as_deref(),
            Some("open spotify")
        );
        assert_eq!(wake("hey vesber").as_deref(), Some(""));
        assert_eq!(wake("hey whisper"), None);
        // Only at the start: mentioning her in passing doesn't wake her.
        assert_eq!(wake("I told her hey vesper is a nice name"), None);
        assert_eq!(wake("vesper what time is it"), None);
        assert_eq!(wake("hey there"), None);
        assert_eq!(wake(""), None);
        // Another name works too, and short ones must match exactly.
        assert_eq!(
            after_wake("hey Jarvis, lights", "jarvis", &[]).as_deref(),
            Some("lights")
        );
        assert_eq!(after_wake("hey bob", "tom", &[]), None);
    }

    #[test]
    fn learned_aliases_wake_her() {
        // Whisper writes this user's "hey vesper" as "a fester": unknown until it is learned.
        let learned = vec!["a fester".to_string()];
        assert_eq!(after_wake("a fester what time", "vesper", &[]), None);
        assert_eq!(
            after_wake("A fester, what time is it", "vesper", &learned).as_deref(),
            Some("what time is it")
        );
        assert_eq!(
            after_wake("a fester", "vesper", &learned).as_deref(),
            Some("")
        );
        // Only at the start, like the real phrase.
        assert_eq!(
            after_wake("I told her about a fester today", "vesper", &learned),
            None
        );
    }

    #[test]
    fn speech_is_cut_into_utterances_and_blips_and_silence_are_dropped() {
        let rate = 1000;
        let mut s = Segmenter::new(0.1, rate);
        let loud = vec![0.5f32; 100];
        let quiet = vec![0.0f32; 100];
        // Silence never starts anything.
        for _ in 0..30 {
            assert!(s.push(&quiet).is_none());
        }
        // 0.5 s of speech, then 0.7 s of quiet ends it.
        for _ in 0..5 {
            assert!(s.push(&loud).is_none());
        }
        let mut out = None;
        for _ in 0..8 {
            out = out.or(s.push(&quiet));
        }
        let utterance = out.expect("the utterance ended");
        // 0.2 s of lead-in before the first loud chunk + speech (0.5 s) + the quiet that ended it (0.7 s).
        assert_eq!(utterance.len(), 200 + 500 + 700);
        // A 0.1 s blip is too short to be speech.
        let mut s = Segmenter::new(0.1, rate);
        assert!(s.push(&loud).is_none());
        let mut out = None;
        for _ in 0..8 {
            out = out.or(s.push(&quiet));
        }
        assert!(out.is_none());
        // Endless noise is cut off at 8 s.
        let mut s = Segmenter::new(0.1, rate);
        let ended = (0..90).find_map(|_| s.push(&loud));
        assert!(ended.is_some_and(|u| u.len() <= 8000 + 100));
    }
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
