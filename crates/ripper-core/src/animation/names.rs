//! Finds the names which belong to the checksums in animations.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use ripper_io::tpk::TypeDatabase;
use ripper_io::types::{TypeKind, TypeNode};
use ripper_io::{UnityVersion, Value};

use crate::class;
use crate::game::{AssetId, Game};

/// The checksum which Unity uses for names.
pub fn checksum(text: &str) -> u32 {
    crc32fast::hash(text.as_bytes())
}

/// A name with a given checksum, for names which cannot be found. Animations work with it, because Unity only compares the checksums.
pub fn name_with_checksum(prefix: &str, wanted: u32) -> String {
    // Turning a bit of a text around always changes the same bits of the checksum. So the bits which have to be turned around are the
    // solution of a system of linear equations. These four bits turn an `a` into other letters.
    const LETTERS: usize = 10;
    const BITS: [u8; 4] = [2, 4, 8, 32];
    let start = format!("{prefix}0x{wanted:X}_");
    let mut text = start.into_bytes();
    let first = text.len();
    text.extend([b'a'; LETTERS]);
    let original = crc32fast::hash(&text);
    // For each bit of the checksum, a set of changes which has it as its highest one.
    let mut solved: [Option<(u32, u64)>; 32] = [None; 32];
    let reduce = |mut effect: u32, mut changes: u64, solved: &[Option<(u32, u64)>; 32]| {
        for bit in (0..32).rev().filter(|&bit| solved[bit].is_some()) {
            if effect >> bit & 1 == 1 {
                let (other, used) = solved[bit].unwrap_or_default();
                (effect, changes) = (effect ^ other, changes ^ used);
            }
        }
        (effect, changes)
    };
    for change in 0..LETTERS * BITS.len() {
        let (place, bit) = (first + change / BITS.len(), BITS[change % BITS.len()]);
        text[place] ^= bit;
        let (effect, changes) = reduce(crc32fast::hash(&text) ^ original, 1 << change, &solved);
        text[place] ^= bit;
        if effect != 0 {
            solved[31 - effect.leading_zeros() as usize] = Some((effect, changes));
        }
    }
    let (_, changes) = reduce(original ^ wanted, 0, &solved);
    for change in (0..LETTERS * BITS.len()).filter(|change| changes >> change & 1 == 1) {
        text[first + change / BITS.len()] ^= BITS[change % BITS.len()];
    }
    String::from_utf8(text).unwrap_or_default()
}

type Checksums = HashMap<u32, Arc<str>>;

/// The names of a game which can occur in animations, by their checksums.
#[derive(Default)]
pub struct Names {
    /// The paths of objects below those with animations.
    paths: OnceLock<Checksums>,
    /// The paths from all objects to all objects below them. They are only needed if animations are started by scripts.
    all_paths: OnceLock<Checksums>,
    shapes: OnceLock<Checksums>,
    /// The properties of materials. Only 28 bits of their checksums are used.
    properties: OnceLock<Checksums>,
    classes: Mutex<HashMap<i32, Arc<Checksums>>>,
    /// The fields of all engine classes. They are needed for classes from which others are derived, such as `Renderer`.
    all_fields: OnceLock<Checksums>,
    scripts: Mutex<HashMap<AssetId, Arc<Checksums>>>,
}

impl Names {
    /// The path of an object, relative to the one with the animation.
    pub fn path(&self, game: &Game, hash: u32) -> Arc<str> {
        if hash == 0 {
            return "".into();
        }
        let find = || {
            let known = self.paths.get_or_init(|| animated_paths(game));
            known.get(&hash).or_else(|| self.all_paths.get_or_init(|| all_paths(game)).get(&hash)).cloned()
        };
        find().unwrap_or_else(|| name_with_checksum("path_", hash).into())
    }

    /// The path of a field of an engine class.
    pub fn field(&self, game: &Game, class_id: i32, hash: u32) -> Option<Arc<str>> {
        let mut classes = self.classes.lock().unwrap_or_else(|e| e.into_inner());
        let fields = classes.entry(class_id).or_insert_with(|| Arc::new(class_fields([class_id].into_iter(), game.version)));
        if let Some(name) = fields.get(&hash) {
            return Some(name.clone());
        }
        let all = self.all_fields.get_or_init(|| class_fields(TypeDatabase::get().class_ids(), game.version));
        all.get(&hash).cloned()
    }

    /// The path of a field of a script.
    pub fn script_field(&self, game: &Game, script: Option<AssetId>, hash: u32) -> Option<Arc<str>> {
        let script = script?;
        let mut scripts = self.scripts.lock().unwrap_or_else(|e| e.into_inner());
        let fields = scripts.entry(script).or_insert_with(|| {
            let mut result = Checksums::new();
            if let Some(fields) = game.script_fields(script) {
                add_fields(&fields.fields, "", 0, &mut result);
            }
            Arc::new(result)
        });
        fields.get(&hash).cloned()
    }

    /// The name of a blend shape of a mesh.
    pub fn blend_shape(&self, game: &Game, hash: u32) -> Option<Arc<str>> {
        let shapes = self.shapes.get_or_init(|| {
            let meshes = game.assets().filter(|&id| game.class_id(id) == class::MESH);
            let mut result = Checksums::new();
            for mesh in meshes.filter_map(|id| game.read_start(id, "m_Shapes").ok()) {
                for name in mesh.at("m_Shapes.channels").items().iter().map(|channel| channel.str("name")) {
                    result.insert(checksum(name), name.into());
                }
            }
            result
        });
        shapes.get(&hash).cloned()
    }

    /// The name of a property of a material. The highest four bits of the checksum have another meaning.
    pub fn material_property(&self, game: &Game, hash: u32) -> Option<Arc<str>> {
        const BITS: u32 = 0x0FFF_FFFF;
        let properties = self.properties.get_or_init(|| {
            let materials = game.assets().filter(|&id| game.class_id(id) == class::MATERIAL);
            let mut result = Checksums::new();
            for material in materials.filter_map(|id| game.read(id).ok()) {
                let Some(Value::Object(node, sheets)) = material.get("m_SavedProperties") else {
                    continue;
                };
                for (sheet, values) in node.children.iter().zip(sheets) {
                    let keys = values.entries().iter().map(|(key, _)| key.as_str().unwrap_or_else(|| key.str("name")));
                    for name in keys {
                        if &*sheet.name == "m_TexEnvs" {
                            for name in ["_ST", "_HDR", "_TexelSize"].map(|end| format!("{name}{end}")) {
                                result.insert(checksum(&name) & BITS, name.into());
                            }
                        }
                        result.insert(checksum(name) & BITS, name.into());
                    }
                }
            }
            result
        });
        properties.get(&(hash & BITS)).cloned()
    }
}

/// The fields of engine classes in games and in the editor.
fn class_fields(classes: impl Iterator<Item = i32>, version: UnityVersion) -> Checksums {
    let types = TypeDatabase::get();
    let mut result = Checksums::new();
    for class_id in classes {
        for tree in [types.release_type(class_id, version), types.editor_type(class_id, version)].into_iter().flatten() {
            add_fields(&tree.children, "", 0, &mut result);
        }
    }
    result
}

/// Adds the paths of all fields which can change in an animation.
fn add_fields(fields: &[Arc<TypeNode>], parent: &str, depth: usize, result: &mut Checksums) {
    for field in fields {
        let path = format!("{parent}{}", field.name);
        match field.kind {
            TypeKind::Object if !field.is_pointer() => {
                if depth < 8 {
                    add_fields(&field.children, &format!("{path}."), depth + 1, result);
                }
            }
            TypeKind::Array | TypeKind::Map | TypeKind::String | TypeKind::Typeless => {}
            _ => {
                result.entry(checksum(&path)).or_insert_with(|| path.into());
            }
        }
    }
}

/// The name of an object and the objects below it.
type Node = (Arc<str>, Vec<AssetId>);

/// The object of a component.
fn object_of(game: &Game, component: AssetId) -> Option<AssetId> {
    let start = game.read_start(component, "m_GameObject").ok()?;
    game.resolve(component.file, start.pointer("m_GameObject"))
}

fn read_node(game: &Game, transform: AssetId) -> Option<Node> {
    let value = game.read(transform).ok()?;
    let object = game.read(game.resolve(transform.file, value.pointer("m_GameObject"))?).ok()?;
    let children = value.at("m_Children").items().iter().filter_map(|child| game.resolve(transform.file, child.as_pointer()?)).collect();
    Some((object.str("m_Name").into(), children))
}

fn is_transform(game: &Game, id: AssetId) -> bool {
    matches!(game.class_id(id), class::TRANSFORM | class::RECT_TRANSFORM)
}

/// Adds the paths of all objects below one. Only the names of the objects are part of the paths, not that of the first one.
fn add_paths(game: &Game, root: AssetId, nodes: &mut HashMap<AssetId, Option<Node>>, result: &mut Checksums) {
    let mut open = vec![(root, String::new(), 0)];
    while let Some((id, path, depth)) = open.pop() {
        let Some((_, children)) = nodes.entry(id).or_insert_with(|| read_node(game, id)).clone() else {
            continue;
        };
        for child in children {
            let Some((name, _)) = nodes.entry(child).or_insert_with(|| read_node(game, child)) else {
                continue;
            };
            let path = if path.is_empty() { name.to_string() } else { format!("{path}/{name}") };
            result.entry(checksum(&path)).or_insert_with(|| path.as_str().into());
            if depth < 200 {
                open.push((child, path, depth + 1));
            }
        }
    }
}

fn animated_paths(game: &Game) -> Checksums {
    let mut result = Checksums::new();
    let mut nodes = HashMap::new();
    let mut roots = HashSet::new();
    for id in game.assets() {
        match game.class_id(id) {
            class::AVATAR => {
                let Ok(avatar) = game.read(id) else {
                    continue;
                };
                for (hash, path) in avatar.at("m_TOS").entries() {
                    if let (Some(hash), Some(path)) = (hash.as_i64(), path.as_str()) {
                        result.insert(hash as u32, path.into());
                    }
                }
            }
            class::ANIMATOR | class::ANIMATION => {
                let transform = object_of(game, id).and_then(|object| {
                    let value = game.read(object).ok()?;
                    let components = value.at("m_Component").items().iter();
                    components
                        .filter_map(|c| c.path("component").or_else(|| c.path("second")).unwrap_or(c).as_pointer())
                        .filter_map(|pointer| game.resolve(object.file, pointer))
                        .find(|&component| is_transform(game, component))
                });
                if let Some(transform) = transform.filter(|&transform| roots.insert(transform)) {
                    add_paths(game, transform, &mut nodes, &mut result);
                }
            }
            _ => {}
        }
    }
    result
}

fn all_paths(game: &Game) -> Checksums {
    let mut result = Checksums::new();
    let mut nodes = HashMap::new();
    for id in game.assets().filter(|&id| is_transform(game, id)) {
        add_paths(game, id, &mut nodes, &mut result);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_any_checksum_can_be_made() {
        for wanted in [0, 1, 0x8000_0000, 0xFFFF_FFFF, 0x45EC_BD03, 1_929_272_546] {
            let name = name_with_checksum("path_", wanted);
            assert_eq!(checksum(&name), wanted, "{name}");
            assert!(name.starts_with("path_0x") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "{name}");
        }
    }

    #[test]
    fn fields_of_engine_classes_are_known() {
        let fields = class_fields([212].into_iter(), UnityVersion::new(2022, 3, 10));
        assert_eq!(fields.get(&checksum("m_Color.r")).map(|name| &**name), Some("m_Color.r"));
        assert!(fields.contains_key(&checksum("m_Sprite")));
    }
}
