// The quick bar: a Spotlight-style box on a global hotkey. Typed requests go to the brain like the
// chat box; the bar grows to show the reply and hides when it loses focus or on Esc.
use std::ffi::c_void;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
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

    pub fn toggle(&self) {
        if unsafe { IsWindowVisible(self.hwnd()) }.as_bool() {
            return self.hide();
        }
        self.resize(COLLAPSED);
        let _ = self.webview.evaluate_script("resetBar()");
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_SHOW);
            // Windows refuses SetForegroundWindow to a background app; sharing input state with
            // the window that has focus for a moment lets the bar take it (as Raycast does).
            let front = GetForegroundWindow();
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
}
