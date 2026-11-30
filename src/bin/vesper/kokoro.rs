use std::collections::HashMap;
use std::path::Path;

use misaki_rs::{G2P, Language};
use ort::session::Session;
use ort::value::Tensor;
use serde_json::Value;

// Kokoro-82M: phonemes -> token ids -> one ONNX call with the voice's style vector -> 24 kHz audio.
const STYLE_DIM: usize = 256;
// Voice packs hold one style row per input length up to the model's 510-token context.
const MAX_TOKENS: usize = 510;

pub struct Kokoro {
    session: Session,
    vocab: HashMap<char, i64>,
    g2p: G2P,
    voice: Vec<f32>,
}

impl Kokoro {
    pub fn load(dir: &Path, model: &Path, voice: &str) -> Result<Kokoro, String> {
        let config = std::fs::read_to_string(dir.join("config.json")).map_err(|e| e.to_string())?;
        let config: Value = serde_json::from_str(&config).map_err(|e| e.to_string())?;
        let vocab = config["vocab"]
            .as_object()
            .ok_or("config.json has no vocab")?
            .iter()
            .filter_map(|(k, v)| Some((k.chars().next()?, v.as_i64()?)))
            .collect();
        let bytes = std::fs::read(dir.join("voices").join(format!("{voice}.bin")))
            .map_err(|e| e.to_string())?;
        let voice_rows: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        if voice_rows.len() < STYLE_DIM {
            return Err("voice file is empty".into());
        }
        let session = Session::builder(&crate::embed::onnx_env()?)
            .and_then(|mut b| b.commit_from_file(model))
            .map_err(|e| e.to_string())?;
        // Kokoro's British voices are named bf_*/bm_*; they read better with British pronunciations.
        let lang = if voice.starts_with('b') {
            Language::EnglishGB
        } else {
            Language::EnglishUS
        };
        Ok(Kokoro {
            session,
            vocab,
            g2p: G2P::new(lang),
            voice: voice_rows,
        })
    }

    pub fn synth(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let (phonemes, _) = self.g2p.g2p(text).map_err(|e| format!("{e:?}"))?;
        let mut ids = token_ids(&self.vocab, &phonemes);
        ids.truncate(MAX_TOKENS);
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self.voice.len() / STYLE_DIM;
        let row = ids.len().min(rows - 1);
        let style = self.voice[row * STYLE_DIM..(row + 1) * STYLE_DIM].to_vec();
        // The model expects the sequence padded with a 0 token on both ends.
        let mut padded = Vec::with_capacity(ids.len() + 2);
        padded.push(0);
        padded.extend(ids);
        padded.push(0);
        let n = padded.len();
        let inputs = ort::inputs![
            "input_ids" => Tensor::from_array(([1usize, n], padded)).map_err(|e| e.to_string())?,
            "style" => Tensor::from_array(([1usize, STYLE_DIM], style)).map_err(|e| e.to_string())?,
            "speed" => Tensor::from_array(([1usize], vec![1.0f32])).map_err(|e| e.to_string())?,
        ];
        let outputs = self.session.run(inputs).map_err(|e| e.to_string())?;
        let (_, audio) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| e.to_string())?;
        Ok(audio.to_vec())
    }
}

pub fn token_ids(vocab: &HashMap<char, i64>, phonemes: &str) -> Vec<i64> {
    phonemes
        .chars()
        .filter_map(|c| vocab.get(&c).copied())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_ids_skip_unknown_symbols() {
        let vocab: HashMap<char, i64> = [('h', 50), ('ə', 83), ('l', 54), (' ', 16)]
            .into_iter()
            .collect();
        assert_eq!(token_ids(&vocab, "həl ?"), vec![50, 83, 54, 16]);
    }

    // Synthesizes with the downloaded model: cargo test -- --ignored
    #[test]
    #[ignore]
    fn speaks_a_sentence() {
        let dir = crate::data_dir().join("models").join("kokoro");
        let mut kokoro = Kokoro::load(&dir, &dir.join("model_quantized.onnx"), "af_heart").unwrap();
        let audio = kokoro.synth("Hello, I am Vesper.").unwrap();
        // About a second of 24 kHz audio, not silence.
        assert!(audio.len() > 12_000, "{} samples", audio.len());
        assert!(audio.iter().any(|s| s.abs() > 0.01));
    }
}
