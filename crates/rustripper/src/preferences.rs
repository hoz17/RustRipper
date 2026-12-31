//! What the program remembers until it is started again.

use std::fs;
use std::ops::RangeInclusive;
use std::path::PathBuf;

use ripper_core::options::{Choice, ExportOptions, OpenOptions};
use ripper_core::project::FileKind;
use serde_json::{Value, json};

use crate::language::Words;

#[derive(Clone, PartialEq)]
pub struct Preferences {
    pub words: Words,
    /// Nothing means the setting of the system.
    pub is_dark: Option<bool>,
    /// The size of everything in the window
    pub zoom: f32,
    /// Whether the last game is opened when the program starts
    pub reopens_last: bool,
    /// Whether the program asks for a new version when it starts
    pub checks_updates: bool,
    /// How many threads open and export games. 0 means one for each core.
    pub threads: usize,
    pub recent: Vec<Vec<PathBuf>>,
    pub view: ViewOptions,
    pub open: OpenOptions,
    pub export: ExportOptions,
    pub export_folder: Option<PathBuf>,
    /// The kinds of files which are not selected when the window for exporting opens
    pub excluded: Vec<FileKind>,
    /// Whether the folder is shown after an export
    pub shows_exported: bool,
    /// The folder for games from devices and for files from servers, or nothing for the usual one
    pub download_folder: Option<PathBuf>,
    /// Whether a game which loads bundles from a server shows them when it was opened
    pub shows_remote: bool,
}

/// How files are shown
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewOptions {
    pub code_size: f32,
    pub has_line_numbers: bool,
    /// Whether sounds and videos start when they are selected
    pub starts_playing: bool,
    pub repeats: bool,
    pub volume: f32,
    pub has_grid: bool,
}

pub const ZOOMS: RangeInclusive<f32> = 0.7..=2.5;
pub const CODE_SIZES: RangeInclusive<f32> = 9.0..=28.0;
const MAX_RECENT: usize = 8;

/// The kinds of files which games have, with their names in the file.
pub const KINDS: [(FileKind, &str); 15] = [
    (FileKind::Scene, "scenes"),
    (FileKind::Prefab, "prefabs"),
    (FileKind::Texture, "textures"),
    (FileKind::Sprite, "sprites"),
    (FileKind::Material, "materials"),
    (FileKind::Mesh, "meshes"),
    (FileKind::Shader, "shaders"),
    (FileKind::Audio, "sounds"),
    (FileKind::Video, "videos"),
    (FileKind::Font, "fonts"),
    (FileKind::Text, "texts"),
    (FileKind::Script, "scripts"),
    (FileKind::Asset, "assets"),
    (FileKind::Settings, "settings"),
    (FileKind::Project, "project"),
];

impl Default for ViewOptions {
    fn default() -> Self {
        Self { code_size: 13.0, has_line_numbers: true, starts_playing: false, repeats: false, volume: 0.8, has_grid: true }
    }
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            words: Words::default(),
            is_dark: None,
            zoom: 1.0,
            reopens_last: false,
            checks_updates: true,
            threads: 0,
            recent: Vec::new(),
            view: ViewOptions::default(),
            open: OpenOptions::default(),
            export: ExportOptions::default(),
            export_folder: None,
            excluded: Vec::new(),
            shows_exported: false,
            download_folder: None,
            shows_remote: true,
        }
    }
}

/// The folder for the file with the preferences
pub fn folder() -> Option<PathBuf> {
    let folder = std::env::var_os("APPDATA").or_else(|| std::env::var_os("XDG_CONFIG_HOME")).map(PathBuf::from);
    Some(folder.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?.join("RustRipper"))
}

fn file() -> Option<PathBuf> {
    Some(folder()?.join("settings.json"))
}

/// Replaces a value if the file has a valid one, so unknown and damaged entries keep the default.
fn read<T>(target: &mut T, value: Option<T>) {
    if let Some(value) = value {
        *target = value;
    }
}

fn read_number(target: &mut f32, value: &Value, range: RangeInclusive<f32>) {
    read(target, value.as_f64().map(|v| (v as f32).clamp(*range.start(), *range.end())));
}

fn choice<T: Choice>(value: &Value) -> Option<T> {
    value.as_str().and_then(T::from_code)
}

/// Rounds a number, because the file should have 1.1 and not 1.100000023841858.
fn rounded(value: f32) -> f64 {
    (f64::from(value) * 1000.0).round() / 1000.0
}

impl Preferences {
    pub fn load() -> Self {
        let text = file().and_then(|f| fs::read_to_string(f).ok()).unwrap_or_default();
        serde_json::from_str(&text).map_or_else(|_| Self::default(), |value| Self::from_json(&value))
    }

    fn from_json(value: &Value) -> Self {
        let path = |v: &Value| v.as_str().map(PathBuf::from);
        let paths = |v: &Value| v.as_array().into_iter().flatten().filter_map(path).collect::<Vec<_>>();
        let mut result = Self {
            words: Words::from_code(value["language"].as_str().unwrap_or_default()),
            is_dark: value["dark"].as_bool(),
            recent: value["recent"].as_array().into_iter().flatten().map(paths).filter(|p| !p.is_empty()).collect(),
            export_folder: path(&value["export_folder"]),
            download_folder: path(&value["download_folder"]),
            ..Self::default()
        };
        read_number(&mut result.zoom, &value["zoom"], ZOOMS);
        read(&mut result.reopens_last, value["reopen_last"].as_bool());
        read(&mut result.checks_updates, value["check_updates"].as_bool());
        read(&mut result.threads, value["threads"].as_u64().map(|count| count.min(256) as usize));
        read(&mut result.shows_exported, value["show_exported"].as_bool());
        read(&mut result.shows_remote, value["show_remote"].as_bool());
        let excluded = value["excluded"].as_array().into_iter().flatten().filter_map(Value::as_str);
        result.excluded = excluded.filter_map(|name| KINDS.iter().find(|(_, n)| *n == name)).map(|(kind, _)| *kind).collect();

        let (view, stored) = (&mut result.view, &value["view"]);
        read_number(&mut view.code_size, &stored["code_size"], CODE_SIZES);
        read(&mut view.has_line_numbers, stored["line_numbers"].as_bool());
        read(&mut view.starts_playing, stored["play_at_once"].as_bool());
        read(&mut view.repeats, stored["repeat"].as_bool());
        read_number(&mut view.volume, &stored["volume"], 0.0..=1.0);
        read(&mut view.has_grid, stored["grid"].as_bool());

        let (open, stored) = (&mut result.open, &value["open"]);
        read(&mut open.scripts, choice(&stored["scripts"]));
        read(&mut open.folders, choice(&stored["folders"]));
        read(&mut open.packages, choice(&stored["packages"]));
        open.version = stored["unity_version"].as_str().and_then(|v| v.parse().ok());
        open.key = stored["key"].as_str().map(str::to_owned);

        let (export, stored) = (&mut result.export, &value["export"]);
        read(&mut export.images, choice(&stored["images"]));
        read(&mut export.audio, choice(&stored["sounds"]));
        read(&mut export.shaders, choice(&stored["shader_variants"]));
        read(&mut export.lua, choice(&stored["lua"]));
        read(&mut export.has_meta_files, stored["meta_files"].as_bool());
        read(&mut export.has_sprite_images, stored["sprite_images"].as_bool());
        read(&mut export.has_mesh_models, stored["mesh_models"].as_bool());
        read(&mut export.checks_scripts, stored["check_scripts"].as_bool());
        export.editor = path(&stored["editor"]);
        result
    }

    fn to_json(&self) -> Value {
        let excluded: Vec<&str> = KINDS.iter().filter(|(kind, _)| self.excluded.contains(kind)).map(|(_, name)| *name).collect();
        json!({
            "language": self.words.code(),
            "dark": self.is_dark,
            "zoom": rounded(self.zoom),
            "reopen_last": self.reopens_last,
            "check_updates": self.checks_updates,
            "threads": self.threads,
            "recent": self.recent,
            "view": {
                "code_size": rounded(self.view.code_size),
                "line_numbers": self.view.has_line_numbers,
                "play_at_once": self.view.starts_playing,
                "repeat": self.view.repeats,
                "volume": rounded(self.view.volume),
                "grid": self.view.has_grid,
            },
            "open": {
                "scripts": self.open.scripts.code(),
                "folders": self.open.folders.code(),
                "packages": self.open.packages.code(),
                "unity_version": self.open.version.map(|v| v.to_string()),
                "key": self.open.key,
            },
            "export": {
                "images": self.export.images.code(),
                "sounds": self.export.audio.code(),
                "shader_variants": self.export.shaders.code(),
                "lua": self.export.lua.code(),
                "meta_files": self.export.has_meta_files,
                "sprite_images": self.export.has_sprite_images,
                "mesh_models": self.export.has_mesh_models,
                "check_scripts": self.export.checks_scripts,
                "editor": self.export.editor,
            },
            "export_folder": self.export_folder,
            "excluded": excluded,
            "show_exported": self.shows_exported,
            "download_folder": self.download_folder,
            "show_remote": self.shows_remote,
        })
    }

    pub fn save(&self) {
        // The program also works if nothing can be remembered.
        if let Some(file) = file() {
            let _ = file.parent().map(fs::create_dir_all);
            let _ = fs::write(file, format!("{:#}\n", self.to_json()));
        }
    }

    /// The folder for games from devices and for files from servers
    pub fn downloads(&self) -> PathBuf {
        self.download_folder.clone().unwrap_or_else(|| {
            let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
            home.join("Downloads").join("RustRipper")
        })
    }

    pub fn add_recent(&mut self, paths: Vec<PathBuf>) {
        self.recent.retain(|p| *p != paths);
        self.recent.insert(0, paths);
        self.recent.truncate(MAX_RECENT);
    }

    /// Restores the choices, but keeps the language and the opened games.
    pub fn reset(&mut self) {
        let old = std::mem::take(self);
        (self.words, self.recent) = (old.words, old.recent);
    }

    /// Runs something which uses many threads with the chosen number of them.
    pub fn with_threads<R: Send>(threads: usize, run: impl FnOnce() -> R + Send) -> R {
        if threads == 0 {
            return run();
        }
        match rayon::ThreadPoolBuilder::new().num_threads(threads).build() {
            Ok(pool) => pool.install(run),
            Err(_) => run(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ripper_core::options::{AudioFormat, Folders, ImageFormat, LuaFormat, PackageSource, ScriptDetail, ShaderVariants};

    #[test]
    fn preferences_can_be_read_again() {
        let preferences = Preferences {
            is_dark: Some(false),
            zoom: 1.1,
            reopens_last: true,
            checks_updates: false,
            threads: 3,
            recent: vec![vec!["a".into(), "b".into()]],
            export_folder: Some("out".into()),
            excluded: vec![FileKind::Audio, FileKind::Script],
            shows_exported: true,
            download_folder: Some("downloads".into()),
            shows_remote: false,
            open: OpenOptions {
                scripts: ScriptDetail::Declarations,
                folders: Folders::Types,
                version: "2021.3.5f1".parse().ok(),
                packages: PackageSource::Game,
                editor: None,
                key: Some("secret".into()),
            },
            export: ExportOptions {
                images: ImageFormat::Tga,
                audio: AudioFormat::Wav,
                shaders: ShaderVariants::All,
                lua: LuaFormat::Bytecode,
                has_meta_files: false,
                has_sprite_images: true,
                has_mesh_models: true,
                checks_scripts: false,
                editor: Some("editor".into()),
            },
            view: ViewOptions {
                code_size: 15.5,
                has_line_numbers: false,
                starts_playing: true,
                repeats: true,
                volume: 0.25,
                has_grid: false,
            },
            words: Words::Vietnamese,
        };
        assert!(Preferences::from_json(&preferences.to_json()) == preferences);
    }

    #[test]
    fn wrong_values_are_replaced() {
        assert!(Preferences::from_json(&Value::Null) == Preferences::default());
        let text = r#"{"zoom": 90, "threads": -1, "excluded": ["sounds", "?"], "view": {"volume": "loud"}, "open": {"scripts": "some"}}"#;
        let preferences = Preferences::from_json(&serde_json::from_str(text).unwrap());
        assert_eq!((preferences.zoom, preferences.threads, &*preferences.excluded), (2.5, 0, &[FileKind::Audio][..]));
        assert_eq!((preferences.view.volume, preferences.open.scripts), (0.8, ScriptDetail::Full));
    }

    #[test]
    fn the_language_stays_after_a_reset() {
        let mut preferences = Preferences { words: Words::Vietnamese, zoom: 2.0, recent: vec![vec!["a".into()]], ..Default::default() };
        preferences.reset();
        assert_eq!((preferences.words, preferences.zoom), (Words::Vietnamese, 1.0));
        assert_eq!(preferences.recent.len(), 1);
    }
}
