use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::BOOL;

// Python Vesper's default requires_confirmation list, minus tools not ported yet.
const GATED: &[&str] = &["remember_fact", "forget_fact"];
// Ported tools; their Python twins are hidden from the brain (see brain.rs).
pub const PORTED: &[&str] = &[
    "list_windows",
    "focus_window",
    "remember_fact",
    "forget_fact",
];
const NO_VAULT: &str = "No vault configured — set vault_path in settings to enable memory.";

pub type Approve<'a> = &'a dyn Fn(&str, &Value) -> Result<(), String>;

pub fn list() -> Value {
    let tool = |name: &str, description: &str, args: &[&str]| {
        let properties: serde_json::Map<String, Value> = args
            .iter()
            .map(|a| (a.to_string(), json!({"type": "string"})))
            .collect();
        json!({
            "name": name,
            "description": description,
            "inputSchema": {"type": "object", "properties": properties, "required": args},
        })
    };
    json!([
        tool(
            "list_windows",
            "List the titles of visible top-level windows on the user's PC.",
            &[]
        ),
        tool(
            "focus_window",
            "Bring the first visible window whose title contains `name` to the front.",
            &["name"]
        ),
        tool(
            "remember_fact",
            "Save a lasting fact about the user to their vault memory.",
            &["key", "value"]
        ),
        tool(
            "forget_fact",
            "Remove a previously remembered fact by its key.",
            &["key"]
        ),
    ])
}

pub fn call(
    name: &str,
    args: &Value,
    vault: Option<&Path>,
    approve: Approve,
) -> Result<String, String> {
    let arg = |key: &str| {
        args[key]
            .as_str()
            .ok_or_else(|| format!("missing argument: {key}"))
    };
    // Arguments are checked before asking, so the user never approves a call that can't run.
    let checked = match name {
        "list_windows" => vec![],
        "focus_window" => vec![arg("name")?],
        "remember_fact" => vec![arg("key")?, arg("value")?],
        "forget_fact" => vec![arg("key")?],
        _ => return Err(format!("unknown tool: {name}")),
    };
    if GATED.contains(&name) {
        approve(name, args)?;
    }
    match (name, checked.as_slice()) {
        ("list_windows", []) => Ok(visible_windows()
            .into_iter()
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join("\n")),
        ("focus_window", [needle]) => focus_window(needle),
        ("remember_fact", [key, value]) => {
            vault.map_or(Ok(NO_VAULT.into()), |v| remember(v, key, value))
        }
        ("forget_fact", [key]) => vault.map_or(Ok(NO_VAULT.into()), |v| forget(v, key)),
        _ => unreachable!("arguments were matched above"),
    }
}

fn remember(vault: &Path, key: &str, value: &str) -> Result<String, String> {
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(vault.join("MEMORY.md"))
        .map_err(|e| e.to_string())?;
    write!(file, "\n- {key}: {value}").map_err(|e| e.to_string())?;
    Ok(format!("Remembered: {key}: {value}"))
}

fn forget(vault: &Path, key: &str) -> Result<String, String> {
    let path = vault.join("MEMORY.md");
    let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let prefix = format!("- {key}:");
    let Some(line) = content.lines().find(|l| l.trim().starts_with(&prefix)) else {
        return Ok(format!("No fact with key: {key}"));
    };
    let with_newline = format!("{line}\n");
    let needle = if content.contains(&with_newline) {
        with_newline.as_str()
    } else {
        line
    };
    std::fs::write(&path, content.replacen(needle, "", 1)).map_err(|e| e.to_string())?;
    Ok(format!("Removed: {key}"))
}

fn visible_windows() -> Vec<(HWND, String)> {
    unsafe extern "system" fn collect(hwnd: HWND, found: LPARAM) -> BOOL {
        let found = unsafe { &mut *(found.0 as *mut Vec<(HWND, String)>) };
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
        if unsafe { IsWindowVisible(hwnd) }.as_bool() && len > 0 {
            found.push((hwnd, String::from_utf16_lossy(&buf[..len])));
        }
        true.into()
    }
    let mut found: Vec<(HWND, String)> = Vec::new();
    // EnumWindows calls `collect` once per window, handing back the pointer to `found`.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut found as isize)) };
    found
}

fn focus_window(needle: &str) -> Result<String, String> {
    let needle = needle.to_lowercase();
    let (hwnd, title) = visible_windows()
        .into_iter()
        .find(|(_, t)| t.to_lowercase().contains(&needle))
        .ok_or_else(|| format!("no visible window matching '{needle}'"))?;
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(format!("focused: {title}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn memory_tools_validate_then_ask_then_edit_memory_md() {
        let vault = std::env::temp_dir().join(format!("vesper-test-{}", std::process::id()));
        std::fs::create_dir_all(&vault).unwrap();
        let memory = vault.join("MEMORY.md");
        std::fs::write(&memory, "# Memory\n- old: x\n").unwrap();
        let read = || std::fs::read_to_string(&memory).unwrap();
        let deny = |_: &str, _: &Value| Err("[cancelled by user]".to_string());
        let allow = |_: &str, _: &Value| Ok(());
        let tea = json!({"key": "tea", "value": "green"});

        assert_eq!(
            call("remember_fact", &tea, Some(&vault), &deny),
            Err("[cancelled by user]".into())
        );
        assert_eq!(read(), "# Memory\n- old: x\n");
        assert_eq!(
            call(
                "remember_fact",
                &json!({"key": "tea"}),
                Some(&vault),
                &allow
            ),
            Err("missing argument: value".into())
        );

        assert_eq!(
            call("remember_fact", &tea, Some(&vault), &allow),
            Ok("Remembered: tea: green".into())
        );
        assert_eq!(read(), "# Memory\n- old: x\n\n- tea: green");
        assert_eq!(
            call("forget_fact", &json!({"key": "tea"}), Some(&vault), &allow),
            Ok("Removed: tea".into())
        );
        assert_eq!(read(), "# Memory\n- old: x\n\n");
        assert_eq!(
            call("forget_fact", &json!({"key": "nope"}), Some(&vault), &allow),
            Ok("No fact with key: nope".into())
        );

        assert!(
            call("remember_fact", &tea, None, &allow)
                .unwrap()
                .starts_with("No vault configured")
        );
        assert!(call("no_such_tool", &json!({}), None, &allow).is_err());
        std::fs::remove_dir_all(&vault).unwrap();
    }

    #[test]
    fn every_listed_tool_is_callable() {
        let never = |_: &str, _: &Value| Err("denied".to_string());
        for tool in list().as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            assert_ne!(
                call(name, &json!({}), None, &never),
                Err(format!("unknown tool: {name}"))
            );
        }
    }
}
