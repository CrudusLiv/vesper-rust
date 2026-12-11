// Python Vesper's pc_control.discover_apps and icons.get_icon_png: Start Menu apps and their icons
// for the Cfg tab's autocomplete and app chips.
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
    STGM_READ,
};
use windows::Win32::UI::Shell::{ExtractIconExW, IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::{HSTRING, Interface};

fn shortcuts(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            shortcuts(&path, out);
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            out.push(path);
        }
    }
}

// (lowercase shortcut name, target exe), deduped by name and sorted, from both Start Menus.
// Rescanned at most every RESCAN_EVERY, so newly installed apps show up without a restart.
pub fn discover() -> Arc<Apps> {
    static APPS: Mutex<Option<(Instant, Arc<Apps>)>> = Mutex::new(None);
    let mut apps = APPS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = &*apps
        && at.elapsed() < RESCAN_EVERY
    {
        return Arc::clone(list);
    }
    let list = Arc::new(scan().unwrap_or_default());
    *apps = Some((Instant::now(), Arc::clone(&list)));
    list
}

type Apps = Vec<(String, String)>;

const RESCAN_EVERY: Duration = Duration::from_secs(10 * 60);

fn scan() -> windows::core::Result<Vec<(String, String)>> {
    let mut links = Vec::new();
    for var in ["APPDATA", "ProgramData"] {
        let base = PathBuf::from(std::env::var(var).unwrap_or_default());
        shortcuts(
            &base.join(r"Microsoft\Windows\Start Menu\Programs"),
            &mut links,
        );
    }
    let mut found = BTreeMap::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = link.cast()?;
        for lnk in links {
            if file
                .Load(&HSTRING::from(lnk.as_os_str()), STGM_READ)
                .is_err()
            {
                continue;
            }
            let mut buf = [0u16; 260];
            if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_err() {
                continue;
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let target = String::from_utf16_lossy(&buf[..len]);
            let name = lnk
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if target.to_lowercase().ends_with(".exe") {
                found.entry(name).or_insert(target);
            }
        }
    }
    Ok(found.into_iter().collect())
}

// A full exe path, or a bare name like "game.exe" matched against the Start Menu apps.
fn resolve_exe(target: &str) -> Option<PathBuf> {
    let target = target.trim();
    if target.contains(['\\', '/']) {
        let path = PathBuf::from(target);
        return (target.to_lowercase().ends_with(".exe") && path.is_file()).then_some(path);
    }
    let mut name = target.to_lowercase();
    if !name.ends_with(".exe") {
        name.push_str(".exe");
    }
    discover().iter().map(|(_, t)| PathBuf::from(t)).find(|t| {
        t.file_name()
            .is_some_and(|n| n.to_string_lossy().to_lowercase() == name)
    })
}

// The exe's icon as PNG, cached on disk since icons don't change.
pub fn icon_png(target: &str) -> Option<Vec<u8>> {
    let exe = resolve_exe(target)?;
    let key = crate::heartbeat::sha1_hex(exe.to_string_lossy().to_lowercase().as_bytes());
    let cache = crate::data_dir()
        .join("icon_cache")
        .join(format!("{key}.png"));
    if let Ok(png) = std::fs::read(&cache) {
        return Some(png);
    }
    let png = extract(&exe)?;
    if let Some(dir) = cache.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&cache, &png);
    Some(png)
}

fn extract(exe: &Path) -> Option<Vec<u8>> {
    unsafe {
        let mut icon = HICON::default();
        if ExtractIconExW(&HSTRING::from(exe.as_os_str()), 0, Some(&mut icon), None, 1) == 0
            || icon.is_invalid()
        {
            return None;
        }
        let pixels = icon_pixels(icon);
        let _ = DestroyIcon(icon);
        let (size, mut pixels) = pixels?;
        // GDI gives BGRA; icons without an alpha channel (all zero) are shown opaque.
        let opaque = pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 0);
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            if opaque {
                px[3] = 255;
            }
        }
        rgba_png(size, size, &pixels).ok()
    }
}

pub(crate) fn rgba_png(w: u32, h: u32, pixels: &[u8]) -> Result<Vec<u8>, String> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(png)
}

unsafe fn icon_pixels(icon: HICON) -> Option<(u32, Vec<u8>)> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(icon, &mut info).ok()?;
        let color = info.hbmColor;
        let _ = DeleteObject(info.hbmMask.into());
        if color.is_invalid() {
            return None;
        }
        let mut bitmap = BITMAP::default();
        GetObjectW(
            HGDIOBJ(color.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut _ as *mut c_void),
        );
        let size = bitmap.bmWidth.max(0) as u32;
        let mut pixels = vec![0u8; (size * size * 4) as usize];
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let screen = GetDC(None);
        let lines = GetDIBits(
            screen,
            color,
            0,
            size,
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut header,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, screen);
        let _ = DeleteObject(color.into());
        (size > 0 && lines > 0).then_some((size, pixels))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_names_and_bad_paths_resolve_safely() {
        assert_eq!(resolve_exe(r"C:\nope\missing.exe"), None);
        assert_eq!(resolve_exe(r"C:\Windows\win.ini"), None);
        assert!(resolve_exe(r"C:\Windows\System32\notepad.exe").is_some());
        let apps = discover();
        assert!(!apps.is_empty(), "no Start Menu apps found");
        assert!(apps.iter().all(|(_, t)| t.to_lowercase().ends_with(".exe")));
    }

    #[test]
    fn notepad_has_an_icon() {
        let png = icon_png(r"C:\Windows\System32\notepad.exe").unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }
}
