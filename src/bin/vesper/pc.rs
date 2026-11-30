use std::os::windows::process::CommandExt;
use std::process::Command;

use serde_json::Value;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, keybd_event,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow,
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

// Allowlist only: names come from config's pc_control_apps, never raw voice input.
pub fn launch_app(conf: &Value, name: &str) -> String {
    let apps = conf["pc_control_apps"].as_object();
    let target = apps.and_then(|apps| {
        apps.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, path)| path.as_str())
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
        return format!("{name:?} is not allowed. Configured apps: {allowed}");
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

pub fn focus_window(needle: &str) -> Result<String, String> {
    let needle = needle.to_lowercase();
    let (hwnd, title) = visible_windows()
        .into_iter()
        .find(|(_, t)| t.to_lowercase().contains(&needle))
        .ok_or_else(|| format!("no visible window matching '{needle}'"))?;
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(format!("focused: {title}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn launch_app_refuses_names_outside_the_allowlist() {
        let conf = json!({"pc_control_apps": {"Spotify": "C:/x/Spotify.exe", "zen": "C:/z.exe"}});
        assert_eq!(
            launch_app(&conf, "calc"),
            "\"calc\" is not allowed. Configured apps: Spotify, zen"
        );
        assert!(launch_app(&json!({}), "x").ends_with("(none configured)"));
        assert!(media_control("explode").starts_with("unknown media action"));
    }
}
