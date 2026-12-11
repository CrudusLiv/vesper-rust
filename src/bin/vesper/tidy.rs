// Downloads tidying: loose files are sorted into Images, Documents, Installers and so on, inside
// the Downloads folder itself. `plan` only looks; `apply` moves (tools.rs asks the user first).
// Never overwrites, never touches folders, partial downloads, secrets, or anything modified
// recently (it may still be open or downloading).
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const KINDS: &[(&str, &[&str])] = &[
    (
        "Images",
        &["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "heic"],
    ),
    (
        "Documents",
        &[
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "csv", "rtf", "epub",
        ],
    ),
    ("Installers", &["exe", "msi", "msix", "appx"]),
    ("Archives", &["zip", "7z", "rar", "tar", "gz"]),
    ("Video", &["mp4", "mkv", "mov", "avi", "webm"]),
    ("Audio", &["mp3", "wav", "flac", "m4a", "ogg"]),
];
const PARTIAL: &[&str] = &["crdownload", "part", "partial", "tmp", "download"];
const SETTLE: Duration = Duration::from_secs(600);

pub fn downloads_dir() -> PathBuf {
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Downloads")
}

fn kind(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_lowercase();
    if PARTIAL.contains(&ext.as_str()) {
        return None;
    }
    KINDS
        .iter()
        .find(|(_, exts)| exts.contains(&ext.as_str()))
        .map(|(folder, _)| *folder)
}

// (file, folder it would go to) for each loose file that is safe to move.
pub fn plan(dir: &Path, now: SystemTime) -> Vec<(PathBuf, &'static str)> {
    let mut moves: Vec<(PathBuf, &'static str)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| {
            let age = e.metadata().and_then(|m| m.modified()).ok();
            age.is_some_and(|m| now.duration_since(m).is_ok_and(|d| d >= SETTLE))
        })
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let folder = kind(&name).filter(|_| !name.starts_with('~'))?;
            (!crate::safety::is_secret(&e.path())).then(|| (e.path(), folder))
        })
        .collect();
    moves.sort();
    moves
}

pub fn report(dir: &Path, moves: &[(PathBuf, &str)]) -> String {
    if moves.is_empty() {
        return "nothing to tidy: no loose files old enough to move.".into();
    }
    let mut lines: Vec<String> = moves
        .iter()
        .map(|(from, folder)| {
            let name = from.file_name().unwrap_or_default().to_string_lossy();
            format!("{name} -> {folder}")
        })
        .collect();
    lines.insert(0, format!("{} files in {}:", moves.len(), dir.display()));
    lines.join("\n")
}

// A name that doesn't exist in `dest` yet: "a.pdf", then "a (2).pdf", "a (3).pdf"...
fn free_name(dest: &Path, name: &str) -> PathBuf {
    let first = dest.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s, format!(".{e}")),
        None => (name, String::new()),
    };
    (2..)
        .map(|n| dest.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .expect("an unused name exists")
}

pub fn apply(dir: &Path, moves: &[(PathBuf, &str)]) -> Result<String, String> {
    let mut moved = 0;
    let mut failed = Vec::new();
    for (from, folder) in moves {
        let dest = dir.join(folder);
        let name = from.file_name().unwrap_or_default().to_string_lossy();
        let done = std::fs::create_dir_all(&dest)
            .and_then(|()| std::fs::rename(from, free_name(&dest, &name)));
        match done {
            Ok(()) => moved += 1,
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    if failed.is_empty() {
        Ok(format!(
            "moved {moved} files into folders in {}",
            dir.display()
        ))
    } else {
        Err(format!("moved {moved}, but {}", failed.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vesper-tidy-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn files_are_sorted_by_type_and_partials_are_left() {
        assert_eq!(kind("Cat.PNG"), Some("Images"));
        assert_eq!(kind("setup.exe"), Some("Installers"));
        assert_eq!(kind("movie.mp4.crdownload"), None);
        assert_eq!(kind("notes"), None);
        assert_eq!(kind("weird.xyz"), None);
    }

    #[test]
    fn plan_skips_folders_unknown_types_and_fresh_files_and_apply_never_overwrites() {
        let dir = scratch("plan");
        fs::write(dir.join("a.pdf"), "1").unwrap();
        fs::write(dir.join("b.xyz"), "1").unwrap();
        fs::create_dir(dir.join("Images")).unwrap();
        fs::write(dir.join("Images").join("a.pdf"), "old").unwrap();
        let later = SystemTime::now() + Duration::from_secs(3600);
        // Just written, so too fresh to touch.
        assert!(plan(&dir, SystemTime::now()).is_empty());
        let moves = plan(&dir, later);
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0].1, "Documents");
        apply(&dir, &moves).unwrap();
        assert!(dir.join("Documents").join("a.pdf").exists());
        assert!(!dir.join("a.pdf").exists());
        // A same-named file already there is kept, not replaced.
        fs::write(dir.join("a.pdf"), "2").unwrap();
        apply(&dir, &plan(&dir, later)).unwrap();
        assert!(dir.join("Documents").join("a (2).pdf").exists());
        assert_eq!(
            fs::read_to_string(dir.join("Documents").join("a.pdf")).unwrap(),
            "1"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
