// Personal wake-word detector, in the spirit of "Hey Siri" enrollment: you say the phrase a few
// times, each recording becomes a template of MFCCs (the usual speech features), and live speech is
// matched against them with dynamic time warping (DTW), which forgives speaking faster or slower.
// It never transcribes, so Whisper's spelling of the name no longer matters. Only the numbers are
// kept (wake_templates.json): no audio and no text. It matches your voice, not anyone's.
use std::f32::consts::PI;
use std::ops::Range;
use std::sync::OnceLock;

use serde_json::{Value, json};

pub const RATE: usize = 16_000;
const WIN: usize = 400; // 25 ms
pub const HOP: usize = 160; // 10 ms
const FFT: usize = 512;
const MELS: usize = 26;
const COEFFS: usize = 12;
pub type Frame = [f32; COEFFS];

// A genuine repeat may score this much worse than the worst one seen while enrolling.
const SLACK: f32 = 1.3;

fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = -2.0 * PI / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wi, wr) = (step * k as f32).sin_cos();
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                (re[a], im[a]) = (re[a] + tr, im[a] + ti);
            }
        }
        len <<= 1;
    }
}

// Triangular mel filters over the FFT's bins, 100 Hz to 5 kHz.
fn bank() -> &'static Vec<Vec<f32>> {
    static BANK: OnceLock<Vec<Vec<f32>>> = OnceLock::new();
    BANK.get_or_init(|| {
        let mel = |f: f32| 2595.0 * (1.0 + f / 700.0).log10();
        let hz = |m: f32| 700.0 * (10f32.powf(m / 2595.0) - 1.0);
        let (lo, hi) = (mel(100.0), mel(5000.0));
        let bin = |i: usize| {
            let m = lo + (hi - lo) * i as f32 / (MELS + 1) as f32;
            (hz(m) * (FFT + 1) as f32 / RATE as f32).floor() as usize
        };
        (1..=MELS)
            .map(|m| {
                let (a, b, c) = (bin(m - 1), bin(m), bin(m + 1));
                (0..=FFT / 2)
                    .map(|k| {
                        if k > a && k <= b {
                            (k - a) as f32 / (b - a).max(1) as f32
                        } else if k > b && k < c {
                            (c - k) as f32 / (c - b).max(1) as f32
                        } else {
                            0.0
                        }
                    })
                    .collect()
            })
            .collect()
    })
}

// MFCCs (c1 to c12) every 10 ms. c0 is dropped, so how loud you said it doesn't matter.
pub fn features(audio: &[f32]) -> Vec<Frame> {
    let bank = bank();
    let mut out = Vec::new();
    let mut start = 0;
    while start + WIN <= audio.len() {
        let (mut re, mut im) = ([0f32; FFT], [0f32; FFT]);
        for i in 0..WIN {
            let prev = if start + i > 0 {
                audio[start + i - 1]
            } else {
                0.0
            };
            let hamming = 0.54 - 0.46 * (2.0 * PI * i as f32 / (WIN - 1) as f32).cos();
            re[i] = (audio[start + i] - 0.97 * prev) * hamming;
        }
        fft(&mut re, &mut im);
        let energy: Vec<f32> = bank
            .iter()
            .map(|f| {
                let sum: f32 = f
                    .iter()
                    .enumerate()
                    .map(|(k, w)| w * (re[k] * re[k] + im[k] * im[k]))
                    .sum();
                (sum + 1e-10).ln()
            })
            .collect();
        let mut frame = [0f32; COEFFS];
        for (n, c) in frame.iter_mut().enumerate() {
            *c = energy
                .iter()
                .enumerate()
                .map(|(m, e)| e * (PI * (n + 1) as f32 * (m as f32 + 0.5) / MELS as f32).cos())
                .sum();
        }
        out.push(frame);
        start += HOP;
    }
    out
}

// Where the speech starts and ends: the first and last 10 ms with loudness above `threshold`,
// with a little margin.
pub fn span(audio: &[f32], threshold: f32) -> Option<Range<usize>> {
    let loud =
        |w: &[f32]| (w.iter().map(|s| s * s).sum::<f32>() / w.len() as f32).sqrt() > threshold;
    let windows: Vec<bool> = audio.chunks(HOP).map(loud).collect();
    let first = windows.iter().position(|&l| l)?;
    let last = windows.iter().rposition(|&l| l)?;
    let margin = 5;
    Some(first.saturating_sub(margin) * HOP..((last + 1 + margin) * HOP).min(audio.len()))
}

fn distance(a: &Frame, b: &Frame) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y) * (x - y))
        .sum::<f32>()
        .sqrt()
}

// How well `template` matches the start of `heard` (the phrase opens the utterance, anything may
// follow): the average frame distance along the best warped path, lower is better, and the frame
// of `heard` where the phrase ends.
pub fn score(template: &[Frame], heard: &[Frame]) -> Option<(f32, usize)> {
    let (n, m) = (template.len(), heard.len());
    if n == 0 || m < n / 2 {
        return None;
    }
    let mut prev = vec![f32::INFINITY; m];
    let mut cur = vec![f32::INFINITY; m];
    for (i, t) in template.iter().enumerate() {
        for j in 0..m {
            let best = if i == 0 && j == 0 {
                0.0
            } else {
                let up = prev[j];
                let left = if j > 0 { cur[j - 1] } else { f32::INFINITY };
                let diag = if j > 0 { prev[j - 1] } else { f32::INFINITY };
                up.min(left).min(diag)
            };
            cur[j] = distance(t, &heard[j]) + best;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    // After the swap `prev` holds the last template row: pick where the phrase ended.
    (0..m)
        .map(|j| (prev[j] / (n + j + 1) as f32, j))
        .min_by(|a, b| a.0.total_cmp(&b.0))
}

pub struct Model {
    pub threshold: f32,
    pub templates: Vec<Vec<Frame>>,
}

fn path() -> std::path::PathBuf {
    crate::data_dir().join("wake_templates.json")
}

pub fn forget() {
    let _ = std::fs::remove_file(path());
}

// The threshold: a bit above the worst score a genuine repeat got against the others.
pub fn calibrate(templates: &[Vec<Frame>]) -> f32 {
    let worst = (0..templates.len())
        .filter_map(|k| {
            (0..templates.len())
                .filter(|&i| i != k)
                .filter_map(|i| score(&templates[i], &templates[k]))
                .map(|(s, _)| s)
                .min_by(f32::total_cmp)
        })
        .fold(0.0f32, f32::max);
    worst * SLACK
}

impl Model {
    pub fn load() -> Option<Model> {
        let text = std::fs::read_to_string(path()).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        let templates: Vec<Vec<Frame>> = serde_json::from_value(v["templates"].clone()).ok()?;
        // `wake_match` in config.json overrides the calibrated threshold.
        let threshold = crate::config::load()["wake_match"]
            .as_f64()
            .or_else(|| v["threshold"].as_f64())? as f32;
        (templates.len() >= 3).then_some(Model {
            threshold,
            templates,
        })
    }

    pub fn save(templates: Vec<Vec<Frame>>) -> Result<f32, String> {
        let threshold = calibrate(&templates);
        let text = json!({"threshold": threshold, "templates": templates}).to_string();
        std::fs::write(path(), text).map_err(|e| e.to_string())?;
        Ok(threshold)
    }

    // Best match of any template against the start of `audio` (16 kHz mono): its score and the
    // sample where the phrase ends.
    pub fn detect(&self, audio: &[f32], loudness: f32) -> Option<(f32, usize)> {
        let range = span(audio, loudness)?;
        let heard = features(&audio[range.start..]);
        let (best, end) = self
            .templates
            .iter()
            .filter_map(|t| score(t, &heard))
            .min_by(|a, b| a.0.total_cmp(&b.0))?;
        Some((best, range.start + end * HOP + WIN))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A stand-in for a spoken word: a tone gliding from `from` to `to` Hz, `secs` long.
    fn sweep(from: f32, to: f32, secs: f32, noise: f32) -> Vec<f32> {
        let n = (RATE as f32 * secs) as usize;
        let mut phase = 0.0f32;
        let mut seed = 12345u32;
        (0..n)
            .map(|i| {
                let f = from + (to - from) * i as f32 / n as f32;
                phase += 2.0 * PI * f / RATE as f32;
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let hiss = (seed >> 16) as f32 / 32768.0 - 1.0;
                0.3 * phase.sin() + noise * hiss
            })
            .collect()
    }

    #[test]
    fn a_repeat_matches_even_slower_and_with_a_command_after_it_but_other_sounds_dont() {
        let template = features(&sweep(300.0, 900.0, 0.8, 0.01));
        let slower = features(&sweep(300.0, 900.0, 1.0, 0.01));
        let mut spoken = sweep(300.0, 900.0, 0.9, 0.01);
        spoken.extend(sweep(1500.0, 500.0, 1.0, 0.01)); // "...what time is it"
        let reversed = features(&sweep(900.0, 300.0, 0.8, 0.01));
        let higher = features(&sweep(1500.0, 2500.0, 0.8, 0.01));

        let same = score(&template, &slower).unwrap().0;
        let with_command = score(&template, &features(&spoken)).unwrap();
        let (rev, high) = (
            score(&template, &reversed).unwrap().0,
            score(&template, &higher).unwrap().0,
        );
        let shown = format!(
            "same {same}, with command {}, reversed {rev}, higher {high}",
            with_command.0
        );
        assert!(same < rev / 2.0 && same < high / 2.0, "{shown}");
        // The phrase ends about 0.9 s in, before the command starts.
        assert!(with_command.0 < rev / 2.0, "{shown}");
        assert!(
            (70..=110).contains(&with_command.1),
            "{shown} end {}",
            with_command.1
        );
    }

    #[test]
    fn span_trims_silence_and_calibration_accepts_its_own_repeats() {
        let mut audio = vec![0.0; 8000];
        audio.extend(sweep(300.0, 900.0, 0.5, 0.0));
        audio.extend(vec![0.0; 8000]);
        let r = span(&audio, 0.02).unwrap();
        assert!((7000..8200).contains(&r.start) && (15800..17000).contains(&r.end));
        assert!(span(&vec![0.0; 4000], 0.02).is_none());

        let takes: Vec<Vec<Frame>> = [0.7, 0.8, 0.9, 1.0]
            .iter()
            .map(|s| features(&sweep(300.0, 900.0, *s, 0.01)))
            .collect();
        let threshold = calibrate(&takes);
        let again = features(&sweep(300.0, 900.0, 0.85, 0.01));
        let other = features(&sweep(900.0, 300.0, 0.85, 0.01));
        let best = |h: &[Frame]| {
            takes
                .iter()
                .filter_map(|t| score(t, h))
                .map(|s| s.0)
                .fold(f32::MAX, f32::min)
        };
        assert!(best(&again) <= threshold, "{} vs {threshold}", best(&again));
        assert!(best(&other) > threshold, "{} vs {threshold}", best(&other));
    }
}
