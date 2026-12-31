//! Finds the code of a game and reads it.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use ripper_core::encrypted::Keys;
use ripper_core::game::GameCode;
use ripper_core::options::{OpenOptions, PackageSource, ScriptDetail};
use ripper_core::project::{Project, ScriptSources};
use ripper_core::{Game, Progress};
use ripper_io::{Error, Result, UnityVersion, bail};

use crate::arm64::program::Program;
use crate::binary::Binary;
use crate::decompile::Decompiler;
use crate::dotnet::{DotNet, Module};
use crate::il::DotNetCode;
use crate::il2cpp::Il2Cpp;
use crate::metadata::Metadata;
use crate::model::Code;
use crate::packages::Packages;
use crate::repair::find_editor;
use crate::script_types::ScriptTypeFinder;
use crate::source::BodySource;
use crate::sources::Sources;

/// The code of a game with everything that is needed to read its methods
pub struct GameSource {
    pub code: Arc<Code>,
    pub origin: Origin,
}

pub enum Origin {
    DotNet(DotNet),
    Il2Cpp(Box<Il2Cpp>),
}

/// A game which was opened
pub struct Opened {
    pub project: Project,
    /// Why the scripts of the game are missing
    pub code_error: Option<Error>,
    /// Addresses in the code which may be the server with the asset bundles, if the lists of the game do not have it
    pub servers: Vec<String>,
}

/// Opens a game together with its code.
pub fn open<P: AsRef<Path>>(paths: &[P], options: &OpenOptions, progress: &Progress) -> Result<Opened> {
    let keys = Keys { known: options.key.as_deref(), texts: Some(&texts) };
    let mut game = Game::open_with_keys(paths, options.version, &keys, progress)?;
    if game.assets().next().is_none() {
        bail!("no assets of a Unity game were found");
    }
    let source = GameSource::read(&game, progress);
    progress.check()?;
    let needs_server = game.remote.lists.iter().any(|list| !list.variables().is_empty());
    let servers = if needs_server { likely_servers(texts(&game.code, game.version)) } else { Vec::new() };
    let mut scripts: Option<Arc<dyn ScriptSources>> = None;
    let code_error = match source {
        Ok(mut source) => {
            let uses_packages = options.scripts != ScriptDetail::None && options.packages != PackageSource::Game;
            let has_downloads = options.packages == PackageSource::Original;
            let packages =
                if uses_packages { source.find_packages(&game, options.editor.as_deref(), has_downloads) } else { Packages::default() };
            source.connect(&mut game);
            if options.scripts != ScriptDetail::None {
                let code = source.code.clone();
                let bodies = if options.scripts == ScriptDetail::Full { source.into_bodies() } else { None };
                scripts = Some(Arc::new(Sources::new(code, bodies, game.version, packages)));
            }
            None
        }
        Err(error) => Some(error),
    };
    Ok(Opened { project: Project::new(Arc::new(game), scripts, options.folders, progress)?, code_error, servers })
}

/// All texts in the code of a game. The key for encrypted files is often one of them.
pub fn texts(code: &GameCode, version: UnityVersion) -> Vec<String> {
    if let Some(metadata) = code.metadata.as_ref().and_then(|data| Metadata::read(data.clone(), version).ok()) {
        return (0..metadata.literal_count()).filter_map(|number| metadata.literal(number)).collect();
    }
    code.assemblies.iter().filter_map(|(_, data)| Module::read(data.clone()).ok()).flat_map(|module| module.user_strings()).collect()
}

/// The addresses in texts which look like a server for files. The most likely ones come first.
fn likely_servers(texts: Vec<String>) -> Vec<String> {
    const WORDS: [&str; 16] = [
        "cdn",
        "bundle",
        "asset",
        "addressable",
        "hotfix",
        "hotupdate",
        "patch",
        "remote",
        "resource",
        "download",
        "static",
        "storage",
        "cloudfront",
        "aliyuncs",
        "myqcloud",
        "r2.dev",
    ];
    // These are in the code of Unity and of many libraries.
    const OTHERS: [&str; 5] = ["unity3d.com", "unity.com", "github.com", "microsoft.com", "w3.org"];
    let mut servers: Vec<(usize, String)> = Vec::new();
    for text in texts {
        let text = text.trim();
        let lower = text.to_lowercase();
        let Some(rest) = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) else { continue };
        let host = rest.split(['/', ':', '?']).next().unwrap_or(rest);
        let count = WORDS.iter().filter(|word| lower.contains(*word)).count();
        let is_wrong = !host.contains('.') || text.contains(char::is_whitespace) || OTHERS.iter().any(|other| host.ends_with(other));
        if count > 0 && !is_wrong && !servers.iter().any(|(_, known)| known == text) {
            servers.push((count, text.to_owned()));
        }
    }
    servers.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
    servers.into_iter().take(20).map(|(_, server)| server).collect()
}

impl GameSource {
    /// Reads the code of a game. An error means that the scripts are missing, but the assets can be used anyway.
    pub fn read(game: &Game, progress: &Progress) -> Result<Self> {
        progress.start("Reading code", 0);
        let (metadata, binary) = (&game.code.metadata, &game.code.binary);
        if let (Some(metadata), Some((path, binary))) = (metadata, binary) {
            let metadata = Metadata::read(metadata.clone(), game.version)?;
            let binary = Binary::read(binary.clone()).map_err(|e| e.within(path))?;
            let il2cpp = Il2Cpp::new(binary, metadata)?;
            let mut code = il2cpp.to_code();
            code.name_accessors();
            for assembly in &mut code.assemblies {
                assembly.is_engine = ripper_core::assemblies::engine_assembly(&assembly.name, game.version).is_some();
            }
            return Ok(Self { code: Arc::new(code), origin: Origin::Il2Cpp(Box::new(il2cpp)) });
        }
        if game.code.assemblies.is_empty() {
            bail!("the game has no code which can be read");
        }
        let mut dotnet = DotNet::read(&game.code.assemblies);
        let mut code = dotnet.to_code();
        code.name_accessors();
        Ok(Self { code: Arc::new(code), origin: Origin::DotNet(dotnet) })
    }

    /// Finds the packages of an installed editor which can replace a part of the code. The editor must have the same version
    /// except for the last number, because the packages are different otherwise.
    pub fn find_packages(&mut self, game: &Game, editor: Option<&Path>, has_downloads: bool) -> Packages {
        let version = game.version;
        let editor = find_editor(version, editor).filter(|e| (e.version.major, e.version.minor) == (version.major, version.minor));
        // The code cannot be changed any more after something else uses it.
        let Some(code) = Arc::get_mut(&mut self.code) else { return Packages::default() };
        let folder = editor.and_then(|e| e.packages());
        let scripts: BTreeSet<_> = game
            .assets()
            .filter_map(|id| game.script_name(id))
            .map(|name| (name.assembly.clone(), name.namespace.clone(), name.class.clone()))
            .collect();
        let result = Packages::find(folder.as_deref(), has_downloads.then_some(version), code, &scripts.into_iter().collect::<Vec<_>>());
        // The code of the project can only use the public members of these assemblies.
        for assembly in &mut code.assemblies {
            assembly.is_engine |= result.has_assembly(&assembly.name);
        }
        result
    }

    /// What turns the code of methods into C#
    pub fn into_bodies(self) -> Option<Arc<dyn BodySource>> {
        match self.origin {
            Origin::DotNet(dotnet) => {
                let il = DotNetCode { code: self.code.clone(), dotnet };
                Some(Arc::new(Decompiler::new(self.code, Box::new(il))))
            }
            Origin::Il2Cpp(il2cpp) => Some(Arc::new(Decompiler::for_program(Program::new(self.code, *il2cpp)?))),
        }
    }

    /// Lets a game read the fields of its scripts.
    pub fn connect(&self, game: &mut Game) {
        let version = game.version;
        game.set_script_types(Box::new(ScriptTypeFinder::new(self.code.clone(), version)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_are_found_in_texts() {
        let texts = [
            "https://api.example.com/v1",
            "https://cdn.example.com/bundles",
            "http://localhost/cdn",
            "See https://a.b/cdn",
            "https://static.example.com",
            "https://docs.unity3d.com/asset",
        ];
        let servers = likely_servers(texts.map(str::to_owned).into());
        assert_eq!(servers, ["https://cdn.example.com/bundles", "https://static.example.com"]);
    }
}
