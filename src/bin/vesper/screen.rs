use std::ffi::c_void;
use std::thread;

use serde_json::{Value, json};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::keys;

// Python Vesper's screen_read.py wording.
const SYSTEM: &str = "Respond in plain text only, no markdown formatting, be concise.";
const INSTRUCTION: &str = "Look at the attached screenshot(s) and respond to whatever is most relevant -- explain \
an error, answer a visible question, or give a short summary if nothing specific stands out. Keep it concise. \
Plain text only, no markdown formatting.";

pub enum ScreenOut {
    Captured(usize),
    Answer(String),
    Dismissed,
    Error(String),
}

// Capture adds a screenshot, ask sends them all to the brain, copy puts the last answer on the
// clipboard, dismiss clears. Keys come from Python's screen_read_*_hotkey settings.
pub fn spawn(conf: &Value, out: impl Fn(ScreenOut) + Send + 'static) {
    let key = |name: &str| {
        conf[name]
            .as_str()
            .filter(|k| !k.is_empty())
            .and_then(keys::vk)
    };
    let (capture, ask, copy, dismiss) = (
        key("screen_read_capture_hotkey"),
        key("screen_read_ask_hotkey"),
        key("screen_read_copy_hotkey"),
        key("screen_read_dismiss_hotkey"),
    );
    let codes: Vec<u32> = [capture, ask, copy, dismiss]
        .into_iter()
        .flatten()
        .collect();
    if codes.is_empty() {
        return;
    }
    let presses = keys::watch(codes);
    thread::spawn(move || {
        let mut shots: Vec<Vec<u8>> = Vec::new();
        let mut last = String::new();
        for vk in presses {
            if crate::config::paused() {
                continue;
            }
            let pressed = Some(vk);
            if pressed == capture {
                match screenshot_png() {
                    Ok(png) => {
                        shots.push(png);
                        out(ScreenOut::Captured(shots.len()));
                    }
                    Err(e) => out(ScreenOut::Error(format!("screenshot failed: {e}"))),
                }
            } else if pressed == ask {
                if shots.is_empty()
                    && let Ok(png) = screenshot_png()
                {
                    shots.push(png);
                }
                let mut content: Vec<Value> = shots
                    .drain(..)
                    .map(|png| json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": base64(&png)}}))
                    .collect();
                content.push(json!({"type": "text", "text": INSTRUCTION}));
                match crate::brain::one_shot_content(SYSTEM, Value::Array(content)) {
                    Ok(answer) => {
                        last = answer.clone();
                        out(ScreenOut::Answer(answer));
                    }
                    Err(e) => out(ScreenOut::Error(format!("screen read failed: {e}"))),
                }
            } else if pressed == copy && !last.is_empty() {
                let _ = arboard::Clipboard::new().and_then(|mut c| c.set_text(last.clone()));
            } else if pressed == dismiss {
                shots.clear();
                out(ScreenOut::Dismissed);
            }
        }
    });
}

// The whole virtual desktop (all monitors) as PNG bytes.
pub fn screenshot_png() -> Result<Vec<u8>, String> {
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if w <= 0 || h <= 0 {
        return Err("no screen".into());
    }
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let previous = SelectObject(memory, bitmap.into());
        let copied = BitBlt(memory, 0, 0, w, h, Some(screen), x, y, SRCCOPY);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // Negative height = rows top-down, the order PNG wants.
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
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(memory, previous);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        copied.map_err(|e| e.to_string())?;
        if lines == 0 {
            return Err("GetDIBits failed".into());
        }
    }
    // GDI hands back BGRA with an unused alpha byte.
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    rgba_png(w as u32, h as u32, &pixels)
}

pub fn rgba_png(w: u32, h: u32, pixels: &[u8]) -> Result<Vec<u8>, String> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(png)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    // Sends a synthetic solid-red image through the real brain: cargo test -- --ignored
    #[test]
    #[ignore]
    fn vision_round_trip() {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 8, 8);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 0, 0, 255].repeat(64))
                .unwrap();
        }
        let content = json!([
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": base64(&png)}},
            {"type": "text", "text": "What single colour fills this image? One word."}
        ]);
        let answer = crate::brain::one_shot_content("Answer in one word.", content).unwrap();
        assert!(answer.to_lowercase().contains("red"), "{answer}");
    }

    // Grabs the real desktop: cargo test -- --ignored
    #[test]
    #[ignore]
    fn screenshot_is_a_png() {
        let png = screenshot_png().unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }
}
