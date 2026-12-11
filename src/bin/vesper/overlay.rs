// Where Vesper shows what she's doing on the screen: a transparent, click-through layer over the
// whole desktop with a ring around the control she's using, an arrow, a label. It has its own
// thread and message loop, so any tool thread can draw, and it hides itself when nothing is left.
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, FillRect, GetStockObject, HDC,
    InvalidateRect, LineTo, MoveToEx, NULL_BRUSH, OPAQUE, PAINTSTRUCT, PS_SOLID, RoundRect,
    SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TextOutW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, KillTimer, LWA_COLORKEY, MA_NOACTIVATE, MSG, PostMessageW, RegisterClassW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE,
    SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetTimer, ShowWindow, TranslateMessage, WM_APP,
    WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

// Magenta stands for "see through": whatever is painted this colour isn't drawn.
const KEY: u32 = 0x00FF_00FF;
// 0x00BBGGRR: Vesper's violet for rings and arrows, a dark pill behind labels.
const ACCENT: u32 = 0x00FF_5C7C;
const PILL: u32 = 0x0028_1E1E;
const TICK_MS: u32 = 50;

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    // x, y, width, height in screen pixels.
    Ring([i32; 4]),
    Arrow((i32, i32), (i32, i32)),
    Text((i32, i32), String),
}

struct Item {
    shape: Shape,
    until: Instant,
}

static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
static LAYER: OnceLock<isize> = OnceLock::new();
static HELD: AtomicBool = AtomicBool::new(false);
// Labels can carry text from the screen or from a page, so they're capped and always say who
// is speaking: a label must never pass for part of someone else's dialog.
const MAX_LABEL: usize = 60;

fn label(text: &str) -> String {
    let shown: String = text.chars().take(MAX_LABEL).collect();
    format!("  Vesper: {shown}  ")
}

// While an approval card is up nothing may draw over it (and what's up comes down).
pub fn hold(held: bool) {
    if HELD.swap(held, Ordering::Relaxed) != held && held {
        clear();
    }
}

// Starts the overlay thread on first use; None if the window couldn't be made.
fn layer() -> Option<HWND> {
    let h = *LAYER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || run(tx));
        rx.recv().unwrap_or(0)
    });
    (h != 0).then_some(HWND(h as *mut c_void))
}

fn wake(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP, WPARAM(0), LPARAM(0));
    }
}

// Shows the shapes for `ms` milliseconds, alongside anything already up.
pub fn show(shapes: Vec<Shape>, ms: u64) {
    if HELD.load(Ordering::Relaxed) {
        return;
    }
    let Some(hwnd) = layer() else { return };
    let until = Instant::now() + Duration::from_millis(ms);
    if let Ok(mut items) = ITEMS.lock() {
        items.extend(shapes.into_iter().map(|shape| Item { shape, until }));
    }
    wake(hwnd);
}

// The shapes for a ring around `rect` with a short note above it (below, at the top of the screen).
fn ring_shapes(rect: [i32; 4], note: &str) -> Vec<Shape> {
    let mut shapes = vec![Shape::Ring(rect)];
    if !note.is_empty() {
        let y = if rect[1] > 34 {
            rect[1] - 32
        } else {
            rect[1] + rect[3] + 8
        };
        shapes.push(Shape::Text((rect[0], y), note.to_string()));
    }
    shapes
}

pub fn ring(rect: [i32; 4], note: &str, ms: u64) {
    show(ring_shapes(rect, note), ms);
}

// Takes everything down now.
pub fn clear() {
    if let Ok(mut items) = ITEMS.lock() {
        items.clear();
    }
    // No window yet means nothing is up to take down.
    if let Some(&h) = LAYER.get().filter(|h| **h != 0) {
        wake(HWND(h as *mut c_void));
    }
}

fn origin() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    }
}

fn run(ready: Sender<isize>) {
    // The window's size and the coordinates it is given must be in real pixels.
    crate::hands::init();
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            let _ = ready.send(0);
            return;
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: w!("VesperOverlay"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let (x, y) = origin();
        let (w, h) = (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        // Layered + transparent = clicks fall through; tool window = no taskbar button, and the
        // window list in hands.rs skips it.
        let made = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            w!("VesperOverlay"),
            w!("Vesper overlay"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        );
        let Ok(hwnd) = made else {
            let _ = ready.send(0);
            return;
        };
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(KEY), 0, LWA_COLORKEY);
        let _ = ready.send(hwnd.0 as isize);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            // Something was added or cleared: wake up, redraw, and keep ticking until it expires.
            WM_APP => {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetTimer(Some(hwnd), 1, TICK_MS, None);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_TIMER => {
                let empty = match ITEMS.lock() {
                    Ok(mut items) => {
                        let now = Instant::now();
                        items.retain(|i| i.until > now);
                        items.is_empty()
                    }
                    Err(_) => true,
                };
                if empty {
                    let _ = KillTimer(Some(hwnd), 1);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                } else {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

// Drawn off-screen and copied over in one go, so nothing flickers.
unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, rc.right, rc.bottom);
        let old = SelectObject(mem, bmp.into());
        let key = CreateSolidBrush(COLORREF(KEY));
        FillRect(mem, &rc, key);
        let _ = DeleteObject(key.into());

        let (ox, oy) = origin();
        let pen = CreatePen(PS_SOLID, 3, COLORREF(ACCENT));
        let font = CreateFontW(
            18,
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            0,
            w!("Segoe UI"),
        );
        let old_pen = SelectObject(mem, pen.into());
        let old_brush = SelectObject(mem, GetStockObject(NULL_BRUSH));
        let old_font = SelectObject(mem, font.into());
        SetBkMode(mem, OPAQUE);
        SetBkColor(mem, COLORREF(PILL));
        SetTextColor(mem, COLORREF(0x00FF_FFFF));
        if let Ok(items) = ITEMS.lock() {
            for item in items.iter() {
                draw(mem, &item.shape, ox, oy);
            }
        }
        SelectObject(mem, old_font);
        SelectObject(mem, old_brush);
        SelectObject(mem, old_pen);
        let _ = DeleteObject(font.into());
        let _ = DeleteObject(pen.into());

        let _ = BitBlt(dc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn draw(dc: HDC, shape: &Shape, ox: i32, oy: i32) {
    unsafe {
        match shape {
            Shape::Ring([x, y, w, h]) => {
                let pad = 5;
                let _ = RoundRect(
                    dc,
                    x - ox - pad,
                    y - oy - pad,
                    x - ox + w + pad,
                    y - oy + h + pad,
                    12,
                    12,
                );
            }
            Shape::Arrow(from, to) => {
                let (fx, fy) = (from.0 - ox, from.1 - oy);
                let (tx, ty) = (to.0 - ox, to.1 - oy);
                let _ = MoveToEx(dc, fx, fy, None);
                let _ = LineTo(dc, tx, ty);
                for (hx, hy) in arrow_head((fx, fy), (tx, ty)) {
                    let _ = MoveToEx(dc, tx, ty, None);
                    let _ = LineTo(dc, hx, hy);
                }
            }
            Shape::Text(at, text) => {
                let padded: Vec<u16> = label(text).encode_utf16().collect();
                let _ = TextOutW(dc, at.0 - ox, at.1 - oy, &padded);
            }
        }
    }
}

// The two barbs of an arrowhead at `to`, swept back 150 degrees from the line's direction.
fn arrow_head(from: (i32, i32), to: (i32, i32)) -> [(i32, i32); 2] {
    let angle = f64::from(to.1 - from.1).atan2(f64::from(to.0 - from.0));
    let barb = |turn: f64| {
        let a = angle + turn;
        (
            to.0 + (18.0 * a.cos()).round() as i32,
            to.1 + (18.0 * a.sin()).round() as i32,
        )
    };
    let back = 150f64.to_radians();
    [barb(back), barb(-back)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_head_sits_behind_the_tip() {
        // Pointing right along y=0: both barbs are left of the tip, one above, one below.
        let [a, b] = arrow_head((0, 0), (100, 0));
        assert!(a.0 < 100 && b.0 < 100);
        assert_eq!(a.1, -b.1);
        assert_ne!(a.1, 0);
    }

    #[test]
    fn labels_are_capped_and_say_who_drew_them() {
        let shown = label(&"x".repeat(500));
        assert!(shown.contains("Vesper: "));
        assert_eq!(shown.chars().filter(|c| *c == 'x').count(), MAX_LABEL);
        assert_eq!(label("hi"), "  Vesper: hi  ");
    }

    #[test]
    fn nothing_is_drawn_while_held() {
        hold(true);
        show(vec![Shape::Ring([0, 0, 1, 1])], 1000);
        assert!(ITEMS.lock().unwrap().is_empty());
        hold(false);
    }

    #[test]
    fn ring_notes_go_above_unless_at_the_top() {
        let above = ring_shapes([10, 200, 80, 30], "here");
        assert_eq!(above[1], Shape::Text((10, 168), "here".into()));
        let top = ring_shapes([10, 5, 80, 30], "here");
        assert_eq!(top[1], Shape::Text((10, 43), "here".into()));
        assert_eq!(ring_shapes([1, 2, 3, 4], "").len(), 1);
    }
}
