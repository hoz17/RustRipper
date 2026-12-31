//! A game which was opened: its serialized files, resources and code.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use rayon::prelude::*;
use ripper_io::bundle::{ArchiveEntry, ArchiveKind, read_archive};
use ripper_io::files::{GameFile, check_size, group_split_files, is_zip, list_folder, list_zip, load_parts, map_file, single_file};
use ripper_io::serialized::{SerializedFile, fix_file_name};
use ripper_io::tpk::TypeDatabase;
use ripper_io::types::TypeNode;
use ripper_io::{Bytes, Error, Pointer, Result, UnityVersion, Value};

use crate::class;
use crate::encrypted::{self, Keys, Locked, YOO_ASSET};
use crate::progress::Progress;
use crate::references;
use crate::remote::Remote;

/// An object of the game: the number of the file and the number of the object in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AssetId {
    pub file: u32,
    pub object: u32,
}

/// A serialized file of the game with what is needed to follow references.
pub struct AssetFile {
    pub name: String,
    /// Where the file is, for example the path of a bundle followed by the name in it.
    pub path: String,
    /// The bundle which contains the file, if any.
    pub bundle: Option<String>,
    pub content: SerializedFile,
    objects: HashMap<i64, u32>,
    /// The numbers of the files to which this file refers.
    externals: Vec<Option<u32>>,
    /// Whether the file is outside of archives such as an APK
    is_loose: bool,
}

/// Finds the fields of scripts, which are not in the files of a game.
pub trait ScriptTypes: Send + Sync {
    /// The stored fields of a class. Those of a script follow the fields of the class `MonoBehaviour`.
    fn fields(&self, assembly: &str, namespace: &str, class: &str) -> Option<ScriptFields>;
}

/// The stored fields of a script.
#[derive(Clone, Debug, Default)]
pub struct ScriptFields {
    pub fields: Vec<Arc<TypeNode>>,
    /// Objects follow after the fields, to which some of the fields refer.
    pub has_references: bool,
}

/// The script of an object.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScriptName {
    pub assembly: String,
    pub namespace: String,
    pub class: String,
}

/// The code of a game.
#[derive(Default)]
pub struct GameCode {
    /// The names and contents of .NET assemblies.
    pub assemblies: Vec<(String, Bytes)>,
    /// Files which look like assemblies that the game loads itself, for example to update its code. They can be encrypted.
    pub loaded: Vec<(String, Bytes)>,
    /// `global-metadata.dat`
    pub metadata: Option<Bytes>,
    /// `libil2cpp.so`, `GameAssembly.dll` and so on
    pub binary: Option<(String, Bytes)>,
}

/// All serialized files of a game. Assets are read when they are needed, from several threads at once.
pub struct Game {
    pub name: String,
    pub version: UnityVersion,
    pub files: Vec<AssetFile>,
    pub code: GameCode,
    /// Files which could not be read, with the reason.
    pub problems: Vec<String>,
    /// How asset bundles were encrypted, with the count of files for each method
    pub encryption: Vec<(String, usize)>,
    /// The bundles which the game loads from servers
    pub remote: Remote,
    /// The data of each file, and whether it is outside of archives such as an APK
    resources: HashMap<String, (Bytes, bool)>,
    script_names: HashMap<AssetId, ScriptName>,
    script_types: Option<Box<dyn ScriptTypes>>,
}

/// A file which was found, with everything that is known without reading its content.
enum Found {
    Serialized {
        path: String,
        bundle: Option<String>,
        content: Box<SerializedFile>,
    },
    Resource {
        name: String,
        data: Bytes,
    },
    Assembly {
        name: String,
        data: Bytes,
    },
    /// A file which the game loads as an assembly itself
    Loaded {
        name: String,
        data: Bytes,
    },
    Metadata(Bytes),
    Binary {
        path: String,
        data: Bytes,
    },
    /// The path of a list of bundles, which has their names, and the list
    BundleList(String, Bytes),
    /// A file which may be encrypted
    Locked(Locked),
    Problem(String),
}

impl Game {
    /// Opens a folder, an archive such as an APK, or single files.
    ///
    /// The version is used if no file contains the version of Unity.
    pub fn open(paths: &[impl AsRef<Path>], version: Option<UnityVersion>, progress: &Progress) -> Result<Game> {
        Self::open_with_keys(paths, version, &Keys::default(), progress)
    }

    /// Opens a game, and uses the keys if files are encrypted.
    pub fn open_with_keys(paths: &[impl AsRef<Path>], version: Option<UnityVersion>, keys: &Keys, progress: &Progress) -> Result<Game> {
        progress.start("Finding files", 0);
        let mut files = Vec::new();
        let mut name = String::new();
        for path in paths {
            let path = path.as_ref();
            if name.is_empty() {
                name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            }
            if path.is_dir() {
                name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                files.extend(list_folder(path)?);
            } else {
                files.push(single_file(path)?);
            }
        }
        let files = open_zips(files, 0)?;
        let files: Vec<_> = group_split_files(files).into_iter().filter(|(path, _)| !is_ignored(path)).collect();

        check_size(files.iter().flat_map(|(_, parts)| parts))?;
        progress.start("Reading files", files.len());
        let is_loose = |file: usize| files[file].1.iter().all(|part| part.disk_path().is_some());
        let found: Vec<(bool, Found)> = files
            .par_iter()
            .enumerate()
            .flat_map_iter(|(file, (path, parts))| {
                let mut found = Vec::new();
                if !progress.is_cancelled() {
                    match load(path, parts) {
                        Ok(data) if data.is_empty() => {}
                        Ok(data) => match examine(path, None, data, &mut found) {
                            Ok(()) if found.is_empty() => found.push(Found::Locked(Locked { file, reason: None })),
                            Ok(()) => {}
                            Err(reason) => found.push(Found::Locked(Locked { file, reason: Some(reason) })),
                        },
                        Err(error) => found.push(Found::Problem(error.within(path).to_string())),
                    }
                }
                progress.advance();
                found.into_iter().map(move |item| (is_loose(file), item))
            })
            .collect();
        progress.check()?;
        let mut game = Game {
            name,
            version: UnityVersion::default(),
            files: Vec::new(),
            code: GameCode::default(),
            problems: Vec::new(),
            encryption: Vec::new(),
            remote: Remote::default(),
            resources: HashMap::new(),
            script_names: HashMap::new(),
            script_types: None,
        };
        let (mut locked, mut lists) = (Vec::new(), Vec::new());
        for (is_loose, item) in found {
            match item {
                Found::Locked(file) => locked.push(file),
                Found::BundleList(path, list) => lists.push((path, list)),
                item => game.add(item, is_loose),
            }
        }
        let known_version = game.newest_version().or(version);
        let opened = encrypted::open(&files, locked, &lists, &game.code, known_version, keys, progress)?;
        let found: Vec<(bool, Found)> = opened
            .bundles
            .into_par_iter()
            .flat_map_iter(|(file, entries)| {
                let mut found = Vec::new();
                examine_entries(&files[file].0, ArchiveKind::FileSystem, entries, &mut found);
                found.into_iter().map(move |item| (is_loose(file), item))
            })
            .collect();
        found.into_iter().for_each(|(is_loose, item)| game.add(item, is_loose));
        game.remove_replaced_bundles();
        game.encryption = opened.methods;
        game.problems.extend(opened.problems);
        if game.files.is_empty() {
            let reason = game.problems.first().map(|p| format!(". The first problem: {p}")).unwrap_or_default();
            return Err(Error::new(format!("there are no Unity files here{reason}")));
        }
        game.link(version.unwrap_or(UnityVersion::new(2022, 3, 0)));
        game.remote = Remote::find(&mut game, &files, &lists);
        Ok(game)
    }

    fn add(&mut self, found: Found, is_loose: bool) {
        match found {
            Found::Serialized { path, bundle, content } => {
                let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
                let objects = content.objects.iter().enumerate().map(|(i, o)| (o.path_id, i as u32)).collect();
                self.files.push(AssetFile { name, path, bundle, content: *content, objects, externals: Vec::new(), is_loose });
            }
            Found::Resource { name, data } => {
                let resource = self.resources.entry(name.to_lowercase()).or_insert_with(|| (data.clone(), is_loose));
                if is_loose && !resource.1 {
                    *resource = (data, true);
                }
            }
            Found::Assembly { name, data } => self.code.assemblies.push((name, data)),
            Found::Loaded { name, data } => self.code.loaded.push((name, data)),
            Found::Metadata(data) => self.code.metadata = Some(data),
            Found::Binary { path, data } => {
                // The code can only be recovered from 64-bit ARM code.
                if self.code.binary.as_ref().is_none_or(|(old, _)| !old.contains("arm64") && path.contains("arm64")) {
                    self.code.binary = Some((path, data));
                }
            }
            Found::Problem(problem) => self.problems.push(problem),
            // Only files outside of bundles can be these, and they are opened before.
            Found::BundleList(..) | Found::Locked(_) => {}
        }
    }

    /// Removes the bundles of an APK for which there is another file outside of it. Games store newer versions of their
    /// bundles there, or copies. Unity cannot load two bundles with the same content either.
    fn remove_replaced_bundles(&mut self) {
        let loose: HashSet<String> =
            self.files.iter().filter(|file| file.is_loose && file.bundle.is_some()).map(|file| file.name.to_lowercase()).collect();
        self.files.retain(|file| file.is_loose || file.bundle.is_none() || !loose.contains(&file.name.to_lowercase()));
    }

    /// The version of Unity according to the files, if one of them has it
    fn newest_version(&self) -> Option<UnityVersion> {
        self.files.iter().map(|f| f.content.version).filter(|v| !v.is_stripped()).max()
    }

    fn link(&mut self, default_version: UnityVersion) {
        self.files.sort_by_cached_key(|f| (f.bundle.clone(), natural_key(&f.path)));
        self.version = self.newest_version().unwrap_or(default_version);
        let mut names = HashMap::new();
        for (index, file) in self.files.iter().enumerate() {
            names.entry(fix_file_name(&file.name)).or_insert(index as u32);
        }
        for file in &mut self.files {
            file.externals = file
                .content
                .externals
                .iter()
                .map(|e| {
                    names
                        .get(&e.name)
                        .or_else(|| names.get(&e.name.replace('_', " ")))
                        .or_else(|| names.get(&e.name.replace(' ', "_")))
                        .copied()
                })
                .collect();
        }
        let scripts: Vec<_> = self
            .assets()
            .filter(|&id| self.class_id(id) == class::MONO_SCRIPT)
            .filter_map(|id| {
                let value = self.read(id).ok()?;
                let assembly = value.str("m_AssemblyName");
                Some((
                    id,
                    ScriptName {
                        assembly: assembly.strip_suffix(".dll").unwrap_or(assembly).to_owned(),
                        namespace: value.str("m_Namespace").to_owned(),
                        class: value.str("m_ClassName").to_owned(),
                    },
                ))
            })
            .collect();
        self.script_names = scripts.into_iter().collect();
    }

    /// Sets what knows the fields of scripts. Without it, only the fields of `MonoBehaviour` can be read.
    pub fn set_script_types(&mut self, types: Box<dyn ScriptTypes>) {
        self.script_types = Some(types);
    }

    /// All objects of the game.
    pub fn assets(&self) -> impl Iterator<Item = AssetId> + '_ {
        self.files
            .iter()
            .enumerate()
            .flat_map(|(file, content)| (0..content.content.objects.len() as u32).map(move |object| AssetId { file: file as u32, object }))
    }

    /// The file with an asset.
    pub fn file(&self, id: AssetId) -> &AssetFile {
        &self.files[id.file as usize]
    }

    /// The number of the class of an asset, see the module `class`.
    pub fn class_id(&self, id: AssetId) -> i32 {
        self.file(id).content.objects[id.object as usize].class_id
    }

    /// The number of an asset in its file, which references use.
    pub fn path_id(&self, id: AssetId) -> i64 {
        self.file(id).content.objects[id.object as usize].path_id
    }

    /// The name of a class. Unknown ones are called `Class` with their number.
    pub fn class_name(&self, class_id: i32) -> Arc<str> {
        TypeDatabase::get().class(class_id, self.version).map_or_else(|| format!("Class{class_id}").into(), |c| c.name.clone())
    }

    /// The version of the file with the object, or that of the game if the file does not have one.
    pub fn version_of(&self, id: AssetId) -> UnityVersion {
        let version = self.file(id).content.version;
        if version.is_stripped() { self.version } else { version }
    }

    /// The data of an object.
    pub fn data(&self, id: AssetId) -> Result<Bytes> {
        let file = &self.file(id).content;
        file.object_data(&file.objects[id.object as usize])
    }

    /// The fields of an asset, from its file or else from the database. Those of scripts are not included.
    pub fn type_tree(&self, id: AssetId) -> Result<Arc<TypeNode>> {
        let file = &self.file(id).content;
        let object = &file.objects[id.object as usize];
        file.type_tree(object, self.version).ok_or_else(|| Error::new(format!("the fields of class {} are not known", object.class_id)))
    }

    /// Reads an object. The fields of a script are missing if they are not known.
    pub fn read(&self, id: AssetId) -> Result<Value> {
        self.read_with_rest(id).map(|(value, _)| value)
    }

    /// Reads an object and returns the number of bytes at the end which do not belong to a known field.
    pub fn read_with_rest(&self, id: AssetId) -> Result<(Value, usize)> {
        let file = &self.file(id).content;
        let object = &file.objects[id.object as usize];
        let tree = self.type_tree(id)?;
        let data = self.data(id)?;
        let has_own_tree = file.object_type(object).is_some_and(|t| t.tree.is_some());
        let result = references::read_asset(&data, &tree, file.big_endian, &references::TypesOfFile(file))?;
        if object.class_id != class::MONO_BEHAVIOUR || has_own_tree || result.1 == 0 {
            return Ok(result);
        }
        let script = self.resolve(id.file, result.0.pointer("m_Script")).and_then(|s| self.script_names.get(&s));
        let types = self.script_types.as_deref();
        let Some((fields, types)) =
            script.zip(types).and_then(|(s, types)| Some((types.fields(&s.assembly, &s.namespace, &s.class)?, types)))
        else {
            return Ok(result);
        };
        let references = fields.has_references.then(references::registry);
        let children = tree.children.iter().cloned().chain(fields.fields).chain(references).collect();
        let complete = Arc::new(TypeNode::new(tree.type_name.clone(), tree.name.clone(), tree.meta, children));
        // If the script does not match the data, the fields of the class itself are still right.
        match references::read_asset(&data, &complete, file.big_endian, types) {
            Ok(complete) if complete.1 < 4 => Ok(complete),
            _ => Ok(result),
        }
    }

    /// Reads the first fields of an object, of which the last one has the given name. This is much faster than reading everything.
    pub fn read_start(&self, id: AssetId, last: &str) -> Result<Value> {
        let tree = self.type_tree(id)?;
        let Some(count) = tree.children.iter().position(|c| &*c.name == last) else {
            return Err(Error::new(format!("the object has no field {last}")));
        };
        let part = Arc::new(TypeNode::new(tree.type_name.clone(), tree.name.clone(), tree.meta, tree.children[..=count].to_vec()));
        Ok(Value::read_asset(&self.data(id)?, &part, self.file(id).content.big_endian)?.0)
    }

    /// A reference which means the same object in every file.
    pub fn absolute(id: AssetId, game: &Game) -> Pointer {
        Pointer { file: -2 - id.file as i32, path: game.path_id(id) }
    }

    /// The object to which a reference in a file points.
    pub fn resolve(&self, file: u32, pointer: Pointer) -> Option<AssetId> {
        if pointer.is_null() {
            return None;
        }
        if pointer.file < -1 {
            let file = pointer.file.wrapping_add(2).unsigned_abs();
            return Some(AssetId { file, object: *self.files.get(file as usize)?.objects.get(&pointer.path)? });
        }
        let target = match usize::try_from(pointer.file).ok()? {
            0 => file,
            index => (*self.files[file as usize].externals.get(index - 1)?)?,
        };
        let object = *self.files[target as usize].objects.get(&pointer.path)?;
        Some(AssetId { file: target, object })
    }

    /// The name of the class which an asset of the type `MonoScript` stands for.
    pub fn script_name(&self, script: AssetId) -> Option<&ScriptName> {
        self.script_names.get(&script)
    }

    /// The stored fields of the class which an asset of the type `MonoScript` stands for.
    pub fn script_fields(&self, script: AssetId) -> Option<ScriptFields> {
        let name = self.script_name(script)?;
        self.script_types.as_deref()?.fields(&name.assembly, &name.namespace, &name.class)
    }

    /// A part of a file with the data of textures, meshes, sounds or videos.
    pub fn resource(&self, path: &str, offset: u64, size: u64) -> Result<Bytes> {
        let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
        let (data, _) = self.resources.get(&name).ok_or_else(|| Error::new(format!("the file {name} with the data is missing")))?;
        let end = offset.checked_add(size).filter(|&end| end <= data.len() as u64);
        match end {
            Some(end) => Ok(data.slice(offset as usize..end as usize)),
            None => Err(Error::new(format!("the data is outside of {name}"))),
        }
    }

    /// The names of the files which other files refer to, but which are missing.
    pub fn missing_files(&self) -> Vec<&str> {
        let missing: HashSet<&str> = self
            .files
            .iter()
            .flat_map(|f| f.content.externals.iter().zip(&f.externals))
            .filter(|(e, target)| target.is_none() && !e.name.is_empty() && !is_engine_file(&e.name))
            .map(|(e, _)| e.name.as_str())
            .collect();
        let mut missing: Vec<_> = missing.into_iter().collect();
        missing.sort_unstable();
        missing
    }
}

impl AssetFile {
    /// The index of the object with a number, or nothing if there is none.
    pub fn object_with_path_id(&self, path_id: i64) -> Option<u32> {
        self.objects.get(&path_id).copied()
    }

    /// The file which another one means with an index, or nothing if the game does not contain it.
    pub fn external(&self, index: usize) -> Option<u32> {
        self.externals.get(index).copied().flatten()
    }

    /// Whether the file belongs to the engine. Its assets exist in every project.
    pub fn is_engine_file(&self) -> bool {
        is_engine_file(&self.name.to_lowercase())
    }

    /// Whether the file is a scene.
    pub fn is_scene(&self) -> bool {
        self.content.objects.iter().any(|o| class::is_scene_settings(o.class_id))
    }
}

fn is_engine_file(name: &str) -> bool {
    matches!(
        name,
        "unity default resources" | "unity_default_resources" | "unity editor resources" | "unity builtin extra" | "unity_builtin_extra"
    )
}

/// Replaces archives in the list by the files in them.
fn open_zips(files: Vec<GameFile>, depth: u32) -> Result<Vec<GameFile>> {
    let mut result = Vec::with_capacity(files.len());
    for file in files {
        let extension = file.name().rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
        if depth < 3 && matches!(extension.as_str(), "apk" | "xapk" | "apks" | "apkm" | "obb" | "ipa" | "zip" | "aab" | "jar" | "vpk") {
            let data = file.load()?;
            if is_zip(&data) {
                result.extend(open_zips(list_zip(&data)?, depth + 1)?);
                continue;
            }
        }
        result.push(file);
    }
    Ok(result)
}

/// Whether a file cannot belong to Unity, so that large files are not read in vain.
fn is_ignored(path: &str) -> bool {
    let extension = path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    matches!(
        extension.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "xml"
            | "dex"
            | "arsc"
            | "java"
            | "kt"
            | "class"
            | "txt"
            | "html"
            | "css"
            | "js"
            | "pdb"
            | "mdb"
            | "exe"
            | "ini"
            | "log"
            | "sf"
            | "rsa"
            | "mf"
            | "nib"
            | "plist"
            | "strings"
            | "kotlin_module"
            | "properties"
            | "cs"
            | "meta"
            | "gz_"
            | "wav"
            | "ogg"
            | "mp3"
    )
}

fn load(path: &str, parts: &[GameFile]) -> Result<Bytes> {
    let name = path.rsplit('/').next().unwrap_or(path);
    // Other native libraries are never needed.
    if (name.ends_with(".so") && name != "libil2cpp.so") || (name.ends_with(".dylib") && name != "GameAssembly.dylib") {
        return Ok(Bytes::new());
    }
    load_parts(parts)
}

fn examine(path: &str, bundle: Option<&str>, data: Bytes, found: &mut Vec<Found>) -> Result<()> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if data.is_empty() {
        return Ok(());
    }
    if let Some(kind) = ArchiveKind::detect(&data) {
        let mut entries = read_archive(kind, &data)?;
        if let [entry] = &mut entries[..]
            && entry.path.is_empty()
        {
            // A compressed file
            let inner = path.strip_suffix(".gz").or_else(|| path.strip_suffix(".br")).unwrap_or(path);
            return examine(inner, bundle, std::mem::take(&mut entry.data), found);
        }
        examine_entries(path, kind, entries, found);
        return Ok(());
    }
    if SerializedFile::is_serialized_file(&data) {
        let content = Box::new(SerializedFile::read(data)?);
        found.push(Found::Serialized { path: path.to_owned(), bundle: bundle.map(str::to_owned), content });
        return Ok(());
    }
    let lower = name.to_lowercase();
    if data.starts_with(YOO_ASSET) && bundle.is_none() {
        found.push(Found::BundleList(path.to_owned(), data));
    } else if data.starts_with(&[0xAF, 0x1B, 0xB1, 0xFA]) {
        found.push(Found::Metadata(data));
    } else if lower == "libil2cpp.so" || lower == "gameassembly.dll" || lower == "gameassembly.dylib" || name == "UnityFramework" {
        found.push(Found::Binary { path: path.to_owned(), data });
    } else if lower.ends_with(".dll") && data.starts_with(b"MZ") && path.to_lowercase().contains("managed/") {
        found.push(Found::Assembly { name: name.to_owned(), data });
    } else if is_loaded_assembly(&path.to_lowercase()) && bundle.is_none() {
        found.push(Found::Loaded { name: name.to_owned(), data });
    } else if lower.ends_with(".ress") || lower.ends_with(".resource") || lower.ends_with(".resources") || bundle.is_some() {
        found.push(Found::Resource { name: name.to_owned(), data });
    }
    Ok(())
}

/// Whether the game itself loads a file as an assembly, according to its path in small letters. Unity copies such files from
/// `StreamingAssets`, which has another name in packages for phones.
fn is_loaded_assembly(path: &str) -> bool {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let has_folder = folder.split('/').any(|part| matches!(part, "streamingassets" | "assets" | "raw"));
    has_folder && !folder.contains("managed") && (name.ends_with(".dll") || name.contains(".dll."))
}

/// Looks at the files of an archive.
fn examine_entries(path: &str, kind: ArchiveKind, entries: Vec<ArchiveEntry>, found: &mut Vec<Found>) {
    let name = path.rsplit('/').next().unwrap_or(path);
    // `data.unity3d` holds the files of the game itself.
    let bundle = if name == "data.unity3d" || kind == ArchiveKind::WebData { None } else { Some(path) };
    for entry in entries {
        let entry_path = if bundle.is_some() { format!("{path}/{}", entry.path) } else { entry.path };
        if let Err(error) = examine(&entry_path, bundle, entry.data, found) {
            found.push(Found::Problem(error.within(&entry_path).to_string()));
        }
    }
}

/// Sorts `level2` before `level10`.
fn natural_key(text: &str) -> Vec<(u64, String)> {
    let mut key = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
        let (word, after) = rest.split_at(digits);
        let end = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
        let (number, next) = after.split_at(end);
        key.push((0, word.to_lowercase()));
        key.push((number.parse().unwrap_or(u64::MAX), String::new()));
        rest = next;
    }
    key
}

/// Opens a file which the user chose, to find out whether it can be opened at all.
pub fn is_supported(path: &Path) -> bool {
    path.is_dir()
        || map_file(path)
            .is_ok_and(|data| is_zip(&data) || ArchiveKind::detect(&data).is_some() || SerializedFile::is_serialized_file(&data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_sorted_by_value() {
        let mut names = vec!["level10", "level2", "sharedassets1.assets", "level1"];
        names.sort_by_key(|n| natural_key(n));
        assert_eq!(names, ["level1", "level2", "level10", "sharedassets1.assets"]);
    }

    #[test]
    fn assemblies_which_a_game_loads_are_recognized() {
        for path in ["game_data/streamingassets/hot/a.dll.bytes", "assets/a.dll", "payload/game.app/data/raw/a.dll.bytes"] {
            assert!(is_loaded_assembly(path), "{path}");
        }
        // The first two are the program itself.
        for path in ["game_data/managed/a.dll", "assets/bin/data/managed/a.dll", "plugins/a.dll", "assets/a.dllx", "a.dll"] {
            assert!(!is_loaded_assembly(path), "{path}");
        }
    }

    #[test]
    fn archives_without_unity_files_are_errors() {
        let folder = std::env::temp_dir().join(format!("rustripper-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("readme.bin"), b"nothing").unwrap();
        let result = Game::open(&[&folder], None, &Progress::default());
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(result.err().unwrap().to_string().contains("no Unity files"));
    }
}
