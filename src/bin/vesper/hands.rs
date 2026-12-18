// Vesper's eyes on other apps: which windows exist, a picture of one, its controls as a numbered
// list (UI Automation), and where some text is (UIA labels first, Windows' own OCR second).
// Read-only. Everything resolves a target first, and apps in safety::hands_off are refused.
// Coordinates are physical screen pixels, [x, y, w, h].
use std::ffi::c_void;
use std::sync::Once;
use std::time::Duration;

use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HDC, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationTextPattern, IUIAutomationValuePattern, UIA_InvokePatternId, UIA_TextPatternId,
    UIA_ValuePatternId,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, SW_RESTORE, SetCursorPos,
    SetForegroundWindow, ShowWindow, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, BSTR};

const MAX_CONTROLS: usize = 250;
const MAX_DEPTH: u32 = 14;
const MAX_VISITED: usize = 3000;
const BROWSERS: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
];

#[derive(Clone)]
pub struct Win {
    pub hwnd: isize,
    pub exe: String,
    pub title: String,
    pub rect: [i32; 4],
}

pub struct Control {
    pub id: usize,
    pub role: &'static str,
    pub label: String,
    pub bounds: [i32; 4],
    pub enabled: bool,
}

// Pixel coordinates must mean real pixels (once per process), and WinRT (OCR) needs COM on
// every thread that calls it.
pub(crate) fn init() {
    static DPI: Once = Once::new();
    thread_local! {
        static COM: () = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        };
    }
    // In the main app the UI already set this, and asking again is refused harmlessly.
    DPI.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
    COM.with(|_| {});
}

fn hwnd(id: isize) -> HWND {
    HWND(id as *mut c_void)
}

fn frame(h: HWND) -> [i32; 4] {
    let mut r = RECT::default();
    unsafe {
        let framed = DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        );
        if framed.is_err() {
            let _ = GetWindowRect(h, &mut r);
        }
    }
    [r.left, r.top, r.right - r.left, r.bottom - r.top]
}

// Visible, titled, not cloaked (UWP ghosts) and not a tool window, front to back.
pub fn windows() -> Vec<Win> {
    init();
    extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
        let list = unsafe { &mut *(out.0 as *mut Vec<Win>) };
        unsafe {
            if !IsWindowVisible(h).as_bool()
                || GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
            {
                return true.into();
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(
                h,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            );
            let mut buf = [0u16; 512];
            let len = GetWindowTextW(h, &mut buf) as usize;
            if cloaked != 0 || len == 0 {
                return true.into();
            }
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&raw mut pid));
            let rect = frame(h);
            if rect[2] <= 0 || rect[3] <= 0 {
                return true.into();
            }
            list.push(Win {
                hwnd: h.0 as isize,
                exe: crate::sense::exe_name(pid)
                    .unwrap_or_default()
                    .to_lowercase(),
                title: String::from_utf16_lossy(&buf[..len]),
                rect,
            });
        }
        true.into()
    }
    let mut list: Vec<Win> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM((&raw mut list) as isize));
    }
    list
}

// "front" (the window in front that isn't Vesper), "window:<id>", "app:<name>", or a title fragment.
pub fn resolve(target: &str) -> Result<Win, String> {
    let all = windows();
    let target = target.trim();
    let found = match target {
        "" | "front" => all.into_iter().find(|w| w.exe != "vesper.exe"),
        t if t.starts_with("window:") => {
            let id: isize = t[7..].trim().parse().map_err(|_| "bad window id")?;
            all.into_iter().find(|w| w.hwnd == id)
        }
        t => {
            let needle = t.strip_prefix("app:").unwrap_or(t).trim().to_lowercase();
            all.into_iter()
                .find(|w| w.exe.contains(&needle) || w.title.to_lowercase().contains(&needle))
        }
    };
    let win = found.ok_or_else(|| format!("no open window matches {target:?}"))?;
    if crate::safety::hands_off(&win.exe) || crate::safety::private_title(&win.title) {
        return Err(format!("{} is off limits: I never look at it.", win.exe));
    }
    Ok(win)
}

// Like resolve, for something that clicks or types: shells and terminals are refused.
fn resolve_for_input(target: &str) -> Result<Win, String> {
    let win = resolve(target)?;
    if crate::safety::input_off(&win.exe) {
        return Err(format!(
            "I don't type or click in {}: that would run commands. I can still read it.",
            win.exe
        ));
    }
    Ok(win)
}

// ---------- pictures ----------

struct Shot {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

fn grab(win: &Win) -> Result<Shot, String> {
    init();
    let h = hwnd(win.hwnd);
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r).map_err(|e| e.to_string())? };
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || ht <= 0 {
        return Err("window has no size".into());
    }
    // The window's own pixels, even when covered; flag 2 asks for the whole content (GPU apps).
    let own = draw(w, ht, |dc| unsafe {
        PrintWindow(h, dc, PRINT_WINDOW_FLAGS(2)).as_bool()
    });
    match own {
        Some(s)
            if s.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0) =>
        {
            Ok(s)
        }
        // Some apps draw nothing for PrintWindow: take what's on screen there instead.
        _ => draw(w, ht, |dc| unsafe {
            let screen = GetDC(None);
            let ok = BitBlt(dc, 0, 0, w, ht, Some(screen), r.left, r.top, SRCCOPY).is_ok();
            ReleaseDC(None, screen);
            ok
        })
        .ok_or_else(|| "couldn't capture the window".to_string()),
    }
}

fn draw(w: i32, h: i32, paint: impl FnOnce(HDC) -> bool) -> Option<Shot> {
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let previous = SelectObject(memory, bitmap.into());
        let painted = paint(memory);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let lines = GetDIBits(
            memory,
            bitmap,
            0,
            h as u32,
            Some(rgba.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(memory, previous);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        if !painted || lines == 0 {
            return None;
        }
    }
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    Some(Shot {
        w: w as usize,
        h: h as usize,
        rgba,
    })
}

// Averages blocks of pixels down so the long side is at most `max` (never enlarges).
fn shrink(s: &Shot, max: usize) -> Shot {
    let long = s.w.max(s.h);
    if long <= max {
        return Shot {
            w: s.w,
            h: s.h,
            rgba: s.rgba.clone(),
        };
    }
    let (nw, nh) = ((s.w * max / long).max(1), (s.h * max / long).max(1));
    let mut rgba = Vec::with_capacity(nw * nh * 4);
    for y in 0..nh {
        let (y0, y1) = (y * s.h / nh, ((y + 1) * s.h / nh).max(y * s.h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * s.w / nw, ((x + 1) * s.w / nw).max(x * s.w / nw + 1));
            let mut sum = [0u32; 3];
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let p = (yy * s.w + xx) * 4;
                    for (c, total) in sum.iter_mut().enumerate() {
                        *total += u32::from(s.rgba[p + c]);
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            rgba.extend([
                (sum[0] / n) as u8,
                (sum[1] / n) as u8,
                (sum[2] / n) as u8,
                255,
            ]);
        }
    }
    Shot { w: nw, h: nh, rgba }
}

// A PNG of the window, as a data URL the MCP layer turns into an image block.
pub fn screenshot(target: &str) -> Result<(Win, String), String> {
    let win = resolve(target)?;
    let small = shrink(&grab(&win)?, 1280);
    let png = crate::apps::rgba_png(small.w as u32, small.h as u32, &small.rgba)?;
    Ok((win, format!("data:image/png;base64,{}", base64(&png))))
}

pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

// ---------- controls (UI Automation) ----------

fn role(control_type: i32) -> &'static str {
    match control_type {
        50000 => "button",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "link",
        50007 => "listitem",
        50011 => "menuitem",
        50013 => "radio",
        50015 => "slider",
        50019 => "tab",
        50020 => "text",
        50024 => "treeitem",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        _ => "",
    }
}

fn automation() -> Result<IUIAutomation, String> {
    init();
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| e.to_string())
}

// The window's named controls in reading order, numbered from 1. Stable only until the page changes.
pub fn controls(win: &Win) -> Result<Vec<Control>, String> {
    Ok(walk(win)?.into_iter().map(|(_, c)| c).collect())
}

fn walk(win: &Win) -> Result<Vec<(IUIAutomationElement, Control)>, String> {
    let auto = automation()?;
    let root = unsafe { auto.ElementFromHandle(hwnd(win.hwnd)) }.map_err(|e| e.to_string())?;
    let walker = unsafe { auto.ControlViewWalker() }.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut visited = 0;
    let mut stack: Vec<(IUIAutomationElement, u32)> = vec![(root, 0)];
    while let Some((el, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_VISITED || out.len() >= MAX_CONTROLS {
            break;
        }
        unsafe {
            let kind = el.CurrentControlType().map(|t| role(t.0)).unwrap_or("");
            let label = el.CurrentName().map(|n| n.to_string()).unwrap_or_default();
            let offscreen = el.CurrentIsOffscreen().is_ok_and(|b| b.as_bool());
            if !kind.is_empty() && !label.trim().is_empty() && !offscreen {
                let r = el.CurrentBoundingRectangle().unwrap_or_default();
                let control = Control {
                    id: out.len() + 1,
                    role: kind,
                    label: label.trim().chars().take(120).collect(),
                    bounds: [r.left, r.top, r.right - r.left, r.bottom - r.top],
                    enabled: el.CurrentIsEnabled().is_ok_and(|b| b.as_bool()),
                };
                out.push((el.clone(), control));
            }
            if depth < MAX_DEPTH {
                // Children pushed last-first so they pop in reading order.
                let mut kids = Vec::new();
                let mut next = walker.GetFirstChildElement(&el).ok();
                while let Some(kid) = next {
                    next = walker.GetNextSiblingElement(&kid).ok();
                    kids.push((kid, depth + 1));
                    if kids.len() > 400 {
                        break;
                    }
                }
                stack.extend(kids.into_iter().rev());
            }
        }
    }
    Ok(out)
}

// ---------- acting ----------

// The control whose label is `label` (whole label first, then a part of one), with its window.
fn find_control(target: &str, label: &str) -> Result<(Win, IUIAutomationElement, Control), String> {
    let win = resolve_for_input(target)?;
    let q = label.trim().to_lowercase();
    let mut all = walk(&win)?;
    let pos = all
        .iter()
        .position(|(_, c)| c.label.to_lowercase() == q)
        .or_else(|| {
            all.iter()
                .position(|(_, c)| c.label.to_lowercase().contains(&q))
        })
        .ok_or_else(|| {
            format!(
                "no control labelled {label:?} in {}. Read the window again.",
                win.exe
            )
        })?;
    let (el, control) = all.swap_remove(pos);
    Ok((win, el, control))
}

// Presses a button or link: through UI Automation when the control supports it (no cursor
// needed), otherwise a real click on its middle. `check` sees the real label of the control about
// to be pressed (the same one pressed, not a second lookup) and can veto it.
pub fn click_control(
    target: &str,
    label: &str,
    check: impl FnOnce(&str) -> Result<(), String>,
) -> Result<String, String> {
    let (win, el, c) = find_control(target, label)?;
    if !c.enabled {
        return Err(format!("{:?} is disabled.", c.label));
    }
    check(&c.label)?;
    show_work(c.bounds, &format!("clicking {}", c.label));
    let invoked = unsafe {
        el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            .and_then(|p| p.Invoke())
            .is_ok()
    };
    if !invoked {
        focus(&win)?;
        // Approval and the window switch take time: click where the control is now, and only if
        // it is still the one that was approved.
        let (name, r) = unsafe {
            (
                el.CurrentName().map(|n| n.to_string()).unwrap_or_default(),
                el.CurrentBoundingRectangle().unwrap_or_default(),
            )
        };
        if name.trim().chars().take(120).collect::<String>() != c.label {
            return Err(format!("{:?} changed before it was pressed.", c.label));
        }
        click_at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    }
    Ok(format!("pressed {:?} in {}", c.label, win.exe))
}

// Sets a text field's value directly; falls back to typing into it.
pub fn fill_control(target: &str, label: &str, text: &str) -> Result<String, String> {
    let (win, el, c) = find_control(target, label)?;
    show_work(c.bounds, &format!("filling {}", c.label));
    let set = unsafe {
        el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .and_then(|p| p.SetValue(&BSTR::from(text)))
            .is_ok()
    };
    if !set {
        focus(&win)?;
        unsafe {
            let _ = el.SetFocus();
        }
        type_unicode(text);
    }
    Ok(format!("filled {:?} in {}", c.label, win.exe))
}

// Types into the window's focused control, or into the control labelled `label` if given.
pub fn type_text(target: &str, label: &str, text: &str) -> Result<String, String> {
    let win = if label.trim().is_empty() {
        resolve_for_input(target)?
    } else {
        let (win, el, c) = find_control(target, label)?;
        show_work(c.bounds, &format!("typing in {}", c.label));
        focus(&win)?;
        unsafe {
            let _ = el.SetFocus();
        }
        win
    };
    if label.trim().is_empty() {
        show_work(win.rect, "typing here");
    }
    focus(&win)?;
    type_unicode(text);
    Ok(format!(
        "typed {} characters into {}",
        text.chars().count(),
        win.exe
    ))
}

// Rings what she's about to work on and lets the eye land there before it happens.
fn show_work(bounds: [i32; 4], note: &str) {
    crate::overlay::ring(bounds, note, 1600);
    std::thread::sleep(Duration::from_millis(350));
}

// Points at some text or a labelled control in a window, for the user (changes nothing).
pub fn highlight(target: &str, query: &str, note: &str, seconds: u64) -> Result<String, String> {
    let win = resolve(target)?;
    let hits = find_text(&win, query)?;
    let Some(hit) = hits.first() else {
        return Ok(format!("{query:?} isn't visible in {}.", win.exe));
    };
    let note = if note.trim().is_empty() {
        &hit.text
    } else {
        note
    };
    crate::overlay::ring(hit.bounds, note, seconds.clamp(1, 30) * 1000);
    Ok(format!(
        "pointing at {:?} at {}",
        hit.text,
        bounds_text(hit.bounds)
    ))
}

// Brings the window to the front and checks it got there: raw keys and clicks go to whatever is
// in front, so if Windows refused the switch the input must not be sent.
fn focus(win: &Win) -> Result<(), String> {
    unsafe {
        let _ = ShowWindow(hwnd(win.hwnd), SW_RESTORE);
        let _ = SetForegroundWindow(hwnd(win.hwnd));
    }
    std::thread::sleep(Duration::from_millis(120));
    if unsafe { GetForegroundWindow() } == hwnd(win.hwnd) {
        Ok(())
    } else {
        Err(format!(
            "couldn't bring {} to the front, so nothing was sent.",
            win.exe
        ))
    }
}

fn send(inputs: &[INPUT]) {
    unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
}

fn key(code: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(code),
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

const CR: char = '\u{0d}';
const LF: char = '\u{0a}';

// One character at a time with a short gap: some apps garble characters that arrive in a burst.
fn type_unicode(text: &str) {
    for ch in text.chars().filter(|c| *c != CR) {
        let mut units = [0u16; 2];
        let strokes: Vec<INPUT> = if ch == LF {
            vec![
                key(0x0D, 0, KEYBD_EVENT_FLAGS(0)),
                key(0x0D, 0, KEYEVENTF_KEYUP),
            ]
        } else {
            ch.encode_utf16(&mut units)
                .iter()
                .flat_map(|u| {
                    [
                        key(0, *u, KEYEVENTF_UNICODE),
                        key(0, *u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                    ]
                })
                .collect()
        };
        send(&strokes);
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

// A real left click at a screen pixel; the user's cursor goes back where it was.
fn click_at(x: i32, y: i32) {
    unsafe {
        let mut was = POINT::default();
        let _ = GetCursorPos(&mut was);
        let _ = SetCursorPos(x, y);
        std::thread::sleep(Duration::from_millis(40));
        send(&[mouse(MOUSEEVENTF_LEFTDOWN)]);
        std::thread::sleep(Duration::from_millis(40));
        send(&[mouse(MOUSEEVENTF_LEFTUP)]);
        std::thread::sleep(Duration::from_millis(40));
        let _ = SetCursorPos(was.x, was.y);
    }
}

// A browser's current address, read from its address bar.
pub fn browser_url(win: &Win) -> Option<String> {
    if !BROWSERS.contains(&win.exe.as_str()) {
        return None;
    }
    let auto = automation().ok()?;
    let root = unsafe { auto.ElementFromHandle(hwnd(win.hwnd)) }.ok()?;
    let walker = unsafe { auto.ControlViewWalker() }.ok()?;
    let mut stack = vec![(root, 0u32)];
    let mut visited = 0;
    while let Some((el, depth)) = stack.pop() {
        visited += 1;
        if visited > 1500 {
            return None;
        }
        unsafe {
            let name = el
                .CurrentName()
                .map(|n| n.to_string().to_lowercase())
                .unwrap_or_default();
            let is_edit = el.CurrentControlType().is_ok_and(|t| t.0 == 50004);
            if is_edit && (name.contains("address") || name.contains("url")) {
                let value = el
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok()?;
                return value.CurrentValue().ok().map(|v| v.to_string());
            }
            // The address bar lives in the toolbar at the top, so a shallow walk finds it.
            if depth < 8 {
                let mut next = walker.GetFirstChildElement(&el).ok();
                while let Some(kid) = next {
                    next = walker.GetNextSiblingElement(&kid).ok();
                    stack.push((kid, depth + 1));
                }
            }
        }
    }
    None
}

// ---------- finding text ----------

// A found piece of text and where it is, in screen pixels.
pub struct Hit {
    pub text: String,
    pub bounds: [i32; 4],
    pub source: &'static str,
}

pub fn find_text(win: &Win, query: &str) -> Result<Vec<Hit>, String> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Err("nothing to look for".into());
    }
    let by_label: Vec<Hit> = controls(win)?
        .into_iter()
        .filter(|c| c.label.to_lowercase().contains(&q))
        .take(8)
        .map(|c| Hit {
            text: c.label,
            bounds: c.bounds,
            source: "control",
        })
        .collect();
    if !by_label.is_empty() {
        return Ok(by_label);
    }
    ocr_find(win, query)
}

// Windows' own OCR over the window's pixels, with the factors that scale its coordinates back up
// to the window's real size.
fn recognize(win: &Win) -> Result<(OcrResult, f64, f64), String> {
    init();
    let shot = grab(win)?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
        "Windows has no OCR language installed (Settings > Time & language > Language).".to_string()
    })?;
    let max = OcrEngine::MaxImageDimension().unwrap_or(4096) as usize;
    let small = shrink(&shot, max);
    let mut bgra = small.rgba.clone();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let result = (|| -> windows::core::Result<_> {
        let writer = DataWriter::new()?;
        writer.WriteBytes(&bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &writer.DetachBuffer()?,
            BitmapPixelFormat::Bgra8,
            small.w as i32,
            small.h as i32,
        )?;
        engine.RecognizeAsync(&bitmap)?.join()
    })()
    .map_err(|e| format!("reading the window failed: {e}"))?;
    Ok((
        result,
        shot.w as f64 / small.w as f64,
        shot.h as f64 / small.h as f64,
    ))
}

// All the text Windows can read in the window, for screen memory.
pub fn ocr_text(win: &Win) -> Result<String, String> {
    let (result, _, _) = recognize(win)?;
    result
        .Text()
        .map(|t| t.to_string())
        .map_err(|e| e.to_string())
}

// For canvases, images and apps that share no controls.
fn ocr_find(win: &Win, query: &str) -> Result<Vec<Hit>, String> {
    let (result, sx, sy) = recognize(win)?;
    // GetWindowRect's origin, which the picture starts at.
    let mut origin = RECT::default();
    unsafe { GetWindowRect(hwnd(win.hwnd), &mut origin).map_err(|e| e.to_string())? };
    let mut hits = Vec::new();
    let lines = result.Lines().map_err(|e| e.to_string())?;
    for line in lines {
        let words: Vec<(String, [f64; 4])> = line
            .Words()
            .map(|ws| {
                ws.into_iter()
                    .filter_map(|w| {
                        let b = w.BoundingRect().ok()?;
                        let r = [b.X as f64, b.Y as f64, b.Width as f64, b.Height as f64];
                        Some((w.Text().ok()?.to_string(), r))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (text, r) in match_words(&words, query) {
            hits.push(Hit {
                text,
                bounds: [
                    origin.left + (r[0] * sx) as i32,
                    origin.top + (r[1] * sy) as i32,
                    (r[2] * sx) as i32,
                    (r[3] * sy) as i32,
                ],
                source: "ocr",
            });
        }
    }
    hits.truncate(8);
    Ok(hits)
}

// Runs of consecutive words that spell the query (any case, punctuation ignored), each with the
// box that covers the run.
fn match_words(words: &[(String, [f64; 4])], query: &str) -> Vec<(String, [f64; 4])> {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let wanted: Vec<String> = query
        .split_whitespace()
        .map(clean)
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = Vec::new();
    if wanted.is_empty() || words.len() < wanted.len() {
        return out;
    }
    for start in 0..=words.len() - wanted.len() {
        let run = &words[start..start + wanted.len()];
        if run
            .iter()
            .zip(&wanted)
            .all(|((w, _), q)| clean(w).contains(q.as_str()))
        {
            let x0 = run.iter().map(|(_, r)| r[0]).fold(f64::MAX, f64::min);
            let y0 = run.iter().map(|(_, r)| r[1]).fold(f64::MAX, f64::min);
            let x1 = run.iter().map(|(_, r)| r[0] + r[2]).fold(0.0, f64::max);
            let y1 = run.iter().map(|(_, r)| r[1] + r[3]).fold(0.0, f64::max);
            let text = run
                .iter()
                .map(|(w, _)| w.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            out.push((text, [x0, y0, x1 - x0, y1 - y0]));
        }
    }
    out
}

fn bounds_text(b: [i32; 4]) -> String {
    format!("{},{} {}x{}", b[0], b[1], b[2], b[3])
}

const MAX_SELECTION: i32 = 4000;
fn no_highlight(why: &str) -> String {
    format!(
        "no highlighted text found ({why}). Some apps, browsers especially, only share a selection once accessibility is on; the user can copy it instead"
    )
}

// Electron and WebView2 apps (VS Code's panels, Discord) run their pages in a helper process, so
// focus can be in another exe yet still inside the front window. It is, when walking up from the
// focused element reaches that window; focus in an unrelated app never does.
fn inside_front_window(auto: &IUIAutomation, el: &IUIAutomationElement, win: &Win) -> bool {
    unsafe {
        let (Ok(front), Ok(walker)) = (
            auto.ElementFromHandle(hwnd(win.hwnd)),
            auto.ControlViewWalker(),
        ) else {
            return false;
        };
        let mut up = el.clone();
        for _ in 0..40 {
            if auto
                .CompareElements(&up, &front)
                .is_ok_and(|same| same.as_bool())
            {
                return true;
            }
            match walker.GetParentElement(&up) {
                Ok(parent) => up = parent,
                Err(_) => return false,
            }
        }
        false
    }
}

// The text highlighted in the window in front, read through UI Automation: no clipboard, no keys.
// Refuses what resolve refuses, password fields, and focus that isn't in the front window.
pub fn selected_text() -> Result<String, String> {
    let win = resolve("front")?;
    let auto = automation()?;
    let err = |e: windows::core::Error| e.to_string();
    unsafe {
        let mut el = auto.GetFocusedElement().map_err(err)?;
        let pid = el.CurrentProcessId().map_err(err)?;
        let owner = crate::sense::exe_name(pid as u32).unwrap_or_default();
        if owner.to_lowercase() != win.exe && !inside_front_window(&auto, &el, &win) {
            return Err(no_highlight(&format!(
                "focus is in {owner}, the window in front is {}",
                win.exe
            )));
        }
        if el.CurrentIsPassword().is_ok_and(|p| p.as_bool()) {
            return Err(no_highlight("password field"));
        }
        // The focused element is often a child of the text control (a web page's document, an
        // editor's pane), so look a few levels up for the one that holds the selection.
        let walker = auto.ControlViewWalker().map_err(err)?;
        let mut pattern = None;
        for _ in 0..6 {
            pattern = el
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .ok();
            if pattern.is_some() {
                break;
            }
            match walker.GetParentElement(&el) {
                Ok(parent) => el = parent,
                Err(_) => break,
            }
        }
        let pattern =
            pattern.ok_or_else(|| no_highlight(&format!("{} has no text control", win.exe)))?;
        let ranges = pattern
            .GetSelection()
            .map_err(|e| no_highlight(&format!("{} won't share a selection: {e}", win.exe)))?;
        let mut out = String::new();
        for i in 0..ranges.Length().map_err(err)? {
            let range = ranges.GetElement(i).map_err(err)?;
            out.push_str(&range.GetText(MAX_SELECTION).map_err(err)?.to_string());
        }
        if out.trim().is_empty() {
            return Err(no_highlight(&format!(
                "{}: the selection is empty",
                win.exe
            )));
        }
        Ok(out)
    }
}

// What the user is looking at: the app, its window, and a browser's address.
pub fn front_report() -> Result<String, String> {
    let win = resolve("front")?;
    let mut out = format!(
        "app: {}
title: {}
window: {}",
        win.exe, win.title, win.hwnd
    );
    if let Some(url) = browser_url(&win) {
        out.push_str(&format!(
            "
url: {url}"
        ));
    }
    Ok(out)
}

// The window's controls, one per line: "3. [button] Save (x,y wxh)".
pub fn read_report(target: &str) -> Result<String, String> {
    let win = resolve(target)?;
    let list = controls(&win)?;
    let mut out = format!(
        "{} - {} (window {}, {})
",
        win.exe,
        win.title,
        win.hwnd,
        bounds_text(win.rect)
    );
    if list.is_empty() {
        out.push_str("This app shares no controls; use screenshot or find_on_screen instead.");
    }
    for c in list {
        let off = if c.enabled { "" } else { " (disabled)" };
        out.push_str(&format!(
            "{}. [{}] {}{off} ({})
",
            c.id,
            c.role,
            c.label,
            bounds_text(c.bounds)
        ));
    }
    Ok(out)
}

pub fn find_report(query: &str, target: &str) -> Result<String, String> {
    let win = resolve(target)?;
    let hits = find_text(&win, query)?;
    if hits.is_empty() {
        return Ok(format!("{query:?} isn't visible in {}.", win.exe));
    }
    Ok(hits
        .iter()
        .map(|h| format!("{:?} at {} ({})", h.text, bounds_text(h.bounds), h.source))
        .collect::<Vec<_>>()
        .join(
            "
",
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn shrink_keeps_shape_and_never_enlarges() {
        let s = Shot {
            w: 400,
            h: 200,
            rgba: [10, 20, 30, 255].repeat(400 * 200),
        };
        let small = shrink(&s, 100);
        assert_eq!((small.w, small.h), (100, 50));
        assert_eq!(&small.rgba[..4], &[10, 20, 30, 255]);
        assert_eq!(shrink(&s, 1000).w, 400);
    }

    #[test]
    fn ocr_words_match_as_a_run_and_box_covers_it() {
        let w = |t: &str, x: f64| (t.to_string(), [x, 10.0, 30.0, 12.0]);
        let words = vec![w("Save", 0.0), w("As...", 40.0), w("Cancel", 90.0)];
        let hits = match_words(&words, "save as");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "Save As...");
        assert_eq!(hits[0].1, [0.0, 10.0, 70.0, 12.0]);
        assert!(match_words(&words, "as save").is_empty());
        assert_eq!(match_words(&words, "CANCEL").len(), 1);
    }

    // Needs a desktop: cargo test -- --ignored
    #[test]
    #[ignore]
    fn front_window_can_be_pictured() {
        let (_, url) = screenshot("front").unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
    }
}
