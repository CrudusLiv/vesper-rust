use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, keybd_event,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
    SetWindowsHookExW, WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
};

pub static PTT_DOWN: AtomicBool = AtomicBool::new(false);
static PTT_VK: AtomicU32 = AtomicU32::new(0);
// Hotkeys, each set to its own watcher with the modifiers it needs, and the keys currently held
// (to skip auto-repeat; combos are tagged with the top bit). Plain keys are reported but not
// swallowed; combos are swallowed, so alt+space doesn't also open the focused window's menu.
type Watcher = (Vec<u32>, u32, Sender<u32>);
static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(Vec::new());
static HELD: Mutex<Vec<u32>> = Mutex::new(Vec::new());

const CTRL: u32 = 1;
const ALT: u32 = 2;
const SHIFT: u32 = 4;
const WIN: u32 = 8;

// Returns the watcher's slot too, so its keys can be changed later with `rebind`.
pub fn watch_combo(mods: u32, codes: Vec<u32>) -> (usize, Receiver<u32>) {
    let (tx, rx) = mpsc::channel();
    let mut watchers = WATCHERS.lock().unwrap();
    watchers.push((codes, mods, tx));
    (watchers.len() - 1, rx)
}

// One watcher per key name (plain or combo; empty or unknown names are skipped), reporting the
// index of the name that was pressed.
pub fn watch_named(names: &[&str]) -> Receiver<usize> {
    let (tx, rx) = mpsc::channel();
    for (i, name) in names.iter().enumerate() {
        let Some((mods, code)) = combo(name) else {
            continue;
        };
        let presses = watch_combo(mods, vec![code]).1;
        let tx = tx.clone();
        thread::spawn(move || {
            for _ in presses {
                if tx.send(i).is_err() {
                    return;
                }
            }
        });
    }
    rx
}

// No codes leaves the watcher registered but deaf (an unbound key).
pub fn rebind(slot: usize, mods: u32, codes: Vec<u32>) {
    if let Some(watcher) = WATCHERS.lock().unwrap().get_mut(slot) {
        watcher.0 = codes;
        watcher.1 = mods;
    }
}

// "alt+space", "ctrl+shift+k" or a plain key name -> (modifier bits, key).
pub fn combo(name: &str) -> Option<(u32, u32)> {
    let mut parts: Vec<&str> = name.split('+').map(str::trim).collect();
    let key = vk(parts.pop()?)?;
    let mut mods = 0;
    for part in parts {
        mods |= match part.to_lowercase().as_str() {
            "ctrl" | "control" => CTRL,
            "alt" => ALT,
            "shift" => SHIFT,
            "win" | "cmd" => WIN,
            _ => return None,
        };
    }
    Some((mods, key))
}

fn mods_held(mods: u32) -> bool {
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0;
    (mods & CTRL == 0 || down(0x11))
        && (mods & ALT == 0 || down(0x12))
        && (mods & SHIFT == 0 || down(0x10))
        && (mods & WIN == 0 || down(0x5B) || down(0x5C))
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
    // A single letter or digit only: "ctrl+shift+v" must not quietly become the C key.
    let mut chars = name.chars();
    let c = chars.next()?;
    (chars.next().is_none() && c.is_ascii_alphanumeric()).then(|| c.to_ascii_uppercase() as u32)
}

// Held this long, the talk key is talking; released sooner, it was a tap and types its character.
const HOLD: Duration = Duration::from_millis(180);
static PTT_HELD: AtomicBool = AtomicBool::new(false);
static PTT_PRESS: AtomicU32 = AtomicU32::new(0);

// A talk-key press or release (auto-repeat included). Returns true when a release was a tap, which
// the caller types for the user since the key itself is swallowed.
fn talk_key(down: bool) -> bool {
    if down {
        if !PTT_HELD.swap(true, Ordering::Relaxed) {
            let press = PTT_PRESS.fetch_add(1, Ordering::Relaxed) + 1;
            thread::spawn(move || {
                thread::sleep(HOLD);
                if PTT_HELD.load(Ordering::Relaxed) && PTT_PRESS.load(Ordering::Relaxed) == press {
                    PTT_DOWN.store(true, Ordering::Relaxed);
                }
            });
        }
        return false;
    }
    PTT_HELD.store(false, Ordering::Relaxed);
    !PTT_DOWN.swap(false, Ordering::Relaxed)
}

unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if event.vkCode == PTT_VK.load(Ordering::Relaxed) {
            // The replayed tap below comes back through here and must reach the app.
            if event.flags.0 & LLKHF_INJECTED.0 != 0 {
                return unsafe { CallNextHookEx(None, code, wparam, lparam) };
            }
            let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
            if talk_key(down) {
                let key = event.vkCode as u8;
                thread::spawn(move || unsafe {
                    keybd_event(key, 0, KEYBD_EVENT_FLAGS(0), 0);
                    keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
                });
            }
            return LRESULT(1);
        }
        let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
        if let Ok(watchers) = WATCHERS.lock()
            && let Ok(mut held) = HELD.lock()
        {
            // A combo's key-up is swallowed too, if its key-down was.
            let swallowed_up = !down && held.contains(&(event.vkCode | 1 << 31));
            // The most specific match wins, so ctrl+c isn't shadowed by a plain c binding.
            let hit = watchers
                .iter()
                .filter(|(c, mods, _)| c.contains(&event.vkCode) && (!down || mods_held(*mods)))
                .max_by_key(|(_, mods, _)| mods.count_ones());
            if let Some((_, mods, tx)) = hit {
                let tag = if *mods != 0 { 1 << 31 } else { 0 };
                if down && !held.contains(&(event.vkCode | tag)) {
                    held.push(event.vkCode | tag);
                    let _ = tx.send(event.vkCode);
                } else if !down {
                    held.retain(|k| *k & !(1 << 31) != event.vkCode);
                }
                if *mods != 0 && (down || swallowed_up) {
                    return LRESULT(1);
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
    fn tapping_the_talk_key_types_it_and_holding_talks() {
        // A tap: released before HOLD, so it never counted as talking.
        assert!(!talk_key(true));
        assert!(talk_key(false));
        assert!(!PTT_DOWN.load(Ordering::Relaxed));
        // A hold: talking once HOLD has passed, and the release isn't replayed as a tap.
        assert!(!talk_key(true));
        thread::sleep(HOLD + Duration::from_millis(120));
        assert!(PTT_DOWN.load(Ordering::Relaxed));
        assert!(!talk_key(false));
        assert!(!PTT_DOWN.load(Ordering::Relaxed));
    }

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
        assert_eq!(vk("ctrl+shift+v"), None);
        assert_eq!(vk("cmd_x"), None);
        assert_eq!(combo("alt+space"), Some((ALT, 0x20)));
        assert_eq!(combo("Ctrl + Shift + K"), Some((CTRL | SHIFT, b'K' as u32)));
        assert_eq!(combo("numpad_add"), Some((0, 0x6B)));
        assert_eq!(combo("hyper+space"), None);
    }
}
