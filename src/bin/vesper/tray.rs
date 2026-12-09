use std::error::Error;
use std::ffi::c_void;
use std::sync::Arc;

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindowVisible, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow,
};

// The raw HWND as isize: HWND wraps a pointer, so it isn't Send, but tray callbacks run off the UI thread.
#[derive(Clone, Copy)]
pub struct Window(isize);

impl Window {
    pub fn of(cc: &eframe::CreationContext<'_>) -> Option<Window> {
        match cc.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(Window(h.hwnd.get())),
            _ => None,
        }
    }

    // Win32 directly, not egui's Visible command: egui stops calling ui() while the window
    // is hidden, so it would never process the command that shows it again.
    pub fn show(self) {
        let hwnd = HWND(self.0 as *mut c_void);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    // Shown without activation, so push-to-talk never steals focus from the app being used.
    pub fn reveal(self) {
        unsafe {
            let _ = ShowWindow(HWND(self.0 as *mut c_void), SW_SHOWNOACTIVATE);
        }
    }

    // Title bar + taskbar icon from the exe's embedded resource (id 1, see build.rs).
    pub fn set_icon(self) {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW,
            SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SendMessageW, WM_SETICON,
        };
        use windows::core::PCWSTR;
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            for (kind, w, h) in [
                (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
                (ICON_BIG, SM_CXICON, SM_CYICON),
            ] {
                if let Ok(icon) = LoadImageW(
                    Some(module.into()),
                    PCWSTR(std::ptr::without_provenance(1)), // MAKEINTRESOURCE(1)
                    IMAGE_ICON,
                    GetSystemMetrics(w),
                    GetSystemMetrics(h),
                    LR_DEFAULTCOLOR,
                ) {
                    SendMessageW(
                        HWND(self.0 as *mut c_void),
                        WM_SETICON,
                        Some(WPARAM(kind as usize)),
                        Some(LPARAM(icon.0 as isize)),
                    );
                }
            }
        }
    }

    pub fn is_visible(self) -> bool {
        unsafe { IsWindowVisible(HWND(self.0 as *mut c_void)) }.as_bool()
    }

    pub fn hide(self) {
        unsafe {
            let _ = ShowWindow(HWND(self.0 as *mut c_void), SW_HIDE);
        }
    }
}

pub fn install(window: Window, ctx: egui::Context) -> Result<TrayIcon, Box<dyn Error>> {
    let show = MenuItem::new("Show Vesper", true, None);
    let pause = MenuItem::new("Pause / resume", true, None);
    let update = MenuItem::new("Update Vesper", true, None);
    let autostart = CheckMenuItem::new("Start with Windows", true, starts_with_windows(), None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append_items(&[&show, &pause, &update, &autostart, &quit])?;

    let (show_id, pause_id, quit_id) = (show.id().clone(), pause.id().clone(), quit.id().clone());
    let update_id = update.id().clone();
    let autostart_id = autostart.id().clone();
    let menu_ctx = ctx.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if event.id == quit_id {
            crate::speak::restore_all();
            std::process::exit(0);
        }
        if event.id == pause_id {
            crate::config::set_paused(!crate::config::paused());
            menu_ctx.request_repaint();
        }
        if event.id == autostart_id {
            set_start_with_windows(!starts_with_windows());
        }
        if event.id == update_id {
            crate::update::request();
        }
        if event.id == show_id {
            window.show();
            menu_ctx.request_repaint();
        }
    })));
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            window.show();
            ctx.request_repaint();
        }
    }));

    Ok(TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Vesper")
        .with_icon(exe_icon().or_else(|_| orb_icon())?)
        .build()?)
}

// The icon build.rs embeds from assets/vesper.ico (resource id 1).
fn exe_icon() -> Result<Icon, tray_icon::BadIcon> {
    Icon::from_resource(1, Some((32, 32)))
}

fn orb_icon() -> Result<Icon, tray_icon::BadIcon> {
    const SIZE: u32 = 32;
    let r = SIZE as f32 / 2.0;
    let rgba = (0..SIZE * SIZE)
        .flat_map(|i| {
            let (x, y) = ((i % SIZE) as f32 + 0.5 - r, (i / SIZE) as f32 + 0.5 - r);
            let alpha = ((r - (x * x + y * y).sqrt()).clamp(0.0, 1.0) * 255.0) as u8;
            [140, 110, 255, alpha]
        })
        .collect();
    Icon::from_rgba(rgba, SIZE, SIZE)
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

fn reg(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("reg")
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn starts_with_windows() -> bool {
    reg(&["query", RUN_KEY, "/v", "Vesper"])
}

// The checkmark flips itself on click, so the menu needs no update afterwards.
fn set_start_with_windows(on: bool) {
    if !on {
        reg(&["delete", RUN_KEY, "/v", "Vesper", "/f"]);
    } else if let Ok(exe) = std::env::current_exe() {
        let command = format!("\"{}\"", exe.display());
        reg(&[
            "add", RUN_KEY, "/v", "Vesper", "/t", "REG_SZ", "/d", &command, "/f",
        ]);
    }
}
