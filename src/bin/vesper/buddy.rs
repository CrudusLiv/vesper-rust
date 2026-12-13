// A small orb that trails the mouse cursor. Opt-in (`cursor_orb` in config.json). It is a
// click-through, always-on-top layered window of its own, redrawn about 80 times a second with
// per-pixel alpha, so it glows without a web view. It shows what Vesper is doing (listening,
// thinking, speaking) and lights up gold for a few seconds when you highlight text, meaning
// "say what to do with it" (the `highlighted_text` tool reads it). It never reads the highlight
// itself beyond checking that one exists, and keeps nothing.
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject,
};
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_END, VK_HOME,
    VK_LBUTTON, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSORINFO, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorInfo, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, IDC_IBEAM, LoadCursorW,
    MA_NOACTIVATE, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOWNOACTIVATE,
    ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WM_MOUSEACTIVATE, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

// Orb size and its distance from the pointer, in 96-dpi pixels.
const SIZE_PX: f64 = 88.0;
const OFFSET_PX: f64 = 34.0;
// How long a highlight keeps the orb gold.
const LIT_MS: u64 = 8000;

const IDLE: u8 = 0;
const LISTENING: u8 = 1;
const THINKING: u8 = 2;
const SPEAKING: u8 = 3;

static STATE: AtomicU8 = AtomicU8::new(IDLE);
// When the gold light goes out, in ms since the first call; 0 for not lit.
static LIT_UNTIL: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

// The page's own state names: idle, listening, thinking, speaking.
pub fn set_state(state: &str) {
    STATE.store(
        match state {
            "listening" => LISTENING,
            "thinking" => THINKING,
            "speaking" => SPEAKING,
            _ => IDLE,
        },
        Ordering::Relaxed,
    );
}

pub fn start() {
    thread::spawn(run);
}

// ---------- drawing ----------

fn base(state: u8) -> [f32; 3] {
    match state {
        LISTENING => [255.0, 120.0, 170.0],
        THINKING => [110.0, 200.0, 255.0],
        SPEAKING => [170.0, 140.0, 255.0],
        _ => [140.0, 110.0, 255.0],
    }
}

const GOLD: [f32; 3] = [255.0, 200.0, 90.0];

// Colour `rgb` at opacity `a` laid over what is already in `px` (premultiplied r, g, b, a).
fn over(px: &mut [f32; 4], rgb: [f32; 3], a: f32) {
    let a = a.clamp(0.0, 1.0);
    for (dst, src) in px.iter_mut().zip(rgb) {
        *dst = src * a + *dst * (1.0 - a);
    }
    px[3] = 255.0 * a + px[3] * (1.0 - a);
}

fn bump(d: f32, centre: f32, width: f32) -> f32 {
    (-((d - centre) / width).powi(2)).exp()
}

// Fills `out` (size x size, premultiplied BGRA, as UpdateLayeredWindow wants) with the orb at time
// `t` seconds: a soft glow and a core, then whatever the state adds on top.
fn render(out: &mut [u32], size: usize, t: f32, state: u8, lit: bool) {
    let half = size as f32 / 2.0;
    let breathe = if state == IDLE { 1.6 } else { 3.4 };
    let core = half * 0.30 * (1.0 + 0.06 * (t * breathe).sin());
    let col = base(state);
    let unit = size as f32 / SIZE_PX as f32;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 + 0.5 - half, y as f32 + 0.5 - half);
            let d = dx.hypot(dy);
            let mut px = [0.0f32; 4];
            over(&mut px, col, 0.34 * bump(d, 0.0, half * 0.42));
            // Core: lit from the upper left so it reads as a sphere.
            let edge = ((core - d) / 1.5 + 0.5).clamp(0.0, 1.0);
            if edge > 0.0 {
                let shine =
                    (1.0 - ((dx + core * 0.35).hypot(dy + core * 0.35) / core)).clamp(0.0, 1.0);
                let tint = col.map(|c| c + (255.0 - c) * 0.55 * shine);
                over(&mut px, tint, 0.95 * edge);
            }
            match state {
                SPEAKING => {
                    for k in 0..2 {
                        let phase = (t * 0.8 + k as f32 * 0.5).fract();
                        let r = core + (half * 0.92 - core) * phase;
                        over(&mut px, col, (1.0 - phase) * 0.55 * bump(d, r, 2.2 * unit));
                    }
                }
                THINKING => {
                    for k in 0..3 {
                        let a = t * 3.2 + k as f32 * 2.094;
                        let (cx, cy) = (core * 1.75 * a.cos(), core * 1.75 * a.sin());
                        over(
                            &mut px,
                            col,
                            0.9 * bump((dx - cx).hypot(dy - cy), 0.0, 2.6 * unit),
                        );
                    }
                }
                LISTENING => {
                    let r = core * 1.45 + (t * 6.0).sin() * core * 0.12;
                    over(&mut px, col, 0.6 * bump(d, r, 1.8 * unit));
                }
                _ => {}
            }
            if lit {
                let r = core * 1.9 + (t * 4.0).sin() * 1.5 * unit;
                over(&mut px, GOLD, 0.85 * bump(d, r, 1.6 * unit));
            }
            let a = px[3].min(255.0);
            let byte = |v: f32| v.min(a).round() as u32;
            out[y * size + x] =
                (a.round() as u32) << 24 | byte(px[0]) << 16 | byte(px[1]) << 8 | byte(px[2]);
        }
    }
}

// ---------- highlight watching ----------

// Whether the pointer is the text I-beam. A drag or double click that starts on one is a text
// selection, in any app, including ones (Discord, VS Code's editor) that won't share what is
// selected, so the glow doesn't depend on reading it.
fn over_text() -> bool {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetCursorInfo(&mut info).is_ok()
            && LoadCursorW(None, IDC_IBEAM).is_ok_and(|c| c == info.hCursor)
    }
}

// A key chord that selects text: shift with an arrow, home, end or page key, or ctrl+A.
fn selecting_keys() -> bool {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0;
    let moves = [
        VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN, VK_HOME, VK_END, VK_PRIOR, VK_NEXT,
    ];
    (down(VK_SHIFT) && moves.into_iter().any(down))
        || (down(VK_CONTROL) && !down(VK_MENU) && down(VIRTUAL_KEY(u16::from(b'A'))))
}

// Explorer uses the same keys to select files, which isn't text.
fn in_explorer() -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&raw mut pid)) };
    crate::sense::exe_name(pid).is_some_and(|exe| exe.eq_ignore_ascii_case("explorer.exe"))
}

// ponytail: the keys can't tell text from other selections (a spreadsheet's cells also glow), only
// Explorer is excluded. The I-beam check is what keeps mouse selections exact.
struct Clicks {
    down: Option<POINT>,
    on_text: bool,
    last_up: Option<(POINT, Instant)>,
    keys: bool,
}

impl Clicks {
    fn update(&mut self, now: POINT) {
        let keys = selecting_keys();
        if keys && !self.keys && !in_explorer() {
            LIT_UNTIL.store(now_ms() + LIT_MS, Ordering::Relaxed);
        }
        self.keys = keys;
        let down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0;
        match (down, self.down) {
            (true, None) => {
                self.down = Some(now);
                self.on_text = over_text();
                // A new click usually drops the old highlight.
                LIT_UNTIL.store(0, Ordering::Relaxed);
            }
            (false, Some(start)) => {
                self.down = None;
                let dragged = far(start, now, 6);
                let double = self.last_up.is_some_and(|(p, at)| {
                    at.elapsed() < Duration::from_millis(unsafe { GetDoubleClickTime() }.into())
                        && !far(p, now, 5)
                });
                if (dragged || double) && self.on_text {
                    LIT_UNTIL.store(now_ms() + LIT_MS, Ordering::Relaxed);
                }
                self.last_up = Some((now, Instant::now()));
            }
            _ => {}
        }
    }
}

fn far(a: POINT, b: POINT, px: i32) -> bool {
    f64::from(a.x - b.x).hypot(f64::from(a.y - b.y)) >= f64::from(px)
}

// ---------- the window ----------

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct Canvas {
    hwnd: HWND,
    mem: windows::Win32::Graphics::Gdi::HDC,
    bits: *mut u32,
    size: usize,
}

impl Canvas {
    // A top-down 32-bit bitmap the render writes into, and the window it is pushed to.
    fn new(size: usize) -> Option<Canvas> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: w!("VesperCursorOrb"),
                ..Default::default()
            };
            RegisterClassW(&class);
            // Layered + transparent: clicks fall through. Tool window: no taskbar button, and
            // hands.rs leaves it out of the window list.
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                w!("VesperCursorOrb"),
                w!("Vesper cursor orb"),
                WS_POPUP,
                0,
                0,
                size as i32,
                size as i32,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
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
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok();
            ReleaseDC(None, screen);
            let Some(bitmap) = bitmap.filter(|_| !bits.is_null()) else {
                let _ = DeleteDC(mem);
                return None;
            };
            // The bitmap lives as long as the process.
            SelectObject(mem, bitmap.into());
            let _ = DeleteObject(bitmap.into());
            Some(Canvas {
                hwnd,
                mem,
                bits: bits.cast(),
                size,
            })
        }
    }

    fn show(&self, shown: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if shown { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    // Draws the orb with its top-left corner at (x, y).
    fn present(&self, x: i32, y: i32, t: f32, state: u8, lit: bool) {
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.bits, self.size * self.size) };
        render(pixels, self.size, t, state, lit);
        let side = self.size as i32;
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE { cx: side, cy: side }),
                Some(self.mem),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

// Beside the pointer, never on it, flipped to the other side near the screen's right and bottom edges.
fn target(cursor: POINT, offset: f64, half: f64) -> (f64, f64) {
    let (left, top, right, bottom) = unsafe {
        let (x, y) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        (
            x,
            y,
            x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let side = |c: i32, low: i32, high: i32| {
        let c = f64::from(c);
        let forward = c + offset;
        if forward + half > f64::from(high) {
            (c - offset).max(f64::from(low) + half)
        } else {
            forward
        }
    };
    (side(cursor.x, left, right), side(cursor.y, top, bottom))
}

fn run() {
    crate::hands::init();
    unsafe { timeBeginPeriod(1) };
    let scale = unsafe { GetDpiForSystem() } as f64 / 96.0;
    let size = (SIZE_PX * scale).round() as usize;
    let Some(canvas) = Canvas::new(size) else {
        crate::logfile::line("cursor orb: couldn't make its window");
        return;
    };
    let (offset, half) = (OFFSET_PX * scale, size as f64 / 2.0);
    let started = Instant::now();
    let mut last = Instant::now();
    let mut checked = Instant::now() - Duration::from_secs(60);
    let mut enabled = false;
    let (mut hotkey, mut key_was_down, mut hidden) = (None, false, false);
    let mut shown = false;
    let mut pos = (0.0, 0.0);
    let mut clicks = Clicks {
        down: None,
        on_text: false,
        last_up: None,
        keys: false,
    };
    loop {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if checked.elapsed() > Duration::from_secs(2) {
            let conf = crate::config::load();
            let want = conf["cursor_orb"].as_bool().unwrap_or(true);
            if want != enabled {
                crate::logfile::line(&format!("cursor orb: {}", if want { "on" } else { "off" }));
            }
            enabled = want;
            hotkey = crate::keys::combo(conf["orb_hotkey"].as_str().unwrap_or(""));
            checked = Instant::now();
        }
        // The hotkey hides or shows the orb until it is pressed again (or Vesper restarts).
        if let Some((mods, key)) = hotkey {
            let down = crate::keys::mods_held(mods) && unsafe { GetAsyncKeyState(key as i32) } < 0;
            if down && !key_was_down {
                hidden = !hidden;
            }
            key_was_down = down;
        }
        // Out of the way of games and full-screen video, and while Vesper is paused.
        let off = hidden
            || !enabled
            || crate::config::paused()
            || crate::heartbeat::BUSY.load(Ordering::Relaxed);
        if off {
            if shown {
                canvas.show(false);
                shown = false;
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) }.is_err() {
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        let goal = target(cursor, offset, half);
        let dt = last.elapsed().as_secs_f64().min(0.1);
        last = Instant::now();
        if shown {
            // Eases toward the pointer instead of snapping, so it trails a little.
            let k = 1.0 - (-dt * 12.0).exp();
            pos = (pos.0 + (goal.0 - pos.0) * k, pos.1 + (goal.1 - pos.1) * k);
        } else {
            pos = goal;
            canvas.show(true);
            shown = true;
        }
        clicks.update(cursor);
        let lit = LIT_UNTIL.load(Ordering::Relaxed) > now_ms();
        canvas.present(
            (pos.0 - half).round() as i32,
            (pos.1 - half).round() as i32,
            started.elapsed().as_secs_f32(),
            STATE.load(Ordering::Relaxed),
            lit,
        );
        thread::sleep(Duration::from_millis(12));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(state: u8, lit: bool) -> Vec<u32> {
        let mut px = vec![0u32; 88 * 88];
        render(&mut px, 88, 0.5, state, lit);
        px
    }

    #[test]
    fn the_orb_is_round_and_see_through_at_the_corners() {
        let px = frame(IDLE, false);
        assert_eq!(px[0] >> 24, 0, "corner must be transparent");
        assert!(px[44 * 88 + 44] >> 24 > 200, "core must be solid");
        // Premultiplied: no channel may exceed alpha, or the blend overflows.
        for p in &px {
            let a = p >> 24;
            assert!((p >> 16 & 255) <= a && (p >> 8 & 255) <= a && (p & 255) <= a);
        }
    }

    #[test]
    fn states_and_the_highlight_change_what_is_drawn() {
        let idle = frame(IDLE, false);
        for state in [LISTENING, THINKING, SPEAKING] {
            assert_ne!(idle, frame(state, false), "state {state}");
        }
        assert_ne!(idle, frame(IDLE, true));
    }

    #[test]
    fn the_real_window_can_be_made_shown_and_drawn() {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
        let canvas = Canvas::new(88).expect("window and bitmap");
        canvas.show(true);
        canvas.present(120, 140, 0.0, SPEAKING, true);
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe {
            assert!(IsWindowVisible(canvas.hwnd).as_bool());
            GetWindowRect(canvas.hwnd, &mut r).unwrap();
        }
        assert_eq!((r.left, r.top, r.right - r.left), (120, 140, 88));
        canvas.show(false);
    }

    #[test]
    fn state_names_map_and_unknown_ones_are_idle() {
        set_state("speaking");
        assert_eq!(STATE.load(Ordering::Relaxed), SPEAKING);
        set_state("bogus");
        assert_eq!(STATE.load(Ordering::Relaxed), IDLE);
    }
}
