// Python Vesper's speaking popup (ui_window.py): orb.html's ?mini=1 capsule in a small always-on-top
// window that slides in while Vesper listens, thinks or talks with the main window hidden.
use std::ffi::c_void;
use std::num::NonZeroIsize;
use std::time::{Duration, Instant};

use raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetSystemMetrics, MA_NOACTIVATE, RegisterClassW, SM_CXSCREEN,
    SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, WM_MOUSEACTIVATE, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

// Python's _MINI_WIDTH/_MINI_HEIGHT/_MINI_MARGIN, in 96-dpi pixels.
const WIDTH: i32 = 172;
const HEIGHT: i32 = 54;
const MARGIN: i32 = 24;
// The capsule's CSS slide-out, after which the window itself is hidden.
const SLIDE: Duration = Duration::from_millis(400);

pub struct Capsule {
    hwnd: isize,
    webview: wry::WebView,
    shown_state: Option<&'static str>,
    hide_at: Option<Instant>,
}

pub(crate) struct Handle(pub(crate) isize);

impl HasWindowHandle for Handle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(hwnd));
        // The window lives as long as the process; Capsule never destroys it.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

// Clicking the capsule must never pull focus from a fullscreen game.
extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

// Python's _mini_position: corner is e.g. "middle-right", "bottom-left", "top-right".
fn position(corner: &str, width: i32, height: i32, margin: i32) -> (i32, i32) {
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let x = if corner.contains("right") {
        sw - width - margin
    } else {
        margin
    };
    let y = if corner.contains("middle") {
        (sh - height) / 2
    } else if corner.contains("bottom") {
        sh - height - margin
    } else {
        margin
    };
    (x, y)
}

impl Capsule {
    // Must run on the UI thread: the window's messages are pumped by eframe's event loop.
    pub fn open(port: u16, corner: &str) -> Result<Capsule, String> {
        let scale = unsafe { GetDpiForSystem() } as f64 / 96.0;
        let px = |n: i32| (n as f64 * scale).round() as i32;
        let (x, y) = position(corner, px(WIDTH), px(HEIGHT), px(MARGIN));
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: w!("VesperCapsule"),
                // orb.html's body.mini background, so nothing flashes white before the page paints.
                hbrBackground: CreateSolidBrush(COLORREF(0x0016_0e10)),
                ..Default::default()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("VesperCapsule"),
                w!("Vesper — speaking"),
                WS_POPUP,
                x,
                y,
                px(WIDTH),
                px(HEIGHT),
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| e.to_string())?;
            // Windows 11 rounds the corners to match the pill; Windows 10 ignores it.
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
            .with_url(format!("http://127.0.0.1:{port}/?mini=1"))
            .with_background_color((16, 14, 22, 255))
            .build(&handle)
            .map_err(|e| e.to_string())?;
        Ok(Capsule {
            hwnd: handle.0,
            webview,
            shown_state: None,
            hide_at: None,
        })
    }

    // state is listening/thinking/speaking while there's something to show, None otherwise.
    pub fn sync(&mut self, state: Option<&'static str>) {
        let hwnd = HWND(self.hwnd as *mut c_void);
        match state {
            Some(state) if self.shown_state != Some(state) => {
                if self.shown_state.is_none() {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    }
                }
                // The state goes in before the slide-in, so the first visible frame is already right.
                let _ = self.webview.evaluate_script(&format!(
                    "document.body.dataset.state = {state:?};\
                     requestAnimationFrame(() => document.body.classList.add('mini-show'));"
                ));
                self.shown_state = Some(state);
                self.hide_at = None;
            }
            Some(_) => {}
            None if self.shown_state.is_some() => {
                let _ = self
                    .webview
                    .evaluate_script("document.body.classList.remove('mini-show')");
                self.shown_state = None;
                self.hide_at = Some(Instant::now() + SLIDE);
            }
            None => {
                if self.hide_at.is_some_and(|t| Instant::now() >= t) {
                    self.hide_at = None;
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_follow_python() {
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        assert_eq!(
            position("middle-right", 172, 54, 24),
            (sw - 196, (sh - 54) / 2)
        );
        assert_eq!(position("bottom-left", 172, 54, 24), (24, sh - 78));
        assert_eq!(position("top-right", 172, 54, 24), (sw - 196, 24));
    }
}
