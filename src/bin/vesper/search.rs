use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};

use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

use crate::embed::Embedder;

// Python's memory_search.py: candidates per side, then a 0.7 vector / 0.3 keyword blend.
const VEC_TOP_N: usize = 50;
const FTS_TOP_N: usize = 50;
const VEC_WEIGHT: f64 = 0.7;
const SNIPPET_CHARS: usize = 150;

// The index and the MiniLM model are maintained by Python Vesper's second-brain jobs,
// which stay in Python; Rust only reads them.
fn index_path() -> PathBuf {
    PathBuf::from(crate::PYTHON_VESPER).join(".claude/data/memory.db")
}

fn model_dir() -> Option<PathBuf> {
    let snapshots = PathBuf::from(crate::PYTHON_VESPER)
        .join(".claude/data/fastembed-cache/models--qdrant--all-MiniLM-L6-v2-onnx/snapshots");
    std::fs::read_dir(snapshots)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join("model.onnx").is_file())
}

static EMBEDDER: OnceLock<Option<Mutex<Embedder>>> = OnceLock::new();

fn embed(query: &str) -> Option<Vec<f32>> {
    let embedder = EMBEDDER.get_or_init(|| {
        model_dir()
            .and_then(|dir| Embedder::load(&dir).ok())
            .map(Mutex::new)
    });
    embedder.as_ref()?.lock().ok()?.embed(query).ok()
}

pub fn search_vault(query: &str, top_k: usize) -> String {
    let path = index_path();
    if !path.is_file() {
        return "Search index not built. Run: py .claude/scripts/memory/memory_index.py".into();
    }
    match hybrid(&path, query, top_k) {
        Ok(hits) => format_hits(query, &hits),
        Err(e) => format!("Search error: {e}"),
    }
}

struct Hit {
    path: String,
    heading: String,
    content: String,
}

fn hybrid(db: &Path, query: &str, top_k: usize) -> rusqlite::Result<Vec<Hit>> {
    static VEC_EXTENSION: Once = Once::new();
    // Registers sqlite-vec for every connection opened afterwards in this process.
    VEC_EXTENSION.call_once(|| unsafe {
        type Init = unsafe extern "C" fn(
            *mut rusqlite::ffi::sqlite3,
            *mut *mut std::ffi::c_char,
            *const rusqlite::ffi::sqlite3_api_routines,
        ) -> std::ffi::c_int;
        let init: Init = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
        rusqlite::ffi::sqlite3_auto_extension(Some(init));
    });
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;

    // Without the model (not downloaded, or ONNX failed) search degrades to keyword-only.
    let vector = match embed(query) {
        Some(qvec) => {
            let blob: Vec<u8> = qvec.iter().flat_map(|f| f.to_le_bytes()).collect();
            let mut stmt = conn.prepare(
                "SELECT c.id, vec_distance_cosine(v.embedding, ?1) AS dist
                 FROM chunks c JOIN chunks_vec v ON c.id = v.rowid
                 ORDER BY dist ASC LIMIT ?2",
            )?;
            stmt.query_map(params![blob, VEC_TOP_N as i64], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<Vec<(i64, f64)>>>()?
        }
        None => Vec::new(),
    };
    let safe = fts_safe(query);
    let keyword = if safe.is_empty() {
        Vec::new()
    } else {
        let mut stmt = conn.prepare(
            "SELECT c.id, bm25(chunks_fts) AS score
             FROM chunks_fts JOIN chunks c ON c.id = chunks_fts.rowid
             WHERE chunks_fts MATCH ?1 ORDER BY score ASC LIMIT ?2",
        )?;
        stmt.query_map(params![safe, FTS_TOP_N as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<(i64, f64)>>>()?
    };

    let mut hits = Vec::new();
    for (id, _) in merge(&vector, &keyword, top_k) {
        let hit = conn.query_row(
            "SELECT path, COALESCE(heading, ''), content FROM chunks WHERE id = ?1",
            params![id],
            |r| {
                Ok(Hit {
                    path: r.get(0)?,
                    heading: r.get(1)?,
                    content: r.get(2)?,
                })
            },
        );
        if let Ok(hit) = hit {
            hits.push(hit);
        }
    }
    Ok(hits)
}

// FTS5 treats punctuation as syntax; keep only word characters and spaces.
pub fn fts_safe(query: &str) -> String {
    query
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

// Lower raw scores are better for both cosine distance and bm25; map to 0..1 with 1 = best.
fn normalise_inverted(scored: &[(i64, f64)]) -> HashMap<i64, f64> {
    let lo = scored.iter().map(|s| s.1).fold(f64::INFINITY, f64::min);
    let hi = scored.iter().map(|s| s.1).fold(f64::NEG_INFINITY, f64::max);
    scored
        .iter()
        .map(|&(id, s)| {
            (
                id,
                if hi == lo {
                    1.0
                } else {
                    1.0 - (s - lo) / (hi - lo)
                },
            )
        })
        .collect()
}

pub fn merge(vector: &[(i64, f64)], keyword: &[(i64, f64)], top_k: usize) -> Vec<(i64, f64)> {
    let (vec_n, fts_n) = (normalise_inverted(vector), normalise_inverted(keyword));
    let mut ids: Vec<i64> = vec_n.keys().chain(fts_n.keys()).copied().collect();
    ids.sort_unstable();
    ids.dedup();
    let mut merged: Vec<(i64, f64)> = ids
        .into_iter()
        .map(|id| {
            let score = VEC_WEIGHT * vec_n.get(&id).unwrap_or(&0.0)
                + (1.0 - VEC_WEIGHT) * fts_n.get(&id).unwrap_or(&0.0);
            (id, score)
        })
        .collect();
    merged.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    merged.truncate(top_k);
    merged
}

fn format_hits(query: &str, hits: &[Hit]) -> String {
    if hits.is_empty() {
        return format!("No results for: {query:?}");
    }
    let mut lines = vec![format!("{} result(s) for {query:?}:", hits.len())];
    for (i, hit) in hits.iter().enumerate() {
        let snippet: String = hit.content.chars().take(SNIPPET_CHARS).collect();
        let heading = if hit.heading.is_empty() {
            String::new()
        } else {
            format!(" > {}", hit.heading)
        };
        lines.push(format!("{}. [{}]{heading}: {snippet}...", i + 1, hit.path));
    }
    lines.join("\n")
}

pub fn top_k(args: &Value) -> usize {
    args["top_k"]
        .as_u64()
        .map_or(5, |k| k.clamp(1, 20) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_blends_normalised_scores_like_python() {
        // Vector: id 1 best, id 2 worst. Keyword: id 2 best, id 3 worst.
        let merged = merge(&[(1, 0.1), (2, 0.5)], &[(2, -9.0), (3, -1.0)], 10);
        let ids: Vec<i64> = merged.iter().map(|m| m.0).collect();
        assert_eq!(ids, vec![1, 2, 3]);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(merged[0].1, 0.7) && close(merged[1].1, 0.3) && close(merged[2].1, 0.0));
        assert_eq!(merge(&[(1, 0.1), (2, 0.5)], &[], 1).len(), 1);
        assert!(merge(&[], &[], 5).is_empty());
    }

    #[test]
    fn fts_safe_strips_query_syntax() {
        assert_eq!(fts_safe("budget: \"Q3\" (draft)*"), "budget Q3 draft");
        assert_eq!(fts_safe("?!"), "");
    }

    // Reads the real index in D:\GitHub\Vesper: cargo test -- --ignored
    #[test]
    #[ignore]
    fn searches_the_real_vault_index() {
        let out = search_vault("budget money spending", 3);
        assert!(out.contains("result(s) for"), "{out}");
    }
}
