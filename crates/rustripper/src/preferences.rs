//! What the program remembers until it is started again.

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::language::Words;

#[derive(Clone, Default)]
pub struct Preferences {
    pub words: Words,
    /// Nothing means the setting of the system.
    pub is_dark: Option<bool>,
    pub recent: Vec<Vec<PathBuf>>,
    pub export_folder: Option<PathBuf>,
}

const MAX_RECENT: usize = 8;

fn file() -> Option<PathBuf> {
    let folder = std::env::var_os("APPDATA").or_else(|| std::env::var_os("XDG_CONFIG_HOME")).map(PathBuf::from);
    Some(folder.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?.join("RustRipper").join("settings.json"))
}

impl Preferences {
    pub fn load() -> Self {
        let text = file().and_then(|f| fs::read_to_string(f).ok()).unwrap_or_default();
        serde_json::from_str(&text).map_or_else(|_| Self::default(), |value| Self::from_json(&value))
    }

    fn from_json(value: &Value) -> Self {
        let path = |v: &Value| v.as_str().map(PathBuf::from);
        let paths = |v: &Value| v.as_array().into_iter().flatten().filter_map(path).collect::<Vec<_>>();
        Self {
            words: Words::from_code(value["language"].as_str().unwrap_or_default()),
            is_dark: value["dark"].as_bool(),
            recent: value["recent"].as_array().into_iter().flatten().map(paths).filter(|p| !p.is_empty()).collect(),
            export_folder: path(&value["export_folder"]),
        }
    }

    fn to_json(&self) -> Value {
        json!({ "language": self.words.code(), "dark": self.is_dark, "recent": self.recent, "export_folder": self.export_folder })
    }

    pub fn save(&self) {
        // The program also works if nothing can be remembered.
        if let Some(file) = file() {
            let _ = file.parent().map(fs::create_dir_all);
            let _ = fs::write(file, format!("{:#}\n", self.to_json()));
        }
    }

    pub fn add_recent(&mut self, paths: Vec<PathBuf>) {
        self.recent.retain(|p| *p != paths);
        self.recent.insert(0, paths);
        self.recent.truncate(MAX_RECENT);
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_can_be_read_again() {
        let mut preferences = Preferences { words: Words::Vietnamese, is_dark: Some(false), ..Default::default() };
        preferences.recent = vec![vec!["a".into(), "b".into()]];
        let read = Preferences::from_json(&preferences.to_json());
        assert_eq!((read.words, read.is_dark, read.recent), (preferences.words, preferences.is_dark, preferences.recent));
        assert!(Preferences::from_json(&Value::Null).recent.is_empty());
    }
}
