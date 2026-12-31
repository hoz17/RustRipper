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
    Ok(Opened { project: Project::new(Arc::new(game), scripts, options.folders, progress)?, code_error })
}

/// All texts in the code of a game. The key for encrypted files is often one of them.
pub fn texts(code: &GameCode, version: UnityVersion) -> Vec<String> {
    if let Some(metadata) = code.metadata.as_ref().and_then(|data| Metadata::read(data.clone(), version).ok()) {
        return (0..metadata.literal_count()).filter_map(|number| metadata.literal(number)).collect();
    }
    code.assemblies.iter().filter_map(|(_, data)| Module::read(data.clone()).ok()).flat_map(|module| module.user_strings()).collect()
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
