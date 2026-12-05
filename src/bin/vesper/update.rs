// Self-update from the git checkout Vesper was built from: pull, rebuild, restart while you're away.
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const REPO: &str = env!("CARGO_MANIFEST_DIR");
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
// An automatic update only restarts Vesper once you've been away this long.
const IDLE_BEFORE_RESTART: u64 = 5 * 60;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

static REQUESTED: AtomicBool = AtomicBool::new(false);

// The tray's "Update Vesper": check now, and restart as soon as a build is ready.
pub fn request() {
    REQUESTED.store(true, Ordering::Relaxed);
}

pub fn spawn(auto: bool, notify: impl Fn(String) + Send + 'static) {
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
                match behind() {
                    Ok(0) => {
                        restart_now = false;
                        if manual {
                            notify("Vesper is up to date.".into());
                        }
                    }
                    Ok(n) => {
                        notify(format!(
                            "Updating Vesper: {n} new change(s), building in the background."
                        ));
                        match build() {
                            Ok(()) => {
                                built = true;
                                if !restart_now {
                                    notify(
                                        "Update ready. Vesper restarts next time you step away."
                                            .into(),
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
                restart();
            }
        }
    });
}

fn run(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Result<String, String> {
    let program = program.as_ref();
    let out = Command::new(program)
        .args(args)
        .current_dir(REPO)
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .output()
        .map_err(|e| format!("{}: {e}", program.to_string_lossy()))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(err
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("failed")
        .trim()
        .to_string())
}

// Autostart doesn't always inherit a PATH with cargo on it.
fn cargo() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join(r".cargo\bin\cargo.exe"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| "cargo".into())
}

// The commit this exe was built from; empty if git wasn't available at build time.
const BUILT_FROM: &str = env!("VESPER_COMMIT");

// Commits upstream has that the running exe doesn't. Counting from the checkout's HEAD instead
// said "up to date" whenever the folder had been pulled (or pushed from) but not rebuilt.
// Err when the checkout can't update itself.
fn behind() -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if !exe.starts_with(REPO) {
        return Err("this copy wasn't built from its source folder".into());
    }
    if !run("git", &["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        return Err("the source folder has uncommitted changes".into());
    }
    run("git", &["fetch", "--quiet"])?;
    let built = if BUILT_FROM.is_empty() {
        "HEAD"
    } else {
        BUILT_FROM
    };
    let count = run("git", &["rev-list", "--count", &format!("{built}..@{{u}}")])?;
    count
        .parse()
        .map_err(|_| format!("unexpected git output: {count}"))
}

fn build() -> Result<(), String> {
    run("git", &["pull", "--ff-only", "--quiet"])?;
    // Windows won't overwrite a running exe but will rename one, so cargo can write a fresh vesper.exe.
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let old = exe.with_extension("old.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| format!("couldn't move the running exe aside: {e}"))?;
    // CI's prebuilt exe takes seconds; compiling here takes minutes, so it's only the fallback.
    download_prebuilt()
        .or_else(|_| run(cargo(), &["build", "--release", "--bin", "vesper"]).map(drop))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&exe);
            let _ = std::fs::rename(&old, &exe);
        })
}

// CI publishes each main build as the "latest" release, tagged with the commit it was built from.
fn download_prebuilt() -> Result<(), String> {
    let head = run("git", &["rev-parse", "HEAD"])?;
    let slug = github_slug(&run("git", &["remote", "get-url", "origin"])?)
        .ok_or("origin isn't a GitHub repo")?;
    let release: serde_json::Value = crate::http()
        .get(format!(
            "https://api.github.com/repos/{slug}/releases/tags/latest"
        ))
        .header("User-Agent", "vesper")
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())?;
    if release["target_commitish"].as_str() != Some(head.as_str()) {
        return Err("no prebuilt exe for this commit yet".into());
    }
    let url = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"] == "vesper.exe")
        .and_then(|a| a["browser_download_url"].as_str())
        .ok_or("release has no vesper.exe")?;
    // Its own agent: the shared one gives up after 30s, too short for an ~80 MB exe.
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(600)))
            .build(),
    );
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    let mut file = std::fs::File::create(fresh_exe()).map_err(|e| e.to_string())?;
    std::io::copy(&mut response.body_mut().as_reader(), &mut file).map_err(|e| e.to_string())?;
    Ok(())
}

// "https://github.com/owner/repo.git" or "git@github.com:owner/repo" -> "owner/repo".
fn github_slug(remote: &str) -> Option<String> {
    let (_, path) = remote.trim().split_once("github.com")?;
    let slug = path.trim_start_matches([':', '/']).trim_end_matches(".git");
    (slug.split('/').count() == 2).then(|| slug.to_string())
}

fn restart() -> ! {
    crate::speak::restore_all();
    let _ = Command::new(fresh_exe()).arg("--restarted").spawn();
    std::process::exit(0);
}

// Not current_exe: after the rename that may name the old binary.
fn fresh_exe() -> PathBuf {
    PathBuf::from(REPO).join(r"target\release\vesper.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_slug_reads_https_and_ssh_remotes() {
        assert_eq!(
            github_slug("https://github.com/a/b.git\n").as_deref(),
            Some("a/b")
        );
        assert_eq!(github_slug("git@github.com:a/b").as_deref(), Some("a/b"));
        assert_eq!(github_slug("https://gitlab.com/a/b"), None);
    }
}
