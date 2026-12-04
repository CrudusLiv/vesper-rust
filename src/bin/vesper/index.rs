// Python Vesper's memory_index.py: keeps memory.db (chunks + FTS5 + sqlite-vec) in step with the
// vault, re-embedding only files whose content hash changed.
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

const INCLUDE_FILES: &[&str] = &[
    "SOUL.md",
    "USER.md",
    "MEMORY.md",
    "MEMORY-archive.md",
    "HEARTBEAT.md",
];
const INCLUDE_DIRS: &[&str] = &[
    "projects",
    "research",
    "goals",
    "daily",
    "drafts/sent",
    "coursework",
    "concepts",
    "notes",
];
// About 400 tokens per chunk with a 50-token overlap, in characters.
const TARGET_CHARS: usize = 1600;
const OVERLAP_CHARS: usize = 200;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (path TEXT PRIMARY KEY, mtime REAL NOT NULL, hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS chunks (
    id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL, heading TEXT,
    content TEXT NOT NULL, mtime REAL NOT NULL, hash TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS idx_chunks_path ON chunks(path);
CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
    content, content='chunks', content_rowid='id', tokenize='porter unicode61');
CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_fts(rowid, content) VALUES (new.id, new.content);
END;
CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, content) VALUES('delete', old.id, old.content);
END;
CREATE TRIGGER IF NOT EXISTS chunks_au AFTER UPDATE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, content) VALUES('delete', old.id, old.content);
    INSERT INTO chunks_fts(rowid, content) VALUES (new.id, new.content);
END;
CREATE VIRTUAL TABLE IF NOT EXISTS chunks_vec USING vec0(embedding float[384]);
";

// (heading, body) per ATX-heading section; the heading is the latest one above the body.
fn split_by_headings(text: &str) -> Vec<(String, String)> {
    let mut sections = Vec::new();
    let mut heading = String::new();
    let mut body: Vec<&str> = Vec::new();
    let mut flush = |heading: &str, body: &mut Vec<&str>| {
        let text = body.join("\n").trim().to_string();
        if !text.is_empty() {
            sections.push((heading.to_string(), text));
        }
        body.clear();
    };
    for line in text.split('\n') {
        let hashes = line.chars().take_while(|&c| c == '#').count();
        let title = line[hashes..].strip_prefix([' ', '\t']).map(str::trim);
        match title {
            Some(title) if (1..=6).contains(&hashes) && !title.is_empty() => {
                flush(&heading, &mut body);
                heading = title.to_string();
            }
            _ => body.push(line),
        }
    }
    flush(&heading, &mut body);
    sections
}

// Sliding window over characters, breaking at a paragraph in the window's second half if there is one.
fn split_by_size(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= TARGET_CHARS {
        return if text.trim().is_empty() {
            vec![]
        } else {
            vec![text.to_string()]
        };
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < chars.len() {
        let mut end = (pos + TARGET_CHARS).min(chars.len());
        if end < chars.len() {
            let from = pos + TARGET_CHARS / 2;
            if let Some(para) = (from..end.saturating_sub(1))
                .rev()
                .find(|&i| chars[i] == '\n' && chars[i + 1] == '\n')
            {
                end = para;
            }
        }
        let piece: String = chars[pos..end].iter().collect();
        if !piece.trim().is_empty() {
            out.push(piece.trim().to_string());
        }
        if end >= chars.len() {
            break;
        }
        pos = end.saturating_sub(OVERLAP_CHARS).max(pos + 1);
    }
    out
}

pub fn chunk_markdown(text: &str) -> Vec<(String, String)> {
    let mut sections = split_by_headings(text);
    if sections.is_empty() {
        sections.push((String::new(), text.to_string()));
    }
    sections
        .into_iter()
        .flat_map(|(heading, body)| {
            split_by_size(&body)
                .into_iter()
                .map(move |piece| (heading.clone(), piece))
        })
        .collect()
}

fn discover(vault: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "md") {
                out.push(path);
            }
        }
    }
    let mut files: Vec<PathBuf> = INCLUDE_FILES
        .iter()
        .map(|f| vault.join(f))
        .filter(|p| p.is_file())
        .collect();
    for dir in INCLUDE_DIRS {
        walk(&vault.join(dir), &mut files);
    }
    files
}

fn relative(vault: &Path, path: &Path) -> String {
    path.strip_prefix(vault)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn remove(conn: &Connection, rel: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM chunks_vec WHERE rowid IN (SELECT id FROM chunks WHERE path = ?1)",
        [rel],
    )?;
    conn.execute("DELETE FROM chunks WHERE path = ?1", [rel])?;
    conn.execute("DELETE FROM files WHERE path = ?1", [rel])?;
    Ok(())
}

// Returns (files re-indexed, files removed). `embed` turns chunk text into a 384-dim vector.
pub fn reindex(
    db: &Path,
    vault: &Path,
    embed: &mut dyn FnMut(&str) -> Option<Vec<f32>>,
) -> Result<(usize, usize), String> {
    crate::search::register_vec();
    let mut conn = Connection::open(db).map_err(|e| e.to_string())?;
    conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
    let files = discover(vault);
    let current: Vec<String> = files.iter().map(|p| relative(vault, p)).collect();

    let indexed: Vec<String> = conn
        .prepare("SELECT path FROM files")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .map_err(|e| e.to_string())?;
    let gone: Vec<&String> = indexed.iter().filter(|p| !current.contains(p)).collect();
    for rel in &gone {
        remove(&conn, rel).map_err(|e| e.to_string())?;
    }

    let mut changed = 0;
    for (path, rel) in files.iter().zip(&current) {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let hash: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()[..16]
            .to_string();
        let known: Option<String> = conn
            .query_row("SELECT hash FROM files WHERE path = ?1", [rel], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())?;
        if known.as_deref() == Some(&hash) {
            continue;
        }
        let mtime = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64());
        let text = String::from_utf8_lossy(&bytes);
        let chunks = chunk_markdown(&text);
        let mut vectors = Vec::with_capacity(chunks.len());
        for (_, content) in &chunks {
            vectors.push(embed(content).ok_or("the embedding model isn't available")?);
        }
        // One transaction per file: a crash never leaves a file half-indexed.
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        remove(&tx, rel).map_err(|e| e.to_string())?;
        for ((heading, content), vector) in chunks.iter().zip(vectors) {
            tx.execute(
                "INSERT INTO chunks(path, heading, content, mtime, hash) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![rel, heading, content, mtime, hash],
            )
            .map_err(|e| e.to_string())?;
            let blob: Vec<u8> = vector.iter().flat_map(|f| f.to_le_bytes()).collect();
            tx.execute(
                "INSERT INTO chunks_vec(rowid, embedding) VALUES (?1, ?2)",
                params![tx.last_insert_rowid(), blob],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO files(path, mtime, hash) VALUES (?1, ?2, ?3)",
            params![rel, mtime, hash],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        changed += 1;
    }
    Ok((changed, gone.len()))
}

// The heartbeat's memory_index task.
pub fn run(conf: &serde_json::Value) -> Result<(usize, usize), String> {
    let vault = crate::config::vault_dir(conf).ok_or("no vault configured")?;
    reindex(&crate::search::index_path(), &vault, &mut |text| {
        crate::search::embed(text)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_follow_headings_and_size_like_python() {
        let md = "intro line\n# Title\nbody one\n\n## Sub\nbody two\n#hashtag stays body";
        let chunks = chunk_markdown(md);
        assert_eq!(
            chunks,
            vec![
                (String::new(), "intro line".to_string()),
                ("Title".to_string(), "body one".to_string()),
                (
                    "Sub".to_string(),
                    "body two\n#hashtag stays body".to_string()
                ),
            ]
        );
        let long = format!("{}\n\n{}", "a".repeat(1000), "b".repeat(1000));
        let pieces = split_by_size(&long);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0], "a".repeat(1000));
        // The second window starts 200 chars before the break, so the boundary is shared.
        assert!(pieces[1].starts_with(&"a".repeat(198)));
        // Multi-byte text never splits inside a character.
        assert!(!split_by_size(&"é".repeat(5000)).is_empty());
    }

    // Indexes the real vault with the real model into a scratch db: cargo test -- --ignored
    #[test]
    #[ignore]
    fn indexes_the_real_vault() {
        crate::adopt_python_data();
        let vault = crate::config::vault_dir(&crate::config::load()).unwrap();
        let db = std::env::temp_dir().join(format!("vesper-real-index-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let (files, _) = reindex(&db, &vault, &mut |t| crate::search::embed(t)).unwrap();
        assert!(files > 100, "{files} files");
        let conn = Connection::open(&db).unwrap();
        let chunks: i64 = conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
            .unwrap();
        eprintln!("{files} files, {chunks} chunks");
        drop(conn);
        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn reindex_is_incremental_and_drops_deleted_files() {
        let dir = std::env::temp_dir().join(format!("vesper-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let vault = dir.join("vault");
        std::fs::create_dir_all(vault.join("notes")).unwrap();
        std::fs::create_dir_all(vault.join("private")).unwrap();
        std::fs::write(vault.join("MEMORY.md"), "# Memory\nlikes rust").unwrap();
        std::fs::write(vault.join("notes/a.md"), "# A\nalpha note").unwrap();
        std::fs::write(vault.join("private/x.md"), "never indexed").unwrap();
        let db = dir.join("memory.db");
        let mut calls = 0;
        let mut embed = |_: &str| {
            calls += 1;
            Some(vec![0.1f32; 384])
        };
        assert_eq!(reindex(&db, &vault, &mut embed).unwrap(), (2, 0));
        assert_eq!(reindex(&db, &vault, &mut embed).unwrap(), (0, 0));
        std::fs::write(vault.join("notes/a.md"), "# A\nalpha changed").unwrap();
        std::fs::remove_file(vault.join("MEMORY.md")).unwrap();
        assert_eq!(reindex(&db, &vault, &mut embed).unwrap(), (1, 1));
        assert_eq!(calls, 3);

        let conn = Connection::open(&db).unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM chunks"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM chunks_vec"), 1);
        assert_eq!(
            count("SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH 'changed'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH 'rust'"),
            0
        );
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
