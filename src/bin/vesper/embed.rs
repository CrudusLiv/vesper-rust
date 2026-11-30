use std::collections::HashMap;
use std::path::Path;

use ort::session::Session;
use ort::value::Tensor;
use serde_json::Value;

// ONNX Runtime allows one global environment per process; every model shares it.
pub fn onnx_env() -> Result<ort::environment::Environment, String> {
    static ENV: std::sync::OnceLock<Result<ort::environment::Environment, String>> =
        std::sync::OnceLock::new();
    ENV.get_or_init(|| ort::init().build().map_err(|e| e.to_string()))
        .clone()
}

// all-MiniLM-L6-v2 as fastembed runs it: 128-token cap, mean pooling, L2 normalisation.
const MAX_TOKENS: usize = 128;
const MAX_WORD_CHARS: usize = 100;

pub struct Embedder {
    session: Session,
    vocab: HashMap<String, i64>,
}

impl Embedder {
    pub fn load(dir: &Path) -> Result<Embedder, String> {
        let tokenizer =
            std::fs::read_to_string(dir.join("tokenizer.json")).map_err(|e| e.to_string())?;
        let tokenizer: Value = serde_json::from_str(&tokenizer).map_err(|e| e.to_string())?;
        let vocab = tokenizer["model"]["vocab"]
            .as_object()
            .ok_or("tokenizer.json has no WordPiece vocab")?
            .iter()
            .filter_map(|(token, id)| Some((token.clone(), id.as_i64()?)))
            .collect();
        let session = Session::builder(&onnx_env()?)
            .and_then(|mut b| b.commit_from_file(dir.join("model.onnx")))
            .map_err(|e| e.to_string())?;
        Ok(Embedder { session, vocab })
    }

    pub fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let ids = encode(&self.vocab, text);
        let n = ids.len();
        let tensor =
            |values: Vec<i64>| Tensor::from_array(([1usize, n], values)).map_err(|e| e.to_string());
        let inputs = ort::inputs![
            "input_ids" => tensor(ids)?,
            "attention_mask" => tensor(vec![1; n])?,
            "token_type_ids" => tensor(vec![0; n])?,
        ];
        let outputs = self.session.run(inputs).map_err(|e| e.to_string())?;
        let (_, hidden) = outputs["last_hidden_state"]
            .try_extract_tensor::<f32>()
            .map_err(|e| e.to_string())?;
        let dim = hidden.len() / n;
        let mut pooled = vec![0f32; dim];
        for token in hidden.chunks_exact(dim) {
            for (sum, x) in pooled.iter_mut().zip(token) {
                *sum += x / n as f32;
            }
        }
        let norm = pooled.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
        Ok(pooled.into_iter().map(|x| x / norm).collect())
    }
}

// BERT uncased: [CLS] + WordPiece tokens + [SEP], truncated to MAX_TOKENS.
// ponytail: no accent stripping or CJK splitting (Python's BertNormalizer does both);
// fine for English queries, port them if non-English search matters.
pub fn encode(vocab: &HashMap<String, i64>, text: &str) -> Vec<i64> {
    let id = |t: &str| vocab.get(t).copied().unwrap_or(100);
    let unk = id("[UNK]");
    let mut ids = vec![id("[CLS]")];
    for word in basic_tokens(text) {
        ids.extend(wordpiece(vocab, &word, unk));
    }
    ids.truncate(MAX_TOKENS - 1);
    ids.push(id("[SEP]"));
    ids
}

fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace() && !c.is_control())
}

fn basic_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    for c in text.to_lowercase().chars() {
        if c == '\0' || c == '\u{fffd}' || (c.is_control() && !c.is_whitespace()) {
            continue;
        }
        if c.is_whitespace() || is_punct(c) {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            if is_punct(c) {
                tokens.push(c.to_string());
            }
        } else {
            word.push(c);
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
    tokens
}

// Greedy longest-match-first; continuation pieces carry the "##" prefix.
fn wordpiece(vocab: &HashMap<String, i64>, word: &str, unk: i64) -> Vec<i64> {
    let chars: Vec<char> = word.chars().collect();
    if chars.len() > MAX_WORD_CHARS {
        return vec![unk];
    }
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let found = (start + 1..=chars.len()).rev().find_map(|end| {
            let piece: String = chars[start..end].iter().collect();
            let piece = if start > 0 {
                format!("##{piece}")
            } else {
                piece
            };
            vocab.get(&piece).map(|&id| (id, end))
        });
        let Some((id, end)) = found else {
            return vec![unk];
        };
        pieces.push(id);
        start = end;
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_splits_punctuation_and_subwords() {
        let vocab: HashMap<String, i64> = [
            ("[CLS]", 101),
            ("[SEP]", 102),
            ("[UNK]", 100),
            ("hello", 7592),
            (",", 1010),
            ("spread", 20861),
            ("##sheet", 21030),
            ("!", 999),
        ]
        .into_iter()
        .map(|(t, i)| (t.to_string(), i))
        .collect();
        assert_eq!(
            encode(&vocab, "Hello, Spreadsheet!"),
            vec![101, 7592, 1010, 20861, 21030, 999, 102]
        );
        assert_eq!(encode(&vocab, "zzz"), vec![101, 100, 102]);
        assert_eq!(encode(&vocab, &"hello ".repeat(300)).len(), MAX_TOKENS);
    }

    // Compares against Python's fastembed output for the same sentence: cargo test -- --ignored
    #[test]
    #[ignore]
    fn matches_python_fastembed() {
        let dir = std::fs::read_dir(
            "D:/GitHub/Vesper/.claude/data/fastembed-cache/models--qdrant--all-MiniLM-L6-v2-onnx/snapshots",
        )
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
        let mut embedder = Embedder::load(&dir).unwrap();
        let text = "Where did I park the budget spreadsheet?";
        assert_eq!(
            encode(&embedder.vocab, text),
            vec![
                101, 2073, 2106, 1045, 2380, 1996, 5166, 20861, 21030, 2102, 1029, 102
            ]
        );
        let v = embedder.embed(text).unwrap();
        let python = [0.00788, 0.04116, -0.06653, 0.05462, 0.05671];
        for (a, b) in v.iter().zip(python) {
            assert!((a - b).abs() < 1e-4, "{:?}", &v[..5]);
        }
    }
}
