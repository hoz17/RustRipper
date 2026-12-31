//! What can be chosen about opening and exporting games. The window and the command line have the same choices.

use std::path::PathBuf;

use ripper_io::UnityVersion;

/// Something which can be chosen from a list. Each choice has a name for files and for the command line.
pub trait Choice: Copy + PartialEq + 'static {
    const ALL: &'static [(Self, &'static str)];

    fn code(self) -> &'static str {
        Self::ALL.iter().find(|(choice, _)| *choice == self).map_or("", |(_, code)| code)
    }

    fn from_code(code: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, c)| c.eq_ignore_ascii_case(code)).map(|(choice, _)| *choice)
    }
}

/// How much of the scripts is created
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScriptDetail {
    /// No scripts at all
    None,
    /// Types with their members, but without the code of methods
    Declarations,
    #[default]
    Full,
}

impl Choice for ScriptDetail {
    const ALL: &'static [(Self, &'static str)] = &[(Self::Full, "full"), (Self::Declarations, "declarations"), (Self::None, "none")];
}

/// Where the assets of bundles are placed. Other assets do not have their original folders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Folders {
    /// The folders of the original project, if the bundle knows them
    #[default]
    Original,
    /// One folder for each type of asset
    Types,
}

impl Choice for Folders {
    const ALL: &'static [(Self, &'static str)] = &[(Self::Original, "original"), (Self::Types, "types")];
}

/// Where the code of the packages of Unity comes from, such as the one for user interfaces
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PackageSource {
    /// The project uses the original packages: those of an installed editor and those which Unity downloads.
    #[default]
    Original,
    /// The project only uses packages which are a part of an installed editor, and what they need.
    Installed,
    /// The code in the game is restored like the one of the game itself.
    Game,
}

impl Choice for PackageSource {
    const ALL: &'static [(Self, &'static str)] = &[(Self::Original, "original"), (Self::Installed, "installed"), (Self::Game, "game")];
}

/// Choices which decide what the project contains. They are needed when a game is opened.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenOptions {
    pub scripts: ScriptDetail,
    pub folders: Folders,
    /// The version of Unity for games whose files do not contain it
    pub version: Option<UnityVersion>,
    pub packages: PackageSource,
    /// The folder of a Unity editor, for editors which Unity Hub does not know
    pub editor: Option<PathBuf>,
    /// The key for encrypted asset bundles, if it cannot be found in the game
    pub key: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageFormat {
    #[default]
    Png,
    Tga,
    Bmp,
    /// Images with transparent parts are written as PNG files, because JPEG files cannot contain them.
    Jpeg,
}

impl Choice for ImageFormat {
    const ALL: &'static [(Self, &'static str)] = &[(Self::Png, "png"), (Self::Tga, "tga"), (Self::Bmp, "bmp"), (Self::Jpeg, "jpg")];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioFormat {
    /// The data of the game, which is only converted if other programs could not open it
    #[default]
    Original,
    Wav,
}

impl Choice for AudioFormat {
    const ALL: &'static [(Self, &'static str)] = &[(Self::Original, "original"), (Self::Wav, "wav")];
}

/// What is written for compiled Lua files
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LuaFormat {
    #[default]
    Source,
    /// The compiled file, without what the game did to it so that other programs cannot read it
    Bytecode,
    /// The file as it is in the game
    Original,
}

impl Choice for LuaFormat {
    const ALL: &'static [(Self, &'static str)] = &[(Self::Source, "source"), (Self::Bytecode, "bytecode"), (Self::Original, "original")];
}

/// How many of the variants of each shader program are written
pub use ripper_shader::lab::Variants as ShaderVariants;

impl Choice for ShaderVariants {
    const ALL: &'static [(Self, &'static str)] = &[(Self::Keywords, "keywords"), (Self::One, "one"), (Self::All, "all")];
}

/// Choices about the exported files
#[derive(Clone, Debug, PartialEq)]
pub struct ExportOptions {
    pub images: ImageFormat,
    pub audio: AudioFormat,
    pub shaders: ShaderVariants,
    pub lua: LuaFormat,
    /// Whether files get a `.meta` file. Unity needs them to find the files which others refer to.
    pub has_meta_files: bool,
    /// Whether sprites are also cut out as images
    pub has_sprite_images: bool,
    /// Whether meshes are also written as OBJ files
    pub has_mesh_models: bool,
    /// Whether scripts are compiled with an installed Unity editor, and code with errors becomes comments
    pub checks_scripts: bool,
    /// The folder of the editor, if it is not where Unity Hub puts them
    pub editor: Option<PathBuf>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            images: ImageFormat::Png,
            audio: AudioFormat::Original,
            shaders: ShaderVariants::Keywords,
            lua: LuaFormat::Source,
            has_meta_files: true,
            has_sprite_images: false,
            has_mesh_models: false,
            checks_scripts: true,
            editor: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_are_found_by_their_names() {
        for (format, code) in ImageFormat::ALL {
            assert_eq!((ImageFormat::from_code(code), format.code()), (Some(*format), *code));
        }
        assert_eq!(ScriptDetail::from_code("FULL"), Some(ScriptDetail::Full));
        assert_eq!(AudioFormat::from_code("ogg"), None);
    }
}
