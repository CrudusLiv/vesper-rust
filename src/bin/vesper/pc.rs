use std::os::windows::process::CommandExt;
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde_json::Value;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, keybd_event,
};
use windows::Win32::UI::Shell::{
    SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowTextW, IsWindowVisible, PostMessageW,
    SHOW_WINDOW_CMD, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindow,
    WM_CLOSE,
};
use windows::core::BOOL;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// (action, virtual key, what to say back) — Python's pc_control _MEDIA_VK/_LABELS.
const MEDIA: &[(&str, u8, &str)] = &[
    ("play_pause", 0xB3, "toggled play/pause"),
    ("next", 0xB0, "skipped to next track"),
    ("prev", 0xB1, "went back a track"),
    ("volume_up", 0xAF, "turned volume up"),
    ("volume_down", 0xAE, "turned volume down"),
    ("mute", 0xAD, "toggled mute"),
];

pub fn media_control(action: &str) -> String {
    let Some(&(_, vk, label)) = MEDIA.iter().find(|(name, ..)| *name == action) else {
        let valid: Vec<&str> = MEDIA.iter().map(|(name, ..)| *name).collect();
        return format!(
            "unknown media action: {action:?}. Valid: {}",
            valid.join(", ")
        );
    };
    unsafe {
        keybd_event(vk, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
    }
    label.to_string()
}

pub fn set_volume(level: i64) -> Result<String, String> {
    let level = level.clamp(0, 100);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
        let speakers = devices
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| e.to_string())?;
        let volume: IAudioEndpointVolume = speakers
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| e.to_string())?;
        volume
            .SetMasterVolumeLevelScalar(level as f32 / 100.0, std::ptr::null())
            .map_err(|e| e.to_string())?;
    }
    Ok(format!("volume set to {level}%"))
}

// Windows' own apps by the names people say; not exes found by search, so safe to open by voice.
const BUILTIN_APPS: &[(&str, &str)] = &[
    ("file explorer", "explorer.exe"),
    ("explorer", "explorer.exe"),
    ("notepad", "notepad.exe"),
    ("calculator", "calc.exe"),
    ("task manager", "taskmgr.exe"),
    ("paint", "mspaint.exe"),
    ("snipping tool", "snippingtool.exe"),
    ("settings", "ms-settings:"),
];

// The Start Menu app whose name is, or best contains, what was said.
fn start_menu_app(name: &str) -> Option<String> {
    let apps = crate::apps::discover();
    apps.iter()
        .find(|(n, _)| n == name)
        .or_else(|| apps.iter().find(|(n, _)| n.contains(name)))
        .map(|(_, exe)| exe.clone())
}

// Hands a path, URL or exe to the shell, like double-clicking it.
fn shell_open(target: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let code = unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            &windows::core::HSTRING::from(target),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute reports success as any value above 32.
    match code.0 as isize {
        n if n > 32 => Ok(()),
        n => Err(format!("Windows couldn't open it (code {n})")),
    }
}

// Files open only if they are plain documents or media; anything else (scripts, installers,
// shortcuts, macro-enabled Office files, unknown types) is refused rather than guessed at.
const OPENABLE: &[&str] = &[
    "pdf", "txt", "md", "rtf", "csv", "log", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt",
    "ods", "odp", "png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "mp3", "wav", "flac", "m4a",
    "ogg", "mp4", "mkv", "mov", "avi", "webm",
];

// "my downloads folder" → C:\Users\x\Downloads; "recycle bin", "this pc" and "vault" work too.
fn known_folder(conf: &Value, said: &str) -> Option<String> {
    let said = said.trim().to_lowercase();
    let said = said.trim_start_matches("the ").trim_start_matches("my ");
    let said = said
        .trim_end_matches(" folder")
        .trim_end_matches(" directory")
        .trim();
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let in_home = |dir: &str| format!(r"{home}\{dir}");
    match said {
        "downloads" | "download" => Some(in_home("Downloads")),
        "documents" | "docs" => Some(in_home("Documents")),
        "desktop" => Some(in_home("Desktop")),
        "pictures" | "photos" | "images" => Some(in_home("Pictures")),
        "music" => Some(in_home("Music")),
        "videos" | "movies" => Some(in_home("Videos")),
        "home" | "user" => Some(home),
        "appdata" => std::env::var("APPDATA").ok(),
        "recycle bin" | "trash" | "bin" => Some("shell:RecycleBinFolder".into()),
        "this pc" | "my computer" | "computer" => Some("shell:MyComputerFolder".into()),
        "vault" | "notes" => crate::config::vault_dir(conf).map(|v| v.display().to_string()),
        _ => None,
    }
}

// Opens a folder in File Explorer or a file in its default app. Executables and scripts are
// refused: opening is for looking at things, not running them.
pub fn open_path(conf: &Value, said: &str) -> Result<String, String> {
    let said = said.trim().trim_matches('"');
    if said.is_empty() {
        return Err("no folder or file named".into());
    }
    // Network shares and device paths can load remote content or run things on open.
    if said.starts_with(r"\\") || said.starts_with("//") {
        return Err("I don't open network or device paths".into());
    }
    let path = if let Some(known) = known_folder(conf, said) {
        known
    } else if std::path::Path::new(said).is_absolute() {
        said.to_string()
    } else {
        crate::files::find_path(conf, said)
            .ok_or_else(|| format!("couldn't find a folder or file called {said:?}"))?
            .display()
            .to_string()
    };
    let shell = path.starts_with("shell:");
    if !shell {
        let p = std::path::Path::new(&path);
        if !p.exists() {
            return Err(format!("{said:?} doesn't exist"));
        }
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase());
        if p.is_file() && !ext.is_some_and(|e| OPENABLE.contains(&e.as_str())) {
            return Err("I only open folders, documents, pictures, audio and video".into());
        }
        if crate::safety::is_secret(p) {
            return Err("that holds credentials, so I won't open it".into());
        }
    }
    // A folder goes to Explorer by name so a window always opens, whatever handler is set.
    if shell || std::path::Path::new(&path).is_dir() {
        Command::new("explorer.exe")
            .arg(&path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| e.to_string())?;
    } else {
        shell_open(&path)?;
    }
    Ok(format!("opened {path}"))
}

// Config's pc_control_apps first, then (when `any`) Windows' own apps and the Start Menu. Voice
// asks use `any`; the ambient agent and modes stay on the config list.
pub fn launch_app(conf: &Value, name: &str, any: bool) -> String {
    let apps = conf["pc_control_apps"].as_object();
    let said = name.trim().to_lowercase();
    let target = apps
        .and_then(|apps| {
            apps.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .and_then(|(_, path)| path.as_str())
        })
        .map(str::to_string)
        .or_else(|| {
            if !any {
                return None;
            }
            BUILTIN_APPS
                .iter()
                .find(|(n, _)| *n == said)
                .map(|(_, exe)| exe.to_string())
                .or_else(|| start_menu_app(&said))
        });
    let Some(target) = target else {
        let mut allowed: Vec<&str> = apps
            .map(|a| a.keys().map(String::as_str).collect())
            .unwrap_or_default();
        allowed.sort();
        let allowed = if allowed.is_empty() {
            "(none configured)".to_string()
        } else {
            allowed.join(", ")
        };
        return if any {
            format!("couldn't find an app called {name:?}. Configured apps: {allowed}")
        } else {
            format!("{name:?} is not allowed. Configured apps: {allowed}")
        };
    };
    // `start` is the shell's open verb, like Python's os.startfile.
    match Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(target)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(_) => format!("launched {name}"),
        Err(e) => format!("failed to launch {name:?}: {e}"),
    }
}

pub fn visible_windows() -> Vec<(HWND, String)> {
    unsafe extern "system" fn collect(hwnd: HWND, found: LPARAM) -> BOOL {
        let found = unsafe { &mut *(found.0 as *mut Vec<(HWND, String)>) };
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
        if unsafe { IsWindowVisible(hwnd) }.as_bool() && len > 0 {
            found.push((hwnd, String::from_utf16_lossy(&buf[..len])));
        }
        true.into()
    }
    let mut found: Vec<(HWND, String)> = Vec::new();
    // EnumWindows calls `collect` once per window, handing back the pointer to `found`.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut found as isize)) };
    found
}

pub fn list_windows() -> String {
    let titles: Vec<String> = visible_windows().into_iter().map(|(_, t)| t).collect();
    if titles.is_empty() {
        "no visible windows found".into()
    } else {
        titles.join("\n")
    }
}

fn find_window(needle: &str) -> Result<(HWND, String), String> {
    let needle = needle.to_lowercase();
    visible_windows()
        .into_iter()
        .find(|(_, t)| t.to_lowercase().contains(&needle))
        .ok_or_else(|| format!("no visible window matching '{needle}'"))
}

fn show(hwnd: HWND, cmd: SHOW_WINDOW_CMD) {
    let _ = unsafe { ShowWindow(hwnd, cmd) };
}

pub fn focus_window(needle: &str) -> Result<String, String> {
    let (hwnd, title) = find_window(needle)?;
    show(hwnd, SW_RESTORE);
    let _ = unsafe { SetForegroundWindow(hwnd) };
    Ok(format!("focused: {title}"))
}

const VK_LWIN: u8 = 0x5B;
const VK_SHIFT: u8 = 0x10;
const VK_LEFT: u8 = 0x25;
const VK_RIGHT: u8 = 0x27;

// Holds the keys down in order, then releases them in reverse.
pub fn chord(keys: &[u8]) {
    unsafe {
        for &k in keys {
            keybd_event(k, 0, KEYBD_EVENT_FLAGS(0), 0);
        }
        for &k in keys.iter().rev() {
            keybd_event(k, 0, KEYEVENTF_KEYUP, 0);
        }
    }
}

// Windows' own shortcuts do the geometry (snap layouts, other monitors, DPI), so those actions
// focus the window and press them. That needs the window to really come to the front first.
pub fn window_action(needle: &str, action: &str) -> Result<String, String> {
    let (hwnd, title) = find_window(needle)?;
    let keys: &[u8] = match action {
        "minimize" | "maximize" | "restore" => {
            let cmd = match action {
                "minimize" => SW_MINIMIZE,
                "maximize" => SW_MAXIMIZE,
                _ => SW_RESTORE,
            };
            show(hwnd, cmd);
            return Ok(format!("{action}: {title}"));
        }
        "snap_left" => &[VK_LWIN, VK_LEFT],
        "snap_right" => &[VK_LWIN, VK_RIGHT],
        "monitor_left" => &[VK_LWIN, VK_SHIFT, VK_LEFT],
        "monitor_right" => &[VK_LWIN, VK_SHIFT, VK_RIGHT],
        _ => {
            return Err(format!(
                "unknown window action: {action:?}. Valid: minimize, maximize, restore, snap_left, snap_right, monitor_left, monitor_right"
            ));
        }
    };
    show(hwnd, SW_RESTORE);
    let _ = unsafe { SetForegroundWindow(hwnd) };
    thread::sleep(Duration::from_millis(200));
    if unsafe { GetForegroundWindow() } != hwnd {
        return Err(format!("couldn't bring {title:?} to the front"));
    }
    chord(keys);
    Ok(format!("{action}: {title}"))
}

// WM_CLOSE is a polite request: apps with unsaved work still get to ask first.
pub fn close_window(needle: &str) -> Result<String, String> {
    let (hwnd, title) = find_window(needle)?;
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }
        .map_err(|e| e.to_string())?;
    Ok(format!("asked {title:?} to close"))
}

pub fn minimize_all() -> String {
    chord(&[VK_LWIN, b'D']);
    "toggled show desktop".into()
}

// "On battery, 84%" / "Plugged in, 31%"; unknown on a desktop without a battery.
pub fn battery_status() -> String {
    match crate::heartbeat::power_status() {
        Some((on_ac, percent)) => {
            let source = if on_ac { "Plugged in" } else { "On battery" };
            match percent {
                Some(p) => format!("{source}, {p}%"),
                None => source.to_string(),
            }
        }
        None => "no battery information available".into(),
    }
}

fn powershell(script: &str) -> Result<String, String> {
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

// The built-in display only (laptops); external monitors don't answer to WMI.
pub fn set_brightness(level: i64) -> Result<String, String> {
    let level = level.clamp(0, 100);
    powershell(&format!(
        "Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightnessMethods \
         | Invoke-CimMethod -MethodName WmiSetBrightness -Arguments @{{Timeout=1;Brightness={level}}} \
         | Out-Null"
    ))
    .map(|_| format!("brightness set to {level}%"))
    .map_err(|e| format!("couldn't change brightness (no built-in display?): {e}"))
}

pub fn lock_pc() -> Result<String, String> {
    Command::new("rundll32.exe")
        .arg("user32.dll,LockWorkStation")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok("locked".into())
}

// Restart and shutdown wait 30 seconds, so "cancel" (or a change of heart) still works.
pub fn power_action(action: &str) -> Result<String, String> {
    let (program, args, said): (&str, &[&str], &str) = match action {
        "sleep" => (
            "rundll32.exe",
            &["powrprof.dll,SetSuspendState", "0,1,0"],
            "going to sleep",
        ),
        "restart" => (
            "shutdown",
            &["/r", "/t", "30"],
            "restarting in 30 seconds; say cancel to stop it",
        ),
        "shutdown" => (
            "shutdown",
            &["/s", "/t", "30"],
            "shutting down in 30 seconds; say cancel to stop it",
        ),
        "cancel" => (
            "shutdown",
            &["/a"],
            "cancelled the pending restart or shutdown",
        ),
        _ => {
            return Err(format!(
                "unknown power action: {action:?}. Valid: sleep, restart, shutdown, cancel"
            ));
        }
    };
    Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(said.into())
}

pub fn empty_recycle_bin() -> Result<String, String> {
    unsafe {
        SHEmptyRecycleBinW(
            None,
            None,
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
    }
    .map_err(|e| format!("couldn't empty the recycle bin (is it already empty?): {e}"))?;
    Ok("recycle bin emptied".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn launch_app_refuses_names_outside_the_allowlist() {
        let conf = json!({"pc_control_apps": {"Spotify": "C:/x/Spotify.exe", "zen": "C:/z.exe"}});
        assert_eq!(
            launch_app(&conf, "calc", false),
            "\"calc\" is not allowed. Configured apps: Spotify, zen"
        );
        assert!(launch_app(&json!({}), "x", false).ends_with("(none configured)"));
        assert!(launch_app(&json!({}), "zzz-no-such-app", true).starts_with("couldn't find"));
        assert!(media_control("explode").starts_with("unknown media action"));
    }

    #[test]
    fn open_path_understands_folders_and_refuses_programs() {
        let conf = json!({});
        assert_eq!(
            known_folder(&conf, "my Downloads folder"),
            Some(format!(
                r"{}\Downloads",
                std::env::var("USERPROFILE").unwrap()
            ))
        );
        assert_eq!(
            known_folder(&conf, "the recycle bin"),
            Some("shell:RecycleBinFolder".into())
        );
        assert_eq!(known_folder(&conf, "zzz"), None);
        for refused in [
            r"C:\Windows\System32\notepad.exe",
            r"C:\Windows\win.ini",
            r"\\server\share\x.pdf",
        ] {
            assert!(open_path(&conf, refused).is_err(), "{refused}");
        }
        assert!(open_path(&conf, r"C:\no\such\place").is_err());
        assert!(open_path(&conf, " ").is_err());
    }
}
