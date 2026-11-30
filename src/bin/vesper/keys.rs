use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, SetWindowsHookExW,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

pub static PTT_DOWN: AtomicBool = AtomicBool::new(false);
static PTT_VK: AtomicU32 = AtomicU32::new(0);
// Hotkeys that are reported but not swallowed, with the ones currently held (to skip auto-repeat).
static WATCHED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static HELD: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static PRESSES: OnceLock<Mutex<Sender<u32>>> = OnceLock::new();

pub fn watch(codes: Vec<u32>) -> Receiver<u32> {
    let (tx, rx) = mpsc::channel();
    let _ = PRESSES.set(Mutex::new(tx));
    *WATCHED.lock().unwrap() = codes;
    rx
}

// Python Vesper's voice/keys.py names, so the same ptt_key value works in both apps.
pub fn vk(name: &str) -> Option<u32> {
    let name = name.trim().to_lowercase();
    let named = match name.as_str() {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "shift" => 0x10,
        "shift_l" => 0xA0,
        "shift_r" => 0xA1,
        "ctrl" => 0x11,
        "ctrl_l" => 0xA2,
        "ctrl_r" => 0xA3,
        "alt" => 0x12,
        "alt_l" => 0xA4,
        "alt_r" => 0xA5,
        "esc" | "escape" => 0x1B,
        "space" => 0x20,
        "page_up" => 0x21,
        "page_down" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "delete" => 0x2E,
        "cmd" | "cmd_l" | "win" => 0x5B,
        "cmd_r" => 0x5C,
        "`" | "grave" => 0xC0,
        "-" | "minus" => 0xBD,
        "=" | "equals" => 0xBB,
        "[" => 0xDB,
        "]" => 0xDD,
        "\\" => 0xDC,
        ";" => 0xBA,
        "'" => 0xDE,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        "numpad_multiply" => 0x6A,
        "numpad_add" => 0x6B,
        "numpad_subtract" => 0x6D,
        "numpad_decimal" => 0x6E,
        "numpad_divide" => 0x6F,
        "numlock" => 0x90,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    if let Some(n) = name
        .strip_prefix("numpad")
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| *n < 10)
    {
        return Some(0x60 + n);
    }
    if let Some(n) = name
        .strip_prefix('f')
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| (1..=24).contains(n))
    {
        return Some(0x6F + n);
    }
    let c = name.chars().next()?;
    c.is_ascii_alphanumeric()
        .then(|| c.to_ascii_uppercase() as u32)
}

unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if event.vkCode == PTT_VK.load(Ordering::Relaxed) {
            let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
            PTT_DOWN.store(down, Ordering::Relaxed);
            // Swallowed: holding the talk key doesn't type into the focused app.
            return LRESULT(1);
        }
        if WATCHED.lock().is_ok_and(|w| w.contains(&event.vkCode)) {
            let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
            if let Ok(mut held) = HELD.lock() {
                if down && !held.contains(&event.vkCode) {
                    held.push(event.vkCode);
                    if let Some(Ok(tx)) = PRESSES.get().map(|p| p.lock()) {
                        let _ = tx.send(event.vkCode);
                    }
                } else if !down {
                    held.retain(|k| *k != event.vkCode);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

// Low-level hooks only fire while their thread pumps messages, so the hook gets its own thread.
pub fn start(ptt_key: &str) -> Result<(), String> {
    let code = vk(ptt_key).ok_or_else(|| format!("unknown push-to-talk key {ptt_key:?}"))?;
    PTT_VK.store(code, Ordering::Relaxed);
    thread::spawn(|| unsafe {
        let module = GetModuleHandleW(None).ok();
        let Ok(_hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), module.map(Into::into), 0)
        else {
            return;
        };
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_match_python() {
        assert_eq!(vk("`"), Some(0xC0));
        assert_eq!(vk("alt_r"), Some(0xA5));
        assert_eq!(vk("numpad_subtract"), Some(0x6D));
        assert_eq!(vk("numpad7"), Some(0x67));
        assert_eq!(vk("F12"), Some(0x7B));
        assert_eq!(vk("g"), Some(b'G' as u32));
        assert_eq!(vk("\\"), Some(0xDC));
        assert_eq!(vk(""), None);
    }
}
