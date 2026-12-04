// %APPDATA%\Vesper\vesper.log: problems, notices and panics, so they outlive the window.
use std::fs::{self, OpenOptions};
use std::io::Write;

const ROLL_AT: u64 = 1 << 20;

pub fn line(text: &str) {
    let path = crate::data_dir().join("vesper.log");
    // One old generation is kept as vesper.log.1.
    if fs::metadata(&path).is_ok_and(|m| m.len() > ROLL_AT) {
        let _ = fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let stamp = crate::clock::iso(crate::clock::epoch_now());
        let _ = writeln!(file, "{stamp}Z {}", text.replace('\n', " | "));
    }
}

pub fn catch_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        line(&format!("panic: {info}"));
        default(info);
    }));
}
