// Self-update: download the CI-built release for the newest main commit, swap it in, and restart
// while you're away. Needs no git, cargo or source folder, so installed copies update too.
use std::fs;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const SLUG: &str = "CrudusLiv/vesper-rust";
// Only a checkout of this repo (a dev build) has this folder; installed copies never do.
const REPO: &str = env!("CARGO_MANIFEST_DIR");
// CI takes ~10 minutes, so this is how soon after a build finishes you hear about it. GitHub allows
// 60 unauthenticated API calls an hour; this uses 6.
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);
// An automatic update only restarts Vesper once you've been away this long.
const IDLE_BEFORE_RESTART: u64 = 5 * 60;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static REQUESTED: AtomicBool = AtomicBool::new(false);

// The tray's "Update Vesper": check now, and restart as soon as a build is ready.
pub fn request() {
    REQUESTED.store(true, Ordering::Relaxed);
}

pub fn spawn(auto: bool, notify: impl Fn(String) + Send + 'static) {
    // Captured before any rename: afterwards current_exe may name the old binary.
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    thread::spawn(move || {
        let mut last_check: Option<Instant> = None;
        let (mut built, mut restart_now) = (false, false);
        loop {
            thread::sleep(Duration::from_secs(30));
            let manual = REQUESTED.swap(false, Ordering::Relaxed);
            restart_now |= manual;
            let due = auto && last_check.is_none_or(|t| t.elapsed() >= CHECK_EVERY);
            if !built && (manual || due) {
                last_check = Some(Instant::now());
                match newer() {
                    Ok(None) => {
                        restart_now = false;
                        if manual {
                            notify("Vesper is up to date.".into());
                        }
                    }
                    Ok(Some(url)) => {
                        // A toast too, even with the window open: this is news worth seeing.
                        let announce = |text: &str| {
                            notify(text.into());
                            crate::toast::show("Vesper update", text);
                        };
                        announce("Update available. Downloading it now.");
                        match download(&url, &exe).and_then(|zip| apply(&zip, &exe)) {
                            Ok(()) => {
                                built = true;
                                if !restart_now {
                                    announce(
                                        "Update ready. Right-click the tray icon and choose Update Vesper to restart now, or it restarts when you step away.",
                                    );
                                }
                            }
                            Err(e) => {
                                restart_now = false;
                                notify(format!("Vesper update failed: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        restart_now = false;
                        if manual {
                            notify(format!("Can't update Vesper: {e}"));
                        }
                    }
                }
            }
            if built && (restart_now || crate::sense::idle_seconds() >= IDLE_BEFORE_RESTART) {
                restart(&exe);
            }
        }
    });
}

// The commit this exe was built from; empty if git wasn't available at build time.
const BUILT_FROM: &str = env!("VESPER_COMMIT");

// CI publishes each green main build as the "latest" release, tagged with its commit. Some(zip
// url) when that isn't the commit this exe was built from.
fn newer() -> Result<Option<String>, String> {
    if BUILT_FROM.is_empty() {
        return Err("this build doesn't know which commit it came from".into());
    }
    let release: serde_json::Value = crate::http()
        .get(format!(
            "https://api.github.com/repos/{SLUG}/releases/tags/latest"
        ))
        .header("User-Agent", "vesper")
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())?;
    let commit = release["target_commitish"]
        .as_str()
        .ok_or("the release has no commit")?;
    if commit == BUILT_FROM || ahead_of(commit) {
        return Ok(None);
    }
    release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"] == "vesper.zip")
        .and_then(|a| a["browser_download_url"].as_str())
        .map(|url| Some(url.to_string()))
        .ok_or_else(|| "the release has no vesper.zip".into())
}

// A dev build with unpushed commits is ahead of the release; "updating" would downgrade it.
// Best effort: without the checkout or git this is simply false.
fn ahead_of(commit: &str) -> bool {
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(REPO)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success())
    };
    git(&["fetch", "--quiet"]) && git(&["merge-base", "--is-ancestor", commit, BUILT_FROM])
}

// Next to the exe, so the later renames never cross a drive.
fn download(url: &str, exe: &Path) -> Result<PathBuf, String> {
    // Its own agent: the shared one gives up after 30s, too short for an ~80 MB download.
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(600)))
            .build(),
    );
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    let path = exe.with_file_name("vesper-update.zip");
    let mut file = fs::File::create(&path).map_err(|e| e.to_string())?;
    std::io::copy(&mut response.body_mut().as_reader(), &mut file).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;
    Ok(path)
}

// Unpacks vesper.exe and ui/ from the zip and swaps them in. Windows won't overwrite a running
// exe but will rename one, so the old one moves aside; any failure puts everything back.
fn apply(zip: &Path, exe: &Path) -> Result<(), String> {
    let dir = exe.parent().ok_or("the exe has no folder")?;
    let stage = dir.join("vesper-update");
    let result = swap(zip, exe, dir, &stage);
    let _ = fs::remove_dir_all(&stage);
    let _ = fs::remove_file(zip);
    result
}

fn swap(zip: &Path, exe: &Path, dir: &Path, stage: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(stage);
    let file = fs::File::open(zip).map_err(|e| e.to_string())?;
    zip::ZipArchive::new(file)
        .and_then(|mut archive| archive.extract(stage))
        .map_err(|e| format!("bad update archive: {e}"))?;
    let fresh = stage.join("vesper.exe");
    if !fresh.is_file() {
        return Err("the update archive has no vesper.exe".into());
    }
    let old = exe.with_extension("old.exe");
    let _ = fs::remove_file(&old);
    fs::rename(exe, &old).map_err(|e| format!("couldn't move the running exe aside: {e}"))?;
    if let Err(e) = fs::rename(&fresh, exe) {
        let _ = fs::rename(&old, exe);
        return Err(format!("couldn't put the new exe in place: {e}"));
    }
    // The UI files ship beside the exe too; a failed swap here keeps the old ones.
    let (ui, ui_old) = (dir.join("ui"), dir.join("ui.old"));
    if stage.join("ui").is_dir() {
        let _ = fs::remove_dir_all(&ui_old);
        let had_old = fs::rename(&ui, &ui_old).is_ok();
        if fs::rename(stage.join("ui"), &ui).is_err() && had_old {
            let _ = fs::rename(&ui_old, &ui);
        }
        let _ = fs::remove_dir_all(&ui_old);
    }
    Ok(())
}

fn restart(exe: &Path) -> ! {
    crate::speak::restore_all();
    let _ = Command::new(exe).arg("--restarted").spawn();
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::{SimpleFileOptions, ZipWriter};

    #[test]
    fn apply_swaps_exe_and_ui_and_keeps_the_old_exe_aside() {
        let dir = std::env::temp_dir().join(format!("vesper-update-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ui")).unwrap();
        let exe = dir.join("vesper.exe");
        fs::write(&exe, "old exe").unwrap();
        fs::write(dir.join("ui/orb.html"), "old ui").unwrap();

        let zip = dir.join("vesper-update.zip");
        let mut writer = ZipWriter::new(fs::File::create(&zip).unwrap());
        for (name, body) in [("vesper.exe", "new exe"), ("ui/orb.html", "new ui")] {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        writer.finish().unwrap();

        apply(&zip, &exe).unwrap();
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new exe");
        assert_eq!(
            fs::read_to_string(dir.join("vesper.old.exe")).unwrap(),
            "old exe"
        );
        assert_eq!(
            fs::read_to_string(dir.join("ui/orb.html")).unwrap(),
            "new ui"
        );
        assert!(!zip.exists() && !dir.join("vesper-update").exists());

        // A broken archive changes nothing.
        fs::write(&zip, "not a zip").unwrap();
        assert!(apply(&zip, &exe).is_err());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new exe");
        let _ = fs::remove_dir_all(&dir);
    }
}
