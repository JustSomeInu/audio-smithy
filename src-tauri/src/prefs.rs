//! User preferences: `<config dir>/audio-editor/preferences.json`.
//! Same file and field names as the Python version, so settings carry over.

use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

const ALLOWED: &[(&str, &[&str])] = &[
    ("mode", &["simple", "advanced"]),
    ("export_format", &["wav", "mp3", "flac", "m4a", "opus"]),
    ("language", &["auto", "en", "de"]),
];

fn defaults() -> Map<String, Value> {
    match json!({
        "export_format": "wav", "loop": false, "mode": "simple", "crash_recovery": true,
        "finish_sound": false, "finish_open_folder": false, "finish_sleep": false,
        "microphone": "", "input_level_db": 0, "spectrogram": false, "language": "auto",
        "update_notice": true,
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

pub fn file(config_dir: &Path) -> PathBuf {
    config_dir.join("preferences.json")
}

fn same_kind(a: &Value, b: &Value) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

fn accept(key: &str, value: &Value, defaults: &Map<String, Value>) -> bool {
    let Some(default) = defaults.get(key) else { return false };
    if !same_kind(value, default) {
        return false;
    }
    match ALLOWED.iter().find(|(k, _)| *k == key) {
        Some((_, allowed)) => value.as_str().is_some_and(|s| allowed.contains(&s)),
        None => true,
    }
}

pub fn load(config_dir: &Path) -> Map<String, Value> {
    let defaults = defaults();
    let mut prefs = defaults.clone();
    if let Ok(text) = std::fs::read_to_string(file(config_dir)) {
        if let Ok(Value::Object(stored)) = serde_json::from_str::<Value>(&text) {
            for (k, v) in stored {
                if accept(&k, &v, &defaults) {
                    prefs.insert(k, v);
                }
            }
        }
    }
    prefs
}

pub fn save(config_dir: &Path, update: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let defaults = defaults();
    let mut prefs = load(config_dir);
    for (k, v) in update {
        if accept(k, v, &defaults) {
            prefs.insert(k.clone(), v.clone());
        }
    }
    std::fs::create_dir_all(config_dir).map_err(|e| e.to_string())?;
    let target = file(config_dir);
    let tmp = config_dir.join(format!(".preferences-{}.json", uuid::Uuid::new_v4().simple()));
    let text = serde_json::to_string_pretty(&Value::Object(prefs.clone())).map_err(|e| e.to_string())?;
    // write-then-rename so a crash never leaves a half-written file
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;
    Ok(prefs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("ae-prefs-{}", uuid::Uuid::new_v4().simple()));
        let mut update = Map::new();
        update.insert("mode".into(), json!("advanced"));
        update.insert("export_format".into(), json!("ogg")); // not allowed
        update.insert("loop".into(), json!("yes")); // wrong type
        update.insert("unknown".into(), json!(1));
        let saved = save(&dir, &update).unwrap();
        assert_eq!(saved["mode"], "advanced");
        assert_eq!(saved["export_format"], "wav");
        assert_eq!(saved["loop"], false);
        assert!(!saved.contains_key("unknown"));
        assert_eq!(load(&dir)["mode"], "advanced");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
