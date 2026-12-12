// Named routines ("work mode", "wind down"): a list of steps from config.json's "modes", run with
// tools Vesper already has. Only "wind down" is built in; the rest depend on which apps the user
// has under pc_control_apps, e.g.
//   "modes": {"work": {"open": ["code", "spotify"], "volume": 30, "minimize_all": true}}
use serde_json::{Value, json};

use crate::pc;

fn builtin(name: &str) -> Option<Value> {
    match name {
        "wind down" => Some(json!({"volume": 25, "brightness": 40})),
        _ => None,
    }
}

// "Work Mode" and "work" are the same mode; the user's own modes win over built-in ones.
fn find(conf: &Value, name: &str) -> Option<(String, Value)> {
    let want = name.trim().to_lowercase();
    let want = want.strip_suffix(" mode").unwrap_or(&want).trim();
    let own = conf["modes"]
        .as_object()
        .and_then(|modes| modes.iter().find(|(k, _)| k.to_lowercase() == want));
    match own {
        Some((k, v)) => Some((k.clone(), v.clone())),
        None => builtin(want).map(|v| (want.to_string(), v)),
    }
}

pub fn list(conf: &Value) -> String {
    let mut names: Vec<String> = vec!["wind down".into()];
    if let Some(modes) = conf["modes"].as_object() {
        names.extend(modes.keys().cloned());
    }
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by_key(|n| n.to_lowercase());
    names.join(", ")
}

pub fn run(conf: &Value, name: &str) -> Result<String, String> {
    let (name, mode) = find(conf, name)
        .ok_or_else(|| format!("no mode called {name:?}. Modes: {}", list(conf)))?;
    let mut done: Vec<String> = Vec::new();
    for app in mode["open"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        done.push(pc::launch_app(conf, app, false));
    }
    if let Some(level) = mode["volume"].as_i64() {
        done.push(pc::set_volume(level.clamp(0, 100)).unwrap_or_else(|e| e));
    }
    if let Some(level) = mode["brightness"].as_i64() {
        done.push(pc::set_brightness(level.clamp(0, 100)).unwrap_or_else(|e| e));
    }
    if mode["minimize_all"].as_bool() == Some(true) {
        done.push(pc::minimize_all());
    }
    if let Some(minutes) = mode["quiet_minutes"].as_u64() {
        crate::gate::quiet_for(minutes.min(24 * 60));
        done.push(format!("quiet for {minutes} minutes"));
    }
    if done.is_empty() {
        return Err(format!(
            "{name} mode has no steps: add \"open\", \"volume\", \"brightness\", \"minimize_all\" or \"quiet_minutes\" under modes.{name} in config.json"
        ));
    }
    Ok(format!("{name} mode: {}", done.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_ignore_case_and_the_word_mode_and_own_modes_win() {
        let conf = json!({"modes": {"Work": {"open": ["code"]}, "wind down": {"volume": 5}}});
        assert_eq!(find(&conf, "work mode").unwrap().0, "Work");
        assert_eq!(find(&conf, "WORK").unwrap().0, "Work");
        // The user's own "wind down" replaces the built-in one.
        assert_eq!(find(&conf, "Wind Down Mode").unwrap().1["volume"], 5);
        assert_eq!(find(&json!({}), "wind down").unwrap().1["volume"], 25);
        assert!(find(&json!({}), "party").is_none());
        assert_eq!(list(&conf), "wind down, Work");
    }

    #[test]
    fn a_mode_without_steps_is_an_error_not_a_silent_success() {
        let conf = json!({"modes": {"empty": {}}});
        assert!(run(&conf, "empty").unwrap_err().contains("no steps"));
        assert!(run(&conf, "nope").unwrap_err().contains("Modes:"));
    }
}
