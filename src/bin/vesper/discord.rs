// Two-way phone bridge over a Discord bot: texts and voice messages the user sends to the bot (a DM,
// or one channel) go to the brain like typed input, and the reply comes back as text plus a voice
// message. Off unless DISCORD_BOT_TOKEN is in the environment or %APPDATA%\Vesper\.env and
// config.json has "discord_user_id". Only that user's messages are read, bots and everyone else are
// ignored. The token and message contents never go into the log. The bot is polled over REST, so
// there's no gateway connection to keep alive.
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use ogg::writing::PacketWriteEndInfo;
use opus::{Application, Channels, Decoder, Encoder};
use serde_json::{Value, json};

use crate::speak::Say;

const API: &str = "https://discord.com/api/v10";
const USER_AGENT: &str = "DiscordBot (https://github.com/CrudusLiv/vesper-rust, 0.1)";
const POLL: Duration = Duration::from_secs(3);
// Discord caps a message at 2000 characters.
const MAX_CHARS: usize = 1900;
// A voice message is a few seconds of speech; anything bigger isn't one.
const MAX_AUDIO_BYTES: u64 = 8 * 1024 * 1024;
const MAX_AUDIO_SECS: usize = 300;
// The reply's voice message speaks this much of it; the text carries the rest.
const MAX_SPOKEN_CHARS: usize = 800;
// Message flag for "this is a voice message".
const VOICE_FLAG: u64 = 1 << 13;
const OPUS_RATE: u32 = 48_000;
// 20 ms of mono audio at 48 kHz.
const FRAME: usize = 960;

struct Creds {
    token: String,
    owner: String,
    channel: Option<String>,
}

// Snowflakes are digits only, which also keeps them safe to put in a URL path.
fn id_of(value: &Value) -> Option<String> {
    let id = match value {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

fn creds(conf: &Value) -> Option<Creds> {
    Some(Creds {
        token: crate::google::env_value("DISCORD_BOT_TOKEN")?,
        owner: id_of(&conf["discord_user_id"])?,
        channel: id_of(&conf["discord_channel_id"]),
    })
}

pub fn ready(conf: &Value) -> bool {
    creds(conf).is_some()
}

fn get(c: &Creds, url: &str) -> Result<Value, String> {
    crate::http()
        .get(url)
        .header("Authorization", format!("Bot {}", c.token))
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())
}

fn post_json(c: &Creds, url: &str, body: Value) -> Result<Value, String> {
    crate::http()
        .post(url)
        .header("Authorization", format!("Bot {}", c.token))
        .header("User-Agent", USER_AGENT)
        .send_json(body)
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())
}

// The channel to talk in: the configured one, else a DM with the user (made once, then kept). A DM
// needs the bot and the user to share a server, which is how the bot gets invited.
fn channel(c: &Creds) -> Result<String, String> {
    static DM: Mutex<Option<(String, String)>> = Mutex::new(None);
    if let Some(id) = &c.channel {
        return Ok(id.clone());
    }
    if let Some((owner, id)) = DM.lock().map_err(|e| e.to_string())?.clone()
        && owner == c.owner
    {
        return Ok(id);
    }
    let made = post_json(
        c,
        &format!("{API}/users/@me/channels"),
        json!({"recipient_id": c.owner}),
    )?;
    let id = id_of(&made["id"]).ok_or("Discord gave no DM channel")?;
    *DM.lock().map_err(|e| e.to_string())? = Some((c.owner.clone(), id.clone()));
    Ok(id)
}

fn post_text(c: &Creds, channel: &str, text: &str) -> Result<(), String> {
    let chars: Vec<char> = text.chars().collect();
    for part in chars.chunks(MAX_CHARS) {
        post_json(
            c,
            &format!("{API}/channels/{channel}/messages"),
            // Nothing a reply says can ping anyone.
            json!({"content": part.iter().collect::<String>(), "allowed_mentions": {"parse": []}}),
        )?;
    }
    Ok(())
}

// ---- Incoming -----------------------------------------------------------

struct Item {
    text: String,
    voice_url: Option<String>,
}

// Only Discord's own CDN, over https: the URL comes from a message.
fn trusted_media(url: &str) -> bool {
    [
        "https://cdn.discordapp.com/",
        "https://media.discordapp.net/",
    ]
    .iter()
    .any(|p| url.starts_with(p))
}

// (newest message id, the owner's messages oldest first). Everyone else's are skipped but still
// count as seen, so the bot's own replies are never read back.
fn parse(messages: &Value, owner: &str) -> (Option<u64>, Vec<Item>) {
    let mut seen: Vec<(u64, &Value)> = messages
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| Some((m["id"].as_str()?.parse().ok()?, m)))
        .collect();
    seen.sort_by_key(|(id, _)| *id);
    let newest = seen.last().map(|(id, _)| *id);
    let items = seen
        .into_iter()
        .filter(|(_, m)| m["author"]["id"].as_str() == Some(owner) && m["author"]["bot"] != true)
        .filter_map(|(_, m)| {
            let voice_url = m["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|a| {
                    m["flags"].as_u64().unwrap_or(0) & VOICE_FLAG != 0
                        || a["content_type"]
                            .as_str()
                            .is_some_and(|t| t.starts_with("audio/"))
                })
                .and_then(|a| a["url"].as_str())
                .filter(|u| trusted_media(u))
                .map(String::from);
            let text = m["content"].as_str().unwrap_or("").trim().to_string();
            (!text.is_empty() || voice_url.is_some()).then_some(Item { text, voice_url })
        })
        .collect();
    (newest, items)
}

fn state_path() -> PathBuf {
    crate::data_dir().join("discord_state.json")
}

fn last_seen() -> Option<u64> {
    let text = std::fs::read_to_string(state_path()).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["last"].as_u64()
}

fn remember(id: u64) {
    let _ = std::fs::write(state_path(), json!({ "last": id }).to_string());
}

fn decode_voice(ogg_opus: &[u8]) -> Result<Vec<f32>, String> {
    let mut reader = ogg::reading::PacketReader::new(Cursor::new(ogg_opus));
    let mut decoder = Decoder::new(OPUS_RATE, Channels::Mono).map_err(|e| e.to_string())?;
    let (mut pcm, mut frame) = (Vec::new(), vec![0f32; 5760]);
    while let Some(packet) = reader.read_packet().map_err(|e| e.to_string())? {
        if packet.data.starts_with(b"OpusHead") || packet.data.starts_with(b"OpusTags") {
            continue;
        }
        let n = decoder
            .decode_float(&packet.data, &mut frame, false)
            .map_err(|e| e.to_string())?;
        pcm.extend_from_slice(&frame[..n]);
        if pcm.len() > OPUS_RATE as usize * MAX_AUDIO_SECS {
            return Err("voice message is too long".into());
        }
    }
    Ok(crate::voice::to_mono_16k(&pcm, 1, OPUS_RATE))
}

fn voice_to_text(url: &str) -> Result<String, String> {
    let bytes = crate::http()
        .get(url)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .with_config()
        .limit(MAX_AUDIO_BYTES)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    crate::voice::transcribe_clip(&decode_voice(&bytes)?)
}

fn poll_once(c: &Creds, tx: &Sender<String>, wake: &dyn Fn()) -> Result<(), String> {
    let channel = channel(c)?;
    let Some(last) = last_seen() else {
        // First run: start from now, never replay the channel's history.
        let latest = get(c, &format!("{API}/channels/{channel}/messages?limit=1"))?;
        remember(parse(&latest, "").0.unwrap_or(0));
        return Ok(());
    };
    let batch = get(
        c,
        &format!("{API}/channels/{channel}/messages?after={last}&limit=50"),
    )?;
    let (newest, items) = parse(&batch, &c.owner);
    // Marked read before it's handled: a message that crashes the handler isn't retried forever.
    if let Some(id) = newest {
        remember(id);
    }
    for item in items {
        let heard = match &item.voice_url {
            Some(url) => voice_to_text(url).unwrap_or_else(|e| {
                crate::logfile::line(&format!("discord voice message failed: {e}"));
                String::new()
            }),
            None => String::new(),
        };
        let text = [item.text.as_str(), heard.as_str()]
            .iter()
            .filter(|t| !t.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            let _ = post_text(c, &channel, "I couldn't make that voice message out.");
        } else {
            let _ = tx.send(text);
            wake();
        }
    }
    Ok(())
}

// Messages from the user's phone, as they arrive. The loop re-reads the config each round, so
// Settings can switch it on without a restart.
pub fn spawn(wake: impl Fn() + Send + 'static) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut failures = 0u32;
        loop {
            let wait = match creds(&crate::config::load()) {
                None => Duration::from_secs(15),
                Some(c) => match poll_once(&c, &tx, &wake) {
                    Ok(()) => {
                        failures = 0;
                        POLL
                    }
                    Err(e) => {
                        if failures == 0 {
                            crate::logfile::line(&format!("discord: {e}"));
                        }
                        failures += 1;
                        // Backs off (rate limits, no network), up to a minute.
                        POLL * failures.min(20)
                    }
                },
            };
            thread::sleep(wait);
        }
    });
    rx
}

// ---- Outgoing -----------------------------------------------------------

// A plain message to the user, e.g. a timer that went off while they were away.
pub fn push(conf: &Value, text: &str) {
    let Some(c) = creds(conf) else { return };
    let text = text.to_string();
    thread::spawn(move || {
        if let Err(e) = channel(&c).and_then(|ch| post_text(&c, &ch, &text)) {
            crate::logfile::line(&format!("discord push failed: {e}"));
        }
    });
}

// The reply to a phone message: the text, then (if the speech engine can render audio) the same
// words as a voice message.
pub fn reply(conf: &Value, text: &str, speaker: Option<Sender<Say>>) {
    let Some(c) = creds(conf) else { return };
    let want_voice = conf["discord_voice_replies"].as_bool().unwrap_or(true);
    let text = text.trim().to_string();
    if text.is_empty() {
        return;
    }
    thread::spawn(move || {
        let sent = channel(&c).and_then(|ch| {
            post_text(&c, &ch, &text)?;
            if let (true, Some(speaker)) = (want_voice, speaker) {
                let spoken: String = text.chars().take(MAX_SPOKEN_CHARS).collect();
                let (back, audio) = mpsc::channel();
                let _ = speaker.send(Say::Render(spoken, back));
                // The speech engine may be mid-sentence; a minute covers a queue of replies.
                if let Ok(Some((samples, rate))) = audio.recv_timeout(Duration::from_secs(60)) {
                    post_voice(&c, &ch, &samples, rate)?;
                }
            }
            Ok(())
        });
        if let Err(e) = sent {
            crate::logfile::line(&format!("discord reply failed: {e}"));
        }
    });
}

fn resample(mono: &[f32], from: u32, to: u32) -> Vec<f32> {
    if mono.is_empty() || from == to {
        return mono.to_vec();
    }
    let step = from as f64 / to as f64;
    (0..(mono.len() as f64 / step) as usize)
        .map(|i| {
            let pos = i as f64 * step;
            let j = pos as usize;
            let next = mono.get(j + 1).copied().unwrap_or(mono[j]);
            mono[j] + (next - mono[j]) * (pos - j as f64) as f32
        })
        .collect()
}

// Mono samples as an Ogg Opus file, which is what Discord plays as a voice message.
fn encode_voice(mono: &[f32], rate: u32) -> Result<Vec<u8>, String> {
    let pcm = resample(mono, rate, OPUS_RATE);
    let mut encoder =
        Encoder::new(OPUS_RATE, Channels::Mono, Application::Voip).map_err(|e| e.to_string())?;
    let pre_skip = encoder.get_lookahead().unwrap_or(312).max(0) as u16;
    let serial = 0x5645_5350;
    let mut out = Vec::new();
    let mut writer = ogg::writing::PacketWriter::new(&mut out);

    let mut head = b"OpusHead".to_vec();
    head.extend([1, 1]);
    head.extend(pre_skip.to_le_bytes());
    head.extend(OPUS_RATE.to_le_bytes());
    head.extend([0, 0, 0]);
    writer
        .write_packet(head, serial, PacketWriteEndInfo::EndPage, 0)
        .map_err(|e| e.to_string())?;
    let mut tags = b"OpusTags".to_vec();
    tags.extend(6u32.to_le_bytes());
    tags.extend(b"vesper");
    tags.extend(0u32.to_le_bytes());
    writer
        .write_packet(tags, serial, PacketWriteEndInfo::EndPage, 0)
        .map_err(|e| e.to_string())?;

    let frames = pcm.len().div_ceil(FRAME);
    for (n, chunk) in pcm.chunks(FRAME).enumerate() {
        let mut frame = [0f32; FRAME];
        frame[..chunk.len()].copy_from_slice(chunk);
        let mut packet = [0u8; 1500];
        let len = encoder
            .encode_float(&frame, &mut packet)
            .map_err(|e| e.to_string())?;
        let end = if n + 1 == frames {
            PacketWriteEndInfo::EndStream
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        let granule = u64::from(pre_skip) + ((n + 1) * FRAME) as u64;
        writer
            .write_packet(packet[..len].to_vec(), serial, end, granule)
            .map_err(|e| e.to_string())?;
    }
    drop(writer);
    Ok(out)
}

// Up to 256 loudness bytes (0..=255), which the Discord app draws as the message's waveform.
fn waveform(mono: &[f32]) -> Vec<u8> {
    let buckets = mono.len().div_ceil(2400).clamp(1, 256);
    let peaks: Vec<f32> = mono
        .chunks(mono.len().div_ceil(buckets).max(1))
        .map(|c| c.iter().fold(0f32, |m, s| m.max(s.abs())))
        .collect();
    let loudest = peaks.iter().cloned().fold(0.01f32, f32::max);
    peaks.iter().map(|p| (p / loudest * 255.0) as u8).collect()
}

fn multipart(boundary: &str, json: &str, audio: &[u8]) -> Vec<u8> {
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\n\
         Content-Type: application/json\r\n\r\n{json}\r\n--{boundary}\r\n\
         Content-Disposition: form-data; name=\"files[0]\"; filename=\"voice-message.ogg\"\r\n\
         Content-Type: audio/ogg\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(audio);
    body.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
    body
}

fn post_voice(c: &Creds, channel: &str, mono: &[f32], rate: u32) -> Result<(), String> {
    let audio = encode_voice(mono, rate)?;
    let json = json!({
        "flags": VOICE_FLAG,
        "attachments": [{
            "id": 0,
            "filename": "voice-message.ogg",
            "duration_secs": mono.len() as f64 / f64::from(rate),
            "waveform": crate::hands::base64(&waveform(mono)),
        }],
    })
    .to_string();
    let boundary = "vesper-voice-boundary-7d2c";
    let body = multipart(boundary, &json, &audio);
    crate::http()
        .post(format!("{API}/channels/{channel}/messages"))
        .header("Authorization", format!("Bot {}", c.token))
        .header("User-Agent", USER_AGENT)
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .send(&body[..])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_owners_messages_are_read_and_all_are_marked_seen() {
        let page = json!([
            {"id": "30", "content": "bot echo", "author": {"id": "9", "bot": true}},
            {"id": "20", "content": "hi there", "author": {"id": "7"}, "attachments": []},
            {"id": "25", "content": "stranger", "author": {"id": "8"}},
            {"id": "10", "content": "", "author": {"id": "7"}, "flags": 8192, "attachments": [
                {"url": "https://cdn.discordapp.com/attachments/1/2/voice-message.ogg"}]},
            {"id": "5", "content": "", "author": {"id": "7"}, "flags": 8192, "attachments": [
                {"url": "https://evil.example/voice-message.ogg"}]},
        ]);
        let (newest, items) = parse(&page, "7");
        assert_eq!(newest, Some(30));
        // Oldest first; the one with a foreign URL has nothing to read, so it's dropped.
        assert_eq!(items.len(), 2);
        assert!(items[0].voice_url.is_some());
        assert_eq!(items[1].text, "hi there");
    }

    #[test]
    fn ids_must_be_digits() {
        assert_eq!(id_of(&json!("123")).as_deref(), Some("123"));
        assert_eq!(id_of(&json!(456)).as_deref(), Some("456"));
        assert_eq!(id_of(&json!("12/../x")), None);
        assert_eq!(id_of(&json!("")), None);
    }

    #[test]
    fn a_voice_message_survives_encode_and_decode() {
        let tone: Vec<f32> = (0..24_000)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 24_000.0).sin() * 0.5)
            .collect();
        let ogg = encode_voice(&tone, 24_000).unwrap();
        assert!(ogg.starts_with(b"OggS"));
        let back = decode_voice(&ogg).unwrap();
        // One second of 16 kHz audio, within a frame or two, and not silence.
        assert!((15_000..=17_500).contains(&back.len()), "{}", back.len());
        assert!(back.iter().any(|s| s.abs() > 0.2));
    }

    #[test]
    fn waveform_is_short_and_scaled() {
        let wave = waveform(&vec![0.5; 48_000]);
        assert!(wave.len() <= 256);
        assert_eq!(*wave.iter().max().unwrap(), 255);
    }

    #[test]
    fn multipart_wraps_json_and_audio() {
        let body = multipart("B", "{}", b"AUDIO");
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with("--B\r\n"));
        assert!(text.contains("AUDIO\r\n--B--"));
    }
}
