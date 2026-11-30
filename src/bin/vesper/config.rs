use std::path::PathBuf;

use serde_json::{Value, json};

// Python Vesper's defaults (voice/config.py) for the keys Rust reads; the user's
// %APPDATA%\Vesper\config.json wins key by key, exactly like Python's load().
pub fn load() -> Value {
    let mut conf = json!({
        "requires_confirmation": [
            "remember_fact", "create_note", "append_note", "forget_fact", "create_calendar_event",
            // Not in Python's default list, but deleting calendar data deserves a confirm.
            "delete_calendar_event"
        ],
        "pc_control_apps": {},
        "filesearch_roots": [],
        "filesearch_denylist": [
            ".env", ".ssh", "*.key", "*.pem", "*.pfx", "id_rsa", "credentials", "*.sqlite", "AppData"
        ],
    });
    let user = std::fs::read_to_string(crate::data_dir().join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    if let Some(Value::Object(user)) = user {
        for (key, value) in user {
            conf[key] = value;
        }
    }
    conf
}

pub fn vault_dir(conf: &Value) -> Option<PathBuf> {
    let path = PathBuf::from(conf["vault_path"].as_str()?.trim());
    path.is_dir().then_some(path)
}
