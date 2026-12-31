//! The files of the Unity project which can be made from a game. Their content is only created when it is needed.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use rayon::prelude::*;
use ripper_io::tpk::TypeDatabase;
use ripper_io::{Bytes, Error, Pointer, Result, Value, bail};

use crate::animation::{NEW_OBJECT, Names, NewObject, build_controller, fill_clip};
use crate::class;
use crate::convert::{add_tangent_modes, convert, set};
use crate::game::{AssetId, Game, ScriptName};
use crate::mesh::{read_mesh, to_obj};
use crate::names::{UniqueNames, fix_file_name, fix_path, without_copy_suffix};
use crate::options::{AudioFormat, ExportOptions, Folders, ImageFormat, LuaFormat, ShaderVariants};
use crate::progress::Progress;
use crate::texture::{Image, atlas_entry, combine, read_sprite, read_texture, streamed_data};
use crate::yaml::{YamlWriter, guid_text};
use crate::{assemblies, audio, settings};

/// The number with which files of a project refer to each other. It is calculated from the place of the asset in the game
/// or from the name of the script, so it does not change between exports.
pub type Guid = [u32; 4];

/// What a file is, which decides how it is shown and written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    Scene,
    Prefab,
    /// One or more objects in the text format of Unity.
    Asset,
    Material,
    Mesh,
    Texture,
    Sprite,
    Audio,
    Video,
    Font,
    Text,
    Shader,
    Script,
    Assembly,
    Settings,
    /// Files which describe the project itself.
    Project,
}

/// A file of the project. It only says where the content comes from.
#[derive(Clone, Debug)]
pub struct ProjectFile {
    pub path: String,
    pub kind: FileKind,
    pub guid: Guid,
    /// The asset which other files mean when they refer to the file.
    pub main: Option<AssetId>,
    /// All objects in the file.
    pub objects: Vec<AssetId>,
    /// The content of files which are not made from objects.
    pub content: Option<Bytes>,
    /// The name of the asset bundle which contained the file.
    pub bundle: Option<String>,
}

/// A file which was created, with its path in the project.
pub struct Output {
    pub path: String,
    pub data: Bytes,
    /// What is missing in the file
    pub problem: Option<String>,
}

impl Output {
    fn new(path: String, data: impl Into<Bytes>) -> Self {
        Self { path, data: data.into(), problem: None }
    }
}

/// Creates the source code of scripts.
pub trait ScriptSources: Send + Sync {
    /// The paths below `Assets` of all source files, and the scripts in them if they are used by assets.
    fn files(&self) -> Vec<ScriptFile>;
    /// The source code of a file.
    fn source(&self, file: &ScriptFile) -> Result<String>;
    /// Other files which the scripts need: the paths below `Assets` and their content.
    fn extra_files(&self) -> Vec<(String, String)>;
    /// The files which are different or new after all others were created, because these need members of other files.
    fn late_files(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The names of all assemblies which the scripts can use
    fn assemblies(&self) -> Vec<String> {
        Vec::new()
    }
    /// The names and versions of the packages which the project uses instead of scripts
    fn packages(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The names of those packages which are on OpenUPM, and of what they need from there
    fn openupm_packages(&self) -> Vec<String> {
        Vec::new()
    }
    /// The GUID of a script which is in a package
    fn package_script(&self, _script: &ScriptName) -> Option<Guid> {
        None
    }
    /// The declarations of the code in packages, with which the scripts can be checked. They are not a part of the project.
    fn package_files(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// A source file and the script which it is named after.
#[derive(Clone, Debug)]
pub struct ScriptFile {
    pub path: String,
    pub assembly: String,
    pub namespace: String,
    pub class: String,
}

/// The project which can be made from a game. The window and the export use the same files.
pub struct Project {
    pub game: Arc<Game>,
    pub files: Vec<ProjectFile>,
    /// The file with an object and the number of the object in it.
    locations: HashMap<AssetId, (u32, i64)>,
    tags: Vec<String>,
    images: Mutex<ImageCache>,
    scripts: Option<Arc<dyn ScriptSources>>,
    script_files: HashMap<u32, ScriptFile>,
    sprites: OnceLock<HashMap<AssetId, Vec<AssetId>>>,
    /// How many textures or sounds differ only in the extensions of their paths.
    similar_paths: OnceLock<HashMap<(FileKind, String), usize>>,
    has_repaired_lua: OnceLock<bool>,
    /// The names which animations refer to.
    names: Names,
    /// What the interfaces of the game have in common
    interface: OnceLock<crate::interface::Settings>,
}

/// The folder for images and models which Unity does not need. It is beside `Assets`, so Unity ignores it.
pub const EXTRA_FOLDER: &str = "Extra";

/// Remembers images, because many sprites are in the same texture.
#[derive(Default)]
struct ImageCache {
    images: HashMap<AssetId, Arc<Image>>,
    order: Vec<AssetId>,
    size: usize,
}

const IMAGE_CACHE_SIZE: usize = 512 << 20;

/// What has to be known about an object to find the file for it.
struct Summary {
    id: AssetId,
    class_id: i32,
    name: String,
    /// The object to which a component belongs.
    game_object: Option<Pointer>,
}

impl Project {
    pub fn new(game: Arc<Game>, scripts: Option<Arc<dyn ScriptSources>>, folders: Folders, progress: &Progress) -> Result<Project> {
        let ids: Vec<AssetId> = game.assets().filter(|&id| !game.file(id).is_engine_file()).collect();
        progress.start("Reading objects", ids.len());
        let summaries: Vec<Summary> = ids
            .par_iter()
            .map(|&id| {
                progress.advance();
                summarize(&game, id)
            })
            .collect();
        progress.check()?;
        progress.start("Arranging files", 0);
        let mut builder = Builder {
            game: &game,
            files: Vec::new(),
            names: UniqueNames::default(),
            paths: find_paths(&game, &summaries, folders),
            used: HashSet::new(),
        };
        builder.add_scripts(scripts.as_deref(), &summaries);
        builder.add_settings(&summaries);
        builder.add_scenes(&summaries);
        builder.add_prefabs(&summaries);
        builder.add_assets(&summaries);
        let mut files = builder.files;
        let assemblies = scripts.as_ref().map(|s| s.assemblies()).unwrap_or_default();
        let packages = scripts.as_ref().map(|s| s.packages()).unwrap_or_default();
        let openupm = scripts.as_ref().map(|s| s.openupm_packages()).unwrap_or_default();
        files.extend(settings::project_files(&game, &files, &assemblies, (&packages, &openupm)));
        let mut locations = HashMap::with_capacity(ids.len());
        for (index, file) in files.iter().enumerate() {
            let mut used = HashSet::new();
            for &object in &file.objects {
                locations.insert(object, (index as u32, object_number(&game, file, object, &mut used)));
            }
        }
        let tags = summaries
            .iter()
            .find(|s| s.class_id == 78)
            .and_then(|s| game.read(s.id).ok())
            .map(|value| value.at("tags").items().iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let mut project = Project {
            game: game.clone(),
            files,
            locations,
            tags,
            images: Mutex::default(),
            scripts,
            script_files: HashMap::new(),
            sprites: OnceLock::new(),
            similar_paths: OnceLock::new(),
            has_repaired_lua: OnceLock::new(),
            names: Names::default(),
            interface: OnceLock::new(),
        };
        project.link_scripts();
        Ok(project)
    }

    /// Finds the script files again which were added first.
    fn link_scripts(&mut self) {
        let Some(scripts) = &self.scripts else { return };
        let mut files: HashMap<String, ScriptFile> = scripts.files().into_iter().map(|f| (format!("Assets/{}", f.path), f)).collect();
        for (index, file) in self.files.iter().enumerate().filter(|(_, f)| f.kind == FileKind::Script) {
            if let Some(script) = files.remove(&file.path) {
                self.script_files.insert(index as u32, script);
            }
        }
    }

    /// The file which contains an object.
    pub fn file_of(&self, id: AssetId) -> Option<usize> {
        self.locations.get(&id).map(|&(file, _)| file as usize)
    }

    /// A decoded texture.
    pub fn texture(&self, id: AssetId) -> Result<Arc<Image>> {
        if let Some(image) = self.images.lock().unwrap().images.get(&id) {
            return Ok(image.clone());
        }
        let image = Arc::new(combine(read_texture(&self.game, id)?));
        let mut cache = self.images.lock().unwrap();
        if cache.images.insert(id, image.clone()).is_none() {
            cache.size += image.pixels.len();
            cache.order.push(id);
            while cache.size > IMAGE_CACHE_SIZE && cache.order.len() > 1 {
                let oldest = cache.order.remove(0);
                if let Some(old) = cache.images.remove(&oldest) {
                    cache.size -= old.pixels.len();
                }
            }
        }
        Ok(image)
    }

    /// The image of a sprite, which is cut out of its texture.
    pub fn sprite(&self, id: AssetId) -> Result<Image> {
        read_sprite(&self.game, id, &|texture| self.texture(texture))
    }

    /// What the interfaces of the game have in common. The first call looks at all scripts.
    pub(crate) fn interface_settings(&self) -> &crate::interface::Settings {
        self.interface.get_or_init(|| crate::interface::Settings::find(&self.game))
    }

    /// The sprites which are cut out of a texture.
    pub fn sprites_of(&self, texture: AssetId) -> &[AssetId] {
        let sprites = self.sprites.get_or_init(|| {
            let sprites: Vec<AssetId> = self.files.iter().filter(|f| f.kind == FileKind::Sprite).filter_map(|f| f.main).collect();
            let textures: Vec<Option<AssetId>> =
                sprites.par_iter().map(|&id| self.game.read(id).ok().and_then(|sprite| sprite_texture(&self.game, id, &sprite))).collect();
            let mut result: HashMap<AssetId, Vec<AssetId>> = HashMap::new();
            for (sprite, texture) in sprites.into_iter().zip(textures) {
                if let Some(texture) = texture {
                    result.entry(texture).or_default().push(sprite);
                }
            }
            result
        });
        sprites.get(&texture).map_or(&[], Vec::as_slice)
    }

    /// The text for a reference in a file of the project.
    fn pointer_text(&self, from: AssetId, file: u32, pointer: Pointer, type_name: &str) -> String {
        if pointer.is_null() {
            return "{fileID: 0}".to_owned();
        }
        if pointer.file == NEW_OBJECT {
            return format!("{{fileID: {}}}", pointer.path);
        }
        let owner = &self.game.files[from.file as usize];
        if let Some(target) = self.game.resolve(from.file, pointer) {
            if let Some(&(target_file, number)) = self.locations.get(&target) {
                if target_file == file {
                    return format!("{{fileID: {number}}}");
                }
                let target = &self.files[target_file as usize];
                let kind =
                    if matches!(target.kind, FileKind::Asset | FileKind::Material | FileKind::Mesh | FileKind::Sprite) { 2 } else { 3 };
                return format!("{{fileID: {number}, guid: {}, type: {kind}}}", guid_text(target.guid));
            }
            if self.game.class_id(target) == class::MONO_SCRIPT
                && let Some(script) = self.game.script_name(target)
            {
                let number = i64::from(assemblies::script_number(&script.namespace, &script.class));
                let in_package = || self.scripts.as_ref().and_then(|s| s.package_script(script));
                let (number, guid) = match assemblies::engine_assembly(&script.assembly, self.game.version) {
                    Some(guid) => (number, guid),
                    None => {
                        let own = || script_guid(&script.assembly, &script.namespace, &script.class);
                        (SCRIPT_NUMBER, in_package().unwrap_or_else(own))
                    }
                };
                return format!("{{fileID: {number}, guid: {}, type: 3}}", guid_text(guid));
            }
            if self.game.file(target).is_engine_file() {
                let guid = if self.game.file(target).name.to_lowercase().contains("builtin") { [0, 0, 0xF, 0] } else { [0, 0, 0xE, 0] };
                return format!("{{fileID: {}, guid: {}, type: 0}}", pointer.path, guid_text(guid));
            }
        } else if let Some(external) =
            usize::try_from(pointer.file).ok().and_then(|f| f.checked_sub(1)).and_then(|f| owner.content.externals.get(f))
        {
            // The resources of the engine are not always part of a game.
            if external.guid != [0; 16] && external.name.starts_with("unity") {
                let guid: Guid = std::array::from_fn(|i| u32::from_le_bytes(std::array::from_fn(|b| external.guid[i * 4 + b])));
                return format!("{{fileID: {}, guid: {}, type: 0}}", pointer.path, guid_text(guid));
            }
        }
        let class_name = type_name.trim_start_matches("PPtr<").trim_end_matches('>').trim_start_matches('$');
        let types = TypeDatabase::get();
        let class_id =
            types.class_ids().find(|&id| types.class(id, self.game.version).is_some_and(|c| &*c.name == class_name)).unwrap_or(0);
        format!("{{fileID: {}, guid: 0000000deadbeef15deadf00d0000000, type: 2}}", main_number(class_id))
    }

    /// The value of an object with the fields which files of the editor have.
    pub fn editor_value(&self, id: AssetId) -> Result<Value> {
        Ok(self.editor_objects(id)?.0)
    }

    /// The value of an object as in [`Self::editor_value`], and the objects which it consists of in the editor.
    fn editor_objects(&self, id: AssetId) -> Result<(Value, Vec<NewObject>)> {
        let mut value = self.game.read(id)?;
        let class_id = self.game.class_id(id);
        inline_streamed_data(&self.game, &mut value);
        let version = self.game.version_of(id);
        let Some(mut tree) = TypeDatabase::get().editor_type(class_id, version) else {
            return Ok((value, Vec::new()));
        };
        if class_id == class::MONO_BEHAVIOUR
            && let Value::Object(node, _) = &value
            && let Some(release) = TypeDatabase::get().release_type(class_id, version)
        {
            // The fields of the script follow those of the class.
            let own = node.children.iter().filter(|c| release.child(&c.name).is_none()).cloned();
            let mut complete = (*tree).clone();
            complete.children.extend(own);
            tree = Arc::new(complete);
        }
        let mut result = convert(&value, &tree);
        if class_id == class::MONO_BEHAVIOUR {
            add_tangent_modes(&mut result);
        }
        self.fill_editor_fields(id, class_id, &value, &mut result);
        let mut objects = Vec::new();
        if class_id == class::ANIMATOR_CONTROLLER {
            objects = build_controller(version, &|bone| self.names.path(&self.game, bone), &value, &mut result);
        }
        Ok((result, objects))
    }

    fn fill_editor_fields(&self, id: AssetId, class_id: i32, value: &Value, result: &mut Value) {
        match class_id {
            class::GAME_OBJECT => {
                let tag = value.int("m_Tag");
                let name = match tag {
                    0 => "Untagged",
                    1 => "Respawn",
                    2 => "Finish",
                    3 => "EditorOnly",
                    5 => "MainCamera",
                    6 => "Player",
                    7 => "GameController",
                    _ => usize::try_from(tag - 20000).ok().and_then(|tag| self.tags.get(tag)).map_or("Untagged", String::as_str),
                };
                set(result, "m_TagString", name);
            }
            class::TRANSFORM | class::RECT_TRANSFORM => {
                let rotation = value.at("m_LocalRotation");
                let rotation = glam::Quat::from_xyzw(rotation.float("x"), rotation.float("y"), rotation.float("z"), rotation.float("w"));
                let (y, x, z) = rotation.normalize().to_euler(glam::EulerRot::YXZ);
                for (axis, angle) in [("x", x), ("y", y), ("z", z)] {
                    // Adding zero turns -0 into 0.
                    set(result, &format!("m_LocalEulerAnglesHint.{axis}"), f64::from(angle.to_degrees() + 0.0));
                }
                if result.get("m_RootOrder").is_some()
                    && let Some(parent) =
                        self.game.resolve(id.file, value.pointer("m_Father")).and_then(|parent| self.game.read(parent).ok())
                {
                    let path = self.game.path_id(id);
                    let order = parent.at("m_Children").items().iter().position(|c| c.as_pointer().is_some_and(|p| p.path == path));
                    set(result, "m_RootOrder", order.unwrap_or(0) as i64);
                }
            }
            class::MESH => set(result, "m_MeshOptimizationFlags", -1),
            class::SPRITE => self.take_sprite_out_of_atlas(id, value, result),
            class::ANIMATION_CLIP => fill_clip(&self.game, &self.names, id, value, result),
            _ => settings::fill_defaults(class_id, value, result, self.game.file(id).content.platform),
        }
    }

    /// Projects have no built atlases, so sprites refer to the textures themselves. Transparent borders are cut off.
    fn take_sprite_out_of_atlas(&self, id: AssetId, value: &Value, result: &mut Value) {
        let atlas = self.game.resolve(id.file, value.pointer("m_SpriteAtlas"));
        let atlas = atlas.and_then(|atlas| Some((atlas, self.game.read(atlas).ok()?)));
        let mut offset = [value.float("m_RD.textureRectOffset.x"), value.float("m_RD.textureRectOffset.y")];
        if let Some((atlas, data)) = atlas.as_ref().and_then(|(id, atlas)| Some((*id, atlas_entry(atlas, value)?))) {
            for name in ["texture", "alphaTexture"] {
                let target = self.game.resolve(atlas.file, data.pointer(name)).map(|target| Game::absolute(target, &self.game));
                set(result, &format!("m_RD.{name}"), target.unwrap_or_default());
            }
            for name in
                ["textureRect.x", "textureRect.y", "textureRect.width", "textureRect.height", "atlasRectOffset.x", "atlasRectOffset.y"]
            {
                set(result, &format!("m_RD.{name}"), f64::from(data.float(name)));
            }
            for name in ["uvTransform.x", "uvTransform.y", "uvTransform.z", "uvTransform.w", "downscaleMultiplier"] {
                set(result, &format!("m_RD.{name}"), f64::from(data.float(name)));
            }
            set(result, "m_RD.settingsRaw", data.int("settingsRaw"));
            offset = [data.float("textureRectOffset.x"), data.float("textureRectOffset.y")];
        }
        set(result, "m_SpriteAtlas", Pointer::default());
        set(result, "m_AtlasTags", Vec::new());
        let placed = PlacedSprite::new(value, result, offset);
        for (index, name) in ["x", "y", "width", "height"].into_iter().enumerate() {
            set(result, &format!("m_Rect.{name}"), f64::from(placed.rect[index]));
        }
        for (index, name) in ["x", "y", "z", "w"].into_iter().enumerate() {
            set(result, &format!("m_Border.{name}"), f64::from(placed.border[index]));
        }
        for (index, name) in ["x", "y"].into_iter().enumerate() {
            set(result, &format!("m_Pivot.{name}"), f64::from(placed.pivot[index]));
            set(result, &format!("m_Offset.{name}"), f64::from((placed.pivot[index] - 0.5) * placed.rect[index + 2]));
            set(result, &format!("m_RD.textureRectOffset.{name}"), 0.0);
        }
    }

    /// The text of a file with objects.
    pub fn yaml(&self, index: usize) -> Result<String> {
        let file = &self.files[index];
        let mut text = String::new();
        // Large scenes have many objects, which do not depend on each other.
        let parts: Vec<String> = file
            .objects
            .par_iter()
            .map(|&id| {
                let class_id = self.game.class_id(id);
                let pointer = |p: Pointer, type_name: &str| self.pointer_text(id, index as u32, p, type_name);
                let mut writer = YamlWriter::new(&pointer);
                writer.text.push('\n');
                let number = self.locations.get(&id).map_or(0, |l| l.1);
                match self.editor_objects(id) {
                    Ok((mut value, objects)) => {
                        if file.main.is_some_and(|main| main != id && self.game.class_id(main) == class::ANIMATOR_CONTROLLER) {
                            // The scripts of states are not shown on their own.
                            set(&mut value, "m_ObjectHideFlags", 1);
                        }
                        writer.document(class_id, number, &self.game.class_name(class_id), &value);
                        for object in objects {
                            writer.document(object.class_id, object.number, &self.game.class_name(object.class_id), &object.value);
                        }
                    }
                    Err(error) if file.objects.len() == 1 => return Err(error),
                    Err(_) => return Ok(String::new()),
                }
                Ok(writer.text[1..].to_owned())
            })
            .collect::<Result<_>>()?;
        text.push_str(crate::yaml::HEADER);
        parts.iter().for_each(|part| text.push_str(part));
        Ok(text)
    }

    /// Scripts which other ones have changed after they were created, and new ones. See [`ScriptSources::late_files`].
    pub fn late_scripts(&self) -> Vec<Output> {
        let files = self.scripts.as_deref().map(ScriptSources::late_files).unwrap_or_default();
        files.into_iter().map(|(path, text)| Output::new(format!("Assets/{path}"), text)).collect()
    }

    /// The declarations of the code in packages, see [`ScriptSources::package_files`].
    pub fn package_files(&self) -> Vec<(String, String)> {
        self.scripts.as_deref().map(ScriptSources::package_files).unwrap_or_default()
    }

    /// The content of a file and the extension if it is only known now.
    pub fn content(&self, index: usize) -> Result<Bytes> {
        let file = &self.files[index];
        if let Some(content) = &file.content {
            return Ok(content.clone());
        }
        if file.kind == FileKind::Script {
            let (Some(scripts), Some(script)) = (&self.scripts, self.script_files.get(&(index as u32))) else {
                bail!("the script is missing")
            };
            return Ok(scripts.source(script)?.into());
        }
        if file.kind == FileKind::Scene {
            return Ok(self.yaml(index)?.into());
        }
        let Some(main) = file.main else { bail!("the file has no content") };
        let text = |text: String| Ok(Bytes::from(text));
        match file.kind {
            FileKind::Texture => Ok(self.texture(main)?.to_png()?.into()),
            FileKind::Audio => Ok(audio::read_audio_clip(&self.game, main)?.data),
            FileKind::Video => read_video(&self.game, main).map(|(_, data)| data),
            FileKind::Font => Ok(self.game.read(main)?.at("m_FontData").as_bytes().cloned().unwrap_or_default()),
            FileKind::Text => Ok(self.text(main, LuaFormat::Source)?.0),
            FileKind::Shader => self.shader(main, ShaderVariants::default()),
            _ => text(self.yaml(index)?),
        }
    }

    /// Creates a file and the file which describes it to Unity.
    fn shader(&self, id: AssetId, variants: ShaderVariants) -> Result<Bytes> {
        Ok(crate::shader::source(&self.game.read(id)?, self.game.version_of(id), variants).into())
    }

    /// The content of a text file, and what is missing in it. Compiled Lua files become source code.
    fn text(&self, id: AssetId, format: LuaFormat) -> Result<(Bytes, Option<String>)> {
        let data = text_bytes(&self.game, id)?;
        if format == LuaFormat::Original || std::str::from_utf8(&data).is_ok_and(is_plain_text) {
            return Ok((data, None));
        }
        if ripper_lua::is_lua_jit(&data) {
            return Ok((data, Some("files for LuaJIT cannot be turned into source code".to_owned())));
        }
        let Some(mut compiled) = ripper_lua::Compiled::open(&data) else { return Ok((data, None)) };
        if !compiled.is_repaired
            && self.has_repaired_lua()
            && let Some(repaired) = ripper_lua::Compiled::open_like(&data, true)
        {
            compiled = repaired;
        }
        if format == LuaFormat::Bytecode {
            return Ok((Bytes::copy_from_slice(&compiled.data), None));
        }
        let source = compiled.source();
        let problem = source.first_error.map(|error| format!("{} functions could not be turned into source code: {error}", source.failed));
        Ok((source.text.into(), problem))
    }

    /// Whether the compiled Lua files of the game have a few changed bytes. Some of the files show it.
    fn has_repaired_lua(&self) -> bool {
        const EXAMPLES: usize = 100;
        *self.has_repaired_lua.get_or_init(|| {
            // Other threads wait for this, so it cannot use them.
            let texts = self.files.iter().filter(|f| f.kind == FileKind::Text).filter_map(|f| f.main);
            let examples = texts.filter_map(|id| Some(ripper_lua::Compiled::open(&text_bytes(&self.game, id).ok()?)?.is_repaired));
            let examples: Vec<bool> = examples.take(EXAMPLES).collect();
            examples.iter().filter(|&&is_repaired| is_repaired).count() * 2 > examples.len()
        })
    }

    pub fn render(&self, index: usize, options: &ExportOptions) -> Result<Vec<Output>> {
        let file = &self.files[index];
        let mut problem = None;
        let (path, data) = match (file.kind, file.main) {
            (FileKind::Texture, Some(id)) if options.images != ImageFormat::Png => {
                let (extension, data) = self.texture(id)?.encode(options.images)?;
                (self.path_with_extension(index, extension), data.into())
            }
            (FileKind::Audio, Some(id)) if options.audio == AudioFormat::Wav => {
                let sound = audio::to_wave(audio::read_audio_clip(&self.game, id)?)?;
                (self.path_with_extension(index, sound.extension), sound.data)
            }
            (FileKind::Shader, Some(id)) => (file.path.clone(), self.shader(id, options.shaders)?),
            (FileKind::Text, Some(id)) => {
                let data;
                (data, problem) = self.text(id, options.lua)?;
                (file.path.clone(), data)
            }
            _ => (file.path.clone(), self.content(index)?),
        };
        let mut result = Vec::with_capacity(2);
        if options.has_meta_files && path.starts_with("Assets/") {
            result.push(Output::new(format!("{path}.meta"), self.meta(index)));
        }
        result.insert(0, Output { path, data, problem });
        Ok(result)
    }

    /// The path of a file which is written in another format. Two sounds can have the same name if their formats differ, so
    /// they need the old extension too.
    fn path_with_extension(&self, index: usize, extension: &str) -> String {
        let split = |path: &str| path.rsplit_once('.').map_or((path.to_owned(), String::new()), |(s, e)| (s.to_owned(), e.to_owned()));
        let similar = self.similar_paths.get_or_init(|| {
            let mut counts = HashMap::new();
            for file in self.files.iter().filter(|f| matches!(f.kind, FileKind::Texture | FileKind::Audio)) {
                *counts.entry((file.kind, split(&file.path).0.to_lowercase())).or_default() += 1;
            }
            counts
        });
        let file = &self.files[index];
        let (stem, old) = split(&file.path);
        let is_unique = similar.get(&(file.kind, stem.to_lowercase())).is_none_or(|&count| count < 2);
        if is_unique || old == extension { format!("{stem}.{extension}") } else { format!("{}.{extension}", file.path) }
    }

    /// The image of a sprite or the model of a mesh for other programs, if they are wanted.
    pub fn extra_output(&self, index: usize, options: &ExportOptions) -> Option<Result<Output>> {
        let file = &self.files[index];
        let id = file.main?;
        let (extension, data) = match file.kind {
            FileKind::Sprite if options.has_sprite_images => ("png", self.sprite(id).and_then(|image| image.to_png())),
            FileKind::Mesh if options.has_mesh_models => ("obj", read_mesh(&self.game, id).map(|mesh| to_obj(&mesh).into_bytes())),
            _ => return None,
        };
        let stem = file.path.rsplit_once('.').map_or(file.path.as_str(), |(stem, _)| stem);
        Some(data.map(|data| Output::new(format!("{EXTRA_FOLDER}/{stem}.{extension}"), data)))
    }

    /// The `.meta` file, which has the GUID and the settings for the import.
    pub fn meta(&self, index: usize) -> String {
        let file = &self.files[index];
        let mut text = format!("fileFormatVersion: 2\nguid: {}\n", guid_text(file.guid));
        let extension = file.path.rsplit_once('.').map_or("", |(_, e)| e);
        let class_id = match file.kind {
            FileKind::Scene => 1030,
            FileKind::Prefab => 468431735,
            FileKind::Asset | FileKind::Material | FileKind::Mesh | FileKind::Sprite | FileKind::Settings => 1034,
            FileKind::Texture => 1006,
            FileKind::Audio => 1020,
            FileKind::Video => 1127,
            FileKind::Font => 1042,
            FileKind::Text => 1031,
            FileKind::Shader => 1007,
            FileKind::Script => 1035,
            FileKind::Assembly => 1050,
            FileKind::Project if extension == "asmdef" => 1766753193,
            FileKind::Project => 1030,
        };
        let types = TypeDatabase::get();
        let version = self.game.version;
        // Prefabs and assemblies had another importer in old versions.
        let class_id = if types.editor_type(class_id, version).is_some() { class_id } else { 1034 };
        let (Some(class), Some(tree)) = (types.class(class_id, version), types.editor_type(class_id, version)) else {
            return text;
        };
        let mut tree = (*tree).clone();
        const SKIPPED: [&str; 8] = [
            "m_ObjectHideFlags",
            "m_ExtensionPtr",
            "m_PrefabParentObject",
            "m_CorrespondingSourceObject",
            "m_PrefabInternal",
            "m_PrefabAsset",
            "m_PrefabInstance",
            "m_Name",
        ];
        let has_names = tree.children.iter().any(|c| &*c.name == "m_FontNames");
        tree.children
            .retain(|c| !SKIPPED.contains(&&*c.name) && !c.name.ends_with("sedFileIDs") && !(has_names && &*c.name == "m_FontName"));
        if class_id == 1006 {
            settings::group_fields(&mut tree);
        }
        let mut importer = Value::default_of(&Arc::new(tree));
        let main = file.main.and_then(|id| Some((id, self.game.read(id).ok()?)));
        settings::fill_importer(class_id, main.as_ref().map(|(id, value)| (self.game.class_id(*id), value)), &mut importer);
        if let Some((id, texture)) = main.as_ref().filter(|_| file.kind == FileKind::Texture) {
            let sprites = self.sprites_of(*id);
            if let Some(sprite) = sprites.first().and_then(|&sprite| self.editor_value(sprite).ok()) {
                settings::fill_sprite_importer(texture, &sprite, sprites.len(), &mut importer);
            }
        }
        if let Some(main) = file.main.and_then(|id| self.locations.get(&id)) {
            set(&mut importer, "m_MainObjectFileID", main.1);
            set(&mut importer, "mainObjectFileID", main.1);
        }
        if let Some(bundle) = &file.bundle {
            set(&mut importer, "m_AssetBundleName", bundle.as_str());
            set(&mut importer, "assetBundleName", bundle.as_str());
        }
        let pointer = |_: Pointer, _: &str| "{fileID: 0}".to_owned();
        let mut writer = YamlWriter::new(&pointer);
        writer.text = text;
        writer.text.push_str(&class.name);
        writer.text.push_str(":\n");
        writer.fields(&importer, 2);
        text = writer.text;
        // Files of the importers have names without prefix.
        text.lines().map(|line| importer_line(line) + "\n").collect()
    }
}

/// The names of fields are written without `m_` and with a small first letter.
fn importer_line(line: &str) -> String {
    let start = line.len() - line.trim_start_matches([' ', '-']).len();
    match line[start..].strip_prefix("m_") {
        Some(rest) => {
            let mut chars = rest.chars();
            let first = chars.next().map(|c| c.to_ascii_lowercase()).into_iter().collect::<String>();
            format!("{}{first}{}", &line[..start], chars.as_str())
        }
        None => line.to_owned(),
    }
}

/// Puts data from other files into the value, as projects have no such files.
fn inline_streamed_data(game: &Game, value: &mut Value) {
    if value.int("m_StreamData.size") == 0 {
        return;
    }
    let field = if value.path("m_VertexData.m_DataSize").is_some() { "m_VertexData.m_DataSize" } else { "image data" };
    let Ok(data) = streamed_data(game, value, field) else {
        return;
    };
    let target = field.split('.').try_fold(&mut *value, |value, name| value.get_mut(name));
    if let Some(target) = target {
        *target = Value::Bytes(data);
        set(value, "m_StreamData.offset", 0);
        set(value, "m_StreamData.size", 0);
        set(value, "m_StreamData.path", "");
    }
}

/// The place of a sprite in its texture without transparent borders.
pub struct PlacedSprite {
    pub rect: [f32; 4],
    pub pivot: [f32; 2],
    pub border: [f32; 4],
}

impl PlacedSprite {
    /// The original has the full size, and the result has the place in the texture.
    fn new(original: &Value, result: &Value, offset: [f32; 2]) -> Self {
        let rect = ["x", "y", "width", "height"].map(|name| result.float(&format!("m_RD.textureRect.{name}")));
        let full = ["width", "height"].map(|name| original.float(&format!("m_Rect.{name}")));
        let border = ["x", "y", "z", "w"].map(|name| original.float(&format!("m_Border.{name}")));
        let pivot = std::array::from_fn(|i| {
            let axis = ["x", "y"][i];
            // Old versions only have the distance from the center.
            let position = match original.get("m_Pivot") {
                Some(pivot) => pivot.float(axis) * full[i],
                None => full[i] / 2.0 + original.float(&format!("m_Offset.{axis}")),
            };
            if rect[i + 2] == 0.0 { 0.5 } else { (position - offset[i]) / rect[i + 2] }
        });
        let cut = [offset[0], offset[1], full[0] - rect[2] - offset[0], full[1] - rect[3] - offset[1]];
        let border = std::array::from_fn(|i| if border[i] == 0.0 { 0.0 } else { border[i] - cut[i] });
        Self { rect, pivot, border }
    }
}

pub(crate) fn sprite_texture(game: &Game, id: AssetId, sprite: &Value) -> Option<AssetId> {
    game.resolve(id.file, sprite.pointer("m_RD.texture")).or_else(|| {
        let atlas = game.resolve(id.file, sprite.pointer("m_SpriteAtlas"))?;
        let value = game.read(atlas).ok()?;
        let data = atlas_entry(&value, sprite)?;
        game.resolve(atlas.file, data.pointer("texture"))
    })
}

/// The number which the main object of a file has.
pub fn main_number(class_id: i32) -> i64 {
    if class_id > 21474 { class_id.into() } else { i64::from(class_id) * 100_000 }
}

const SCRIPT_NUMBER: i64 = 11_500_000;

fn object_number(game: &Game, file: &ProjectFile, object: AssetId, used: &mut HashSet<i64>) -> i64 {
    let class_id = game.class_id(object);
    let number = match file.kind {
        FileKind::Scene => game.path_id(object),
        FileKind::Settings => 1,
        FileKind::Prefab => {
            let random =
                hash(&game.file(object).path, game.path_id(object))[0..2].iter().fold(0u64, |all, &part| all << 32 | u64::from(part));
            i64::from(class_id.min(9000)) * 1_000_000_000_000_000 + (random % 1_000_000_000_000_000) as i64
        }
        // Every bundle has its own object for a script.
        FileKind::Script => return SCRIPT_NUMBER,
        _ => main_number(class_id),
    };
    let mut result = number;
    while !used.insert(result) {
        result += 1;
    }
    result
}

fn script_guid(assembly: &str, namespace: &str, class: &str) -> Guid {
    hash(&format!("{assembly}/{namespace}.{class}"), 115)
}

/// Numbers which are always the same for an object, but different for others.
pub fn hash(text: &str, number: i64) -> Guid {
    let mut result = [0; 4];
    for (index, part) in result.chunks_exact_mut(2).enumerate() {
        let mut state = 0xCBF2_9CE4_8422_2325u64 ^ (index as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for byte in text.bytes().chain(number.to_le_bytes()) {
            state = (state ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
        }
        // Mixes the bits, because the ends of the text would have little influence otherwise.
        state = (state ^ state >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        state = (state ^ state >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        state ^= state >> 31;
        part.copy_from_slice(&[state as u32, (state >> 32) as u32]);
    }
    result
}

fn summarize(game: &Game, id: AssetId) -> Summary {
    let class_id = game.class_id(id);
    let mut result = Summary { id, class_id, name: String::new(), game_object: None };
    let Ok(tree) = game.type_tree(id) else {
        return result;
    };
    if class_id == class::SHADER {
        if let Ok(value) = game.read(id) {
            result.name = shader_name(&value);
        }
        return result;
    }
    let last = if tree.child("m_Name").is_some() { "m_Name" } else { "m_GameObject" };
    if let Ok(value) = game.read_start(id, last) {
        result.name = value.str("m_Name").to_owned();
        result.game_object = value.get("m_GameObject").and_then(Value::as_pointer);
    }
    result
}

/// The name of a shader as it is written in its source code, such as `Mobile/Diffuse`.
pub fn shader_name(value: &Value) -> String {
    let name = value.str("m_ParsedForm.m_Name");
    if !name.is_empty() {
        return name.to_owned();
    }
    // Before Unity 5.5, shaders were stored as text.
    let script = value
        .path("m_Script")
        .and_then(|s| s.as_str().map(str::to_owned).or_else(|| s.as_bytes().map(|b| String::from_utf8_lossy(b).into_owned())))
        .unwrap_or_default();
    let name = script.split_once("Shader \"").and_then(|(_, rest)| rest.split_once('"')).map(|(name, _)| name.to_owned());
    name.unwrap_or_else(|| value.str("m_Name").to_owned())
}

/// The path which an asset had in the original project, if the game still has it.
struct OriginalPath {
    path: String,
    bundle: Option<String>,
}

fn find_paths(game: &Game, summaries: &[Summary], folders: Folders) -> HashMap<AssetId, OriginalPath> {
    let mut result: HashMap<AssetId, OriginalPath> = HashMap::new();
    let mut add = |id: AssetId, path: String, bundle: Option<String>| {
        // Resources are listed twice if they are in nested folders with the name `Resources`.
        if result.get(&id).is_none_or(|old| old.path.len() < path.len()) {
            result.insert(id, OriginalPath { path, bundle });
        }
    };
    for summary in summaries {
        match summary.class_id {
            class::RESOURCE_MANAGER => {
                let Ok(value) = game.read(summary.id) else {
                    continue;
                };
                for (path, asset) in value.at("m_Container").entries() {
                    let asset = asset.as_pointer().and_then(|p| game.resolve(summary.id.file, p));
                    if let (Some(path), Some(asset)) = (path.as_str(), asset) {
                        add(asset, format!("Assets/Resources/{path}"), None);
                    }
                }
            }
            class::ASSET_BUNDLE if folders == Folders::Original => {
                let Ok(value) = game.read(summary.id) else {
                    continue;
                };
                let name = [value.str("m_AssetBundleName"), value.str("m_Name")].into_iter().find(|n| !n.is_empty()).unwrap_or_default();
                let name = name.strip_suffix(".bundle").unwrap_or(name).to_owned();
                for (path, info) in value.at("m_Container").entries() {
                    let pointer = info.pointer("asset");
                    let (Some(path), Some(asset)) = (path.as_str(), game.resolve(summary.id.file, pointer)) else {
                        continue;
                    };
                    if pointer.file == 0 && path.contains('/') {
                        add(asset, with_assets_folder(path), Some(name.clone()));
                    }
                }
            }
            _ => {}
        }
    }
    result
}

/// The paths of resources have no extension, but the names of text files often look like it. `a.lua` was `a.lua.txt`.
fn is_lua_resource(file: &str) -> bool {
    file.to_lowercase().ends_with(".lua")
}

/// The name of a file without its extension, and the extension. The paths of resources do not have one, so a dot in them
/// belongs to the name. They have small letters only, but the name of the asset has the right ones.
fn original_name(file: &str, name: &str, has_extension: bool) -> (String, Option<String>) {
    let (stem, extension) = file.rsplit_once('.').filter(|_| has_extension).map_or((file, None), |(s, e)| (s, Some(e.to_owned())));
    (if name.eq_ignore_ascii_case(stem) { name } else { stem }.to_owned(), extension)
}

fn with_assets_folder(path: &str) -> String {
    let path = path.trim_start_matches('/');
    match path.get(..7) {
        Some(start) if start.eq_ignore_ascii_case("assets/") => format!("Assets/{}", &path[7..]),
        _ => format!("Assets/{path}"),
    }
}

struct Builder<'a> {
    game: &'a Game,
    files: Vec<ProjectFile>,
    names: UniqueNames,
    paths: HashMap<AssetId, OriginalPath>,
    /// Objects which already are in a file.
    used: HashSet<AssetId>,
}

impl Builder<'_> {
    /// Adds a file. The folder and the name can come from the original project.
    fn add(&mut self, kind: FileKind, main: AssetId, objects: Vec<AssetId>, name: &str, extension: &str) {
        let class_name = self.game.class_name(self.game.class_id(main));
        let name = without_copy_suffix(name);
        let name = if name.is_empty() { &class_name } else { name };
        let original = self.paths.get(&main);
        let (folder, stem, original_extension) = match original {
            Some(original) => {
                let path = fix_path(&original.path);
                let (folder, file) = path.rsplit_once('/').unwrap_or(("Assets", &path));
                let has_extension = original.bundle.is_some() || (kind == FileKind::Text && !is_lua_resource(file));
                let (stem, extension) = original_name(file, &fix_file_name(name), has_extension);
                (folder.to_owned(), stem, extension)
            }
            None => (format!("Assets/{class_name}"), fix_file_name(name.rsplit_once('/').map_or(name, |_| name)), None),
        };
        let extension = if kind == FileKind::Text {
            original_extension.filter(|e| !is_dangerous(e)).unwrap_or_else(|| extension.to_owned())
        } else {
            extension.to_owned()
        };
        let bundle = original.and_then(|o| o.bundle.clone());
        let path = self.names.add(&folder, &stem, &extension);
        let guid = hash(&self.game.file(main).path, self.game.path_id(main));
        self.used.extend(objects.iter().copied());
        self.files.push(ProjectFile { path, kind, guid, main: Some(main), objects, content: None, bundle });
    }

    fn add_scripts(&mut self, scripts: Option<&dyn ScriptSources>, summaries: &[Summary]) {
        let mut assets: HashMap<(String, String, String), Vec<AssetId>> = HashMap::new();
        for summary in summaries.iter().filter(|s| s.class_id == class::MONO_SCRIPT) {
            self.used.insert(summary.id);
            if let Some(name) = self.game.script_name(summary.id) {
                assets.entry((name.assembly.clone(), name.namespace.clone(), name.class.clone())).or_default().push(summary.id);
            }
        }
        for script in scripts.map(ScriptSources::files).unwrap_or_default() {
            let objects = assets.remove(&(script.assembly.clone(), script.namespace.clone(), script.class.clone())).unwrap_or_default();
            let path = format!("Assets/{}", script.path);
            let guid = script_guid(&script.assembly, &script.namespace, &script.class);
            let main = objects.first().copied();
            self.files.push(ProjectFile { path, kind: FileKind::Script, guid, main, objects, content: None, bundle: None });
        }
        for (path, content) in scripts.map(ScriptSources::extra_files).unwrap_or_default() {
            let path = format!("Assets/{path}");
            let guid = hash(&path, 0);
            let content = Some(content.into());
            self.files.push(ProjectFile { path, kind: FileKind::Project, guid, main: None, objects: Vec::new(), content, bundle: None });
        }
    }

    fn add_settings(&mut self, summaries: &[Summary]) {
        for summary in summaries {
            let Some((_, name)) = class::MANAGERS.iter().find(|(id, _)| *id == summary.class_id) else {
                continue;
            };
            let path = format!("ProjectSettings/{name}.asset");
            if self.used.insert(summary.id) && !self.files.iter().any(|f| f.path == path) {
                let guid = hash(&path, 0);
                self.files.push(ProjectFile {
                    path,
                    kind: FileKind::Settings,
                    guid,
                    main: Some(summary.id),
                    objects: vec![summary.id],
                    content: None,
                    bundle: None,
                });
            }
        }
    }

    fn add_scenes(&mut self, summaries: &[Summary]) {
        let paths = settings::scene_paths(self.game);
        for (index, file) in self.game.files.iter().enumerate().filter(|(_, f)| f.is_scene()) {
            let index = index as u32;
            let mut objects: Vec<&Summary> = Vec::new();
            let start = summaries.partition_point(|s| s.id.file < index);
            for summary in summaries[start..].iter().take_while(|s| s.id.file == index) {
                let is_part = summary.class_id == class::GAME_OBJECT
                    || class::is_scene_settings(summary.class_id)
                    || summary.game_object.is_some_and(|p| !p.is_null());
                if is_part && !self.used.contains(&summary.id) {
                    objects.push(summary);
                }
            }
            objects.sort_by_key(|s| if class::is_scene_settings(s.class_id) { s.class_id } else { i32::MAX });
            let path = paths.get(&index).cloned().unwrap_or_else(|| format!("Assets/Scenes/{}.unity", file.name));
            let path = fix_path(&path);
            let (folder, name) = path.rsplit_once('/').unwrap_or(("Assets", &path));
            let path = self.names.add(folder, name.strip_suffix(".unity").unwrap_or(name), "unity");
            let objects: Vec<AssetId> = objects.into_iter().map(|s| s.id).collect();
            self.used.extend(objects.iter().copied());
            self.files.push(ProjectFile {
                guid: hash(&file.path, 0),
                path,
                kind: FileKind::Scene,
                main: None,
                objects,
                content: None,
                bundle: file.bundle.clone(),
            });
        }
    }

    /// Every object without a parent outside of scenes becomes a prefab together with all its descendants.
    fn add_prefabs(&mut self, summaries: &[Summary]) {
        let game = self.game;
        let hierarchy: Vec<(AssetId, Vec<Pointer>)> = summaries
            .par_iter()
            .filter(|s| s.class_id == class::GAME_OBJECT && !self.used.contains(&s.id))
            .filter_map(|s| {
                let value = game.read(s.id).ok()?;
                // The numbers of the classes come first in old versions.
                let component = |c: &Value| c.path("component").or_else(|| c.path("second")).unwrap_or(c).as_pointer();
                Some((s.id, value.at("m_Component").items().iter().filter_map(component).collect()))
            })
            .collect();
        let components: HashMap<AssetId, Vec<AssetId>> =
            hierarchy.into_iter().map(|(id, list)| (id, list.into_iter().filter_map(|p| game.resolve(id.file, p)).collect())).collect();
        let names: HashMap<AssetId, &str> =
            summaries.iter().filter(|s| s.class_id == class::GAME_OBJECT).map(|s| (s.id, s.name.as_str())).collect();
        let transforms: HashMap<AssetId, Value> = components
            .par_iter()
            .filter_map(|(&object, list)| {
                let transform = list.iter().find(|&&c| matches!(game.class_id(c), class::TRANSFORM | class::RECT_TRANSFORM))?;
                Some((object, game.read(*transform).ok()?))
            })
            .collect();
        let owner = |transform: Pointer, file: u32| {
            game.resolve(file, transform)
                .and_then(|t| Some((t, game.read_start(t, "m_GameObject").ok()?.pointer("m_GameObject"))))
                .and_then(|(t, p)| game.resolve(t.file, p))
        };
        for object in summaries.iter().filter(|s| s.class_id == class::GAME_OBJECT && components.contains_key(&s.id)).map(|s| s.id) {
            let is_root = transforms.get(&object).is_none_or(|t| game.resolve(object.file, t.pointer("m_Father")).is_none());
            if !is_root || self.used.contains(&object) {
                continue;
            }
            let mut objects = Vec::new();
            let mut waiting = vec![object];
            let mut seen = HashSet::from([object]);
            while let Some(current) = waiting.pop() {
                objects.push(current);
                objects.extend(components.get(&current).into_iter().flatten().copied().filter(|c| seen.insert(*c)));
                if let Some(transform) = transforms.get(&current) {
                    let children = transform
                        .at("m_Children")
                        .items()
                        .iter()
                        .rev()
                        .filter_map(Value::as_pointer)
                        .filter_map(|p| owner(p, current.file));
                    waiting.extend(children.filter(|c| seen.insert(*c)));
                }
            }
            // Objects come before their components.
            objects.sort_by_key(|&id| game.class_id(id) != class::GAME_OBJECT);
            let name = names.get(&object).copied().unwrap_or_default();
            self.add(FileKind::Prefab, object, objects, name, "prefab");
        }
    }

    fn add_assets(&mut self, summaries: &[Summary]) {
        // The material and texture of a font are parts of its file.
        let by_id: HashMap<AssetId, &Summary> = summaries.iter().map(|s| (s.id, s)).collect();
        for font in summaries.iter().filter(|s| s.class_id == class::FONT) {
            let Ok(value) = self.game.read(font.id) else {
                continue;
            };
            let mut objects = vec![font.id];
            for field in ["m_DefaultMaterial", "m_Texture"] {
                let part = self.game.resolve(font.id.file, value.pointer(field));
                objects.extend(part.filter(|p| by_id.contains_key(p) && !self.used.contains(p) && !objects.contains(p)));
            }
            let data = value.at("m_FontData").as_bytes().cloned().unwrap_or_default();
            let (kind, extension) = match data.get(..4) {
                None => (FileKind::Asset, "fontsettings"),
                Some(b"OTTO") => (FileKind::Font, "otf"),
                Some(_) => (FileKind::Font, "ttf"),
            };
            self.add(kind, font.id, objects, &font.name, extension);
        }
        // So are the scripts of the states of a controller.
        for controller in summaries.iter().filter(|s| s.class_id == class::ANIMATOR_CONTROLLER) {
            let Ok(value) = self.game.read(controller.id) else {
                continue;
            };
            let mut objects = vec![controller.id];
            for script in value.at("m_StateMachineBehaviours").items() {
                let script = script.as_pointer().and_then(|script| self.game.resolve(controller.id.file, script));
                objects.extend(script.filter(|s| by_id.contains_key(s) && !self.used.contains(s) && !objects.contains(s)));
            }
            self.add(FileKind::Asset, controller.id, objects, &controller.name, "controller");
        }
        let remaining: Vec<&Summary> = summaries.iter().filter(|s| !self.used.contains(&s.id) && !class::is_internal(s.class_id)).collect();
        // Finding out the format of some files needs their content.
        let formats: Vec<(FileKind, String)> = remaining.par_iter().map(|s| self.format(s)).collect();
        for (summary, (kind, extension)) in remaining.into_iter().zip(formats) {
            self.add(kind, summary.id, vec![summary.id], &summary.name, &extension);
        }
    }

    fn format(&self, summary: &Summary) -> (FileKind, String) {
        let (kind, extension) = match summary.class_id {
            class::TEXTURE_2D | class::CUBEMAP | class::TEXTURE_2D_ARRAY | class::CUBEMAP_ARRAY | class::TEXTURE_3D => {
                (FileKind::Texture, "png")
            }
            class::SPRITE => (FileKind::Sprite, "asset"),
            class::MESH => (FileKind::Mesh, "asset"),
            class::MATERIAL => (FileKind::Material, "mat"),
            class::SHADER => (FileKind::Shader, "shader"),
            class::AUDIO_CLIP => match audio::read_audio_clip(self.game, summary.id) {
                Ok(sound) => (FileKind::Audio, sound.extension),
                Err(_) => (FileKind::Asset, "audioclip"),
            },
            class::VIDEO_CLIP | class::VIDEO_CLIP_OLD | class::MOVIE_TEXTURE => match read_video(self.game, summary.id) {
                Ok((extension, _)) => return (FileKind::Video, extension),
                Err(_) => (FileKind::Asset, "asset"),
            },
            class::TEXT_ASSET => (FileKind::Text, text_bytes(self.game, summary.id).map_or("bytes", |data| text_extension(&data))),
            class::ANIMATION_CLIP => (FileKind::Asset, "anim"),
            class::ANIMATOR_CONTROLLER => (FileKind::Asset, "controller"),
            class::ANIMATOR_OVERRIDE_CONTROLLER => (FileKind::Asset, "overrideController"),
            class::AUDIO_MIXER_CONTROLLER => (FileKind::Asset, "mixer"),
            class::AVATAR_MASK => (FileKind::Asset, "mask"),
            class::SHADER_VARIANT_COLLECTION => (FileKind::Asset, "shadervariants"),
            class::FLARE => (FileKind::Asset, "flare"),
            class::LIGHTING_SETTINGS => (FileKind::Asset, "lighting"),
            class::LIGHTMAP_PARAMETERS => (FileKind::Asset, "giparams"),
            class::PHYSICS_MATERIAL => (FileKind::Asset, "physicMaterial"),
            class::PHYSICS_MATERIAL_2D => (FileKind::Asset, "physicsMaterial2D"),
            class::RENDER_TEXTURE => (FileKind::Asset, "renderTexture"),
            class::TERRAIN_LAYER => (FileKind::Asset, "terrainlayer"),
            class::WEB_CAM_TEXTURE => (FileKind::Asset, "webCamTexture"),
            _ => (FileKind::Asset, "asset"),
        };
        (kind, extension.to_owned())
    }
}

fn is_dangerous(extension: &str) -> bool {
    matches!(extension.to_lowercase().as_str(), "cs" | "dll" | "exe" | "bat" | "cmd" | "ps1" | "vbs" | "js" | "msi" | "scr" | "com")
}

fn text_bytes(game: &Game, id: AssetId) -> Result<Bytes> {
    text_asset(game, id).map(|(_, text)| text)
}

/// The name and the content of a text file
pub fn text_asset(game: &Game, id: AssetId) -> Result<(Bytes, Bytes)> {
    // The text can contain bytes which are not valid text, so it is read directly.
    let data = game.data(id)?;
    let mut reader = ripper_io::Reader::new(&data, game.file(id).content.big_endian);
    if game.version_of(id) < ripper_io::UnityVersion::new(2, 0, 0) {
        return Err(Error::new("texts of this version are not supported"));
    }
    let mut next = || -> Result<Bytes> {
        let size = reader.count(1)?;
        let start = reader.position();
        reader.bytes(size)?;
        reader.align(4)?;
        Ok(data.slice(start..start + size))
    };
    Ok((next()?, next()?))
}

fn is_plain_text(text: &str) -> bool {
    text.chars().all(|c| !c.is_control() || c.is_whitespace())
}

fn text_extension(data: &[u8]) -> &'static str {
    let Ok(text) = std::str::from_utf8(data) else {
        return if ripper_lua::Compiled::open(data).is_some() { "txt" } else { "bytes" };
    };
    let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
    if trimmed.starts_with(['{', '[']) && serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        "json"
    } else if is_plain_text(text) || ripper_lua::Compiled::open(data).is_some() {
        "txt"
    } else {
        "bytes"
    }
}

/// The original extension and the data of a video.
pub fn read_video(game: &Game, id: AssetId) -> Result<(String, Bytes)> {
    let value = game.read(id)?;
    if let Some(data) = value.get("m_MovieData").and_then(Value::as_bytes) {
        return Ok(("ogv".to_owned(), data.clone()));
    }
    let resource = value.at("m_ExternalResources");
    let data = game.resource(resource.str("m_Source"), resource.int("m_Offset") as u64, resource.int("m_Size") as u64)?;
    if data.is_empty() {
        bail!("the video has no data");
    }
    let extension =
        value.str("m_OriginalPath").rsplit_once('.').map(|(_, e)| e.to_lowercase()).filter(|e| e.len() <= 4 && !is_dangerous(e));
    Ok((extension.unwrap_or_else(|| if data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) { "webm" } else { "mp4" }.to_owned()), data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_differ() {
        let hashes: HashSet<Guid> = (0..1000).flat_map(|i| [hash("a", i), hash("b", i)]).collect();
        assert_eq!(hashes.len(), 2000);
        assert_eq!(hash("a", 1), hash("a", 1));
        assert!(hashes.iter().all(|h| h[0] != h[2]));
    }

    #[test]
    fn names_of_importers_have_no_prefix() {
        assert_eq!(importer_line("  - m_SerializedVersion: 2"), "  - serializedVersion: 2");
        assert_eq!(importer_line("  userData:"), "  userData:");
    }

    #[test]
    fn dots_in_the_names_of_resources_stay() {
        let name = |file, name, has_extension| original_name(file, name, has_extension);
        assert_eq!(name("bomb_v2.0.0_sound", "Bomb_v2.0.0_Sound", false), ("Bomb_v2.0.0_Sound".to_owned(), None));
        assert_eq!(name("bomb_v2.0.wav", "Bomb_v2.0", true), ("Bomb_v2.0".to_owned(), Some("wav".to_owned())));
        assert_eq!(name("icon", "other", true), ("icon".to_owned(), None));
        assert!(is_lua_resource("Main.Lua") && !is_lua_resource("main.lua.txt") && !is_lua_resource("lua"));
        assert_eq!(name("main.lua", "Main.lua", false), ("Main.lua".to_owned(), None));
    }

    #[test]
    fn extensions_of_texts_follow_from_the_content() {
        assert_eq!(text_extension(b"{\"a\": 1}"), "json");
        assert_eq!(text_extension(b"{a}\n"), "txt");
        assert_eq!(text_extension(&[0, 1, 2]), "bytes");
        // Compiled Lua files become source code.
        assert_eq!(text_extension(include_bytes!("../../ripper-lua/tests/data/5.4.luac")), "txt");
    }
}
