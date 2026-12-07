// The quick bar: a Spotlight-style box on a global hotkey. Typed requests go to the brain like the
// chat box; the bar grows to show the reply and hides when it loses focus or on Esc. A second
// hotkey opens it holding the text selected in the focused app, to rewrite, translate or explain.
use std::cell::Cell;
use std::ffi::c_void;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, GetForegroundWindow, GetSystemMetrics,
    GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible, RegisterClassW, SM_CXSCREEN,
    SM_CYSCREEN, SW_HIDE, SW_SHOW, SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos,
    ShowWindow, WA_INACTIVE, WM_ACTIVATE, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::capsule::Handle;

const WIDTH: i32 = 640;
const COLLAPSED: i32 = 56;
const EXPANDED: i32 = 320;

pub struct Bar {
    hwnd: isize,
    webview: wry::WebView,
    // The window that had focus when the bar opened, where "replace selection" pastes.
    previous: Cell<isize>,
}

// Clicking anywhere else closes the bar, like Spotlight.
extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_ACTIVATE && (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn px(n: i32) -> i32 {
    (n as f64 * unsafe { GetDpiForSystem() } as f64 / 96.0).round() as i32
}

impl Bar {
    // Must run on the UI thread, like the capsule.
    pub fn open(port: u16) -> Result<Bar, String> {
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: w!("VesperBar"),
                hbrBackground: CreateSolidBrush(COLORREF(0x0016_0e10)),
                ..Default::default()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("VesperBar"),
                w!("Vesper"),
                WS_POPUP,
                (sw - px(WIDTH)) / 2,
                sh / 4,
                px(WIDTH),
                px(COLLAPSED),
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| e.to_string())?;
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &round as *const _ as *const c_void,
                size_of_val(&round) as u32,
            );
            hwnd
        };
        let handle = Handle(hwnd.0 as isize);
        let webview = wry::WebViewBuilder::new()
            .with_url(format!("http://127.0.0.1:{port}/bar"))
            .with_background_color((16, 14, 22, 255))
            .build(&handle)
            .map_err(|e| e.to_string())?;
        Ok(Bar {
            hwnd: handle.0,
            webview,
            previous: Cell::new(0),
        })
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut c_void)
    }

    fn resize(&self, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(HWND_TOPMOST),
                0,
                0,
                px(WIDTH),
                px(height),
                SWP_NOMOVE | SWP_NOZORDER,
            );
        }
        let _ = self.webview.set_bounds(wry::Rect {
            position: wry::dpi::LogicalPosition::new(0.0, 0.0).into(),
            size: wry::dpi::LogicalSize::new(WIDTH as f64, height as f64).into(),
        });
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd()) }.as_bool()
    }

    pub fn toggle(&self) {
        if self.is_visible() {
            return self.hide();
        }
        self.show(None);
    }

    // With a selection, the bar opens already holding it, waiting for what to do with it.
    pub fn show(&self, selection: Option<&str>) {
        self.resize(COLLAPSED);
        let _ = self.webview.evaluate_script("resetBar()");
        if let Some(text) = selection {
            let js = format!("setSelection({})", serde_json::Value::from(text));
            let _ = self.webview.evaluate_script(&js);
        }
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_SHOW);
            // Windows refuses SetForegroundWindow to a background app; sharing input state with
            // the window that has focus for a moment lets the bar take it (as Raycast does).
            let front = GetForegroundWindow();
            self.previous.set(front.0 as isize);
            let theirs = GetWindowThreadProcessId(front, None);
            let ours = GetCurrentThreadId();
            let attached =
                theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool();
            let _ = BringWindowToTop(self.hwnd());
            let _ = SetForegroundWindow(self.hwnd());
            let _ = SetFocus(Some(self.hwnd()));
            if attached {
                let _ = AttachThreadInput(ours, theirs, false);
            }
        }
        let _ = self.webview.focus();
        let _ = self.webview.evaluate_script("focusInput()");
    }

    pub fn expand(&self) {
        self.resize(EXPANDED);
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_HIDE);
        }
    }

    // Gives focus back to the app the bar was opened over and pastes the clipboard there.
    pub fn paste_back(&self) {
        self.hide();
        let previous = self.previous.get();
        thread::spawn(move || {
            let _ = unsafe { SetForegroundWindow(HWND(previous as *mut c_void)) };
            thread::sleep(Duration::from_millis(200));
            crate::pc::chord(&[VK_CONTROL, b'V']);
        });
    }
}

const VK_CONTROL: u8 = 0x11;
const VK_UNASSIGNED: u8 = 0xE8;

// Copies what's selected in the focused app and puts the clipboard back as it was (text only: an
// image on the clipboard doesn't survive). None when nothing was selected.
pub fn grab_selection() -> Option<String> {
    // The hotkey's own key was swallowed, so the app only saw Ctrl+Alt go down and up: a bare Alt
    // tap, which opens its menu bar and eats the Ctrl+C below. An unassigned key in between (the
    // trick AutoHotkey uses) tells it the Alt was part of a combo.
    crate::pc::chord(&[VK_UNASSIGNED]);
    // Ctrl+Alt+E would also turn the Ctrl+C into Ctrl+Alt+C, so wait for the modifiers to come up.
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0;
    let started = Instant::now();
    while [0x10, 0x11, 0x12, 0x5B, 0x5C].iter().any(|&k| down(k))
        && started.elapsed() < Duration::from_secs(2)
    {
        thread::sleep(Duration::from_millis(20));
    }
    let mut clipboard = match arboard::Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(e) => {
            crate::logfile::line(&format!("selection: clipboard unavailable: {e}"));
            return None;
        }
    };
    let before = clipboard.get_text().ok();
    let _ = clipboard.clear();
    crate::pc::chord(&[VK_CONTROL, b'C']);
    let mut selected = None;
    for _ in 0..30 {
        thread::sleep(Duration::from_millis(20));
        if let Ok(text) = clipboard.get_text()
            && !text.trim().is_empty()
        {
            selected = Some(text);
            break;
        }
    }
    match before {
        Some(text) => drop(clipboard.set_text(text)),
        None => drop(clipboard.clear()),
    }
    if selected.is_none() {
        crate::logfile::line(&format!(
            "selection: Ctrl+C copied nothing (modifiers still down: {})",
            [0x10, 0x11, 0x12, 0x5B, 0x5C].iter().any(|&k| down(k))
        ));
    }
    selected
}
