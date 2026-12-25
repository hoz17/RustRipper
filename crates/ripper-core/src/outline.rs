//! Lists the objects of a prefab or a scene with their children and components.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use rayon::prelude::*;
use ripper_io::Value;

use crate::class;
use crate::game::{AssetId, Game};

/// A text with one line for every object. Lines are used to show which objects belong together.
pub fn outline(game: &Game, objects: &[AssetId]) -> String {
    let values: Vec<(AssetId, i32, Value)> = objects
        .par_iter()
        .map(|&id| (id, game.class_id(id)))
        .filter(|(_, c)| matches!(*c, class::GAME_OBJECT | class::TRANSFORM | class::RECT_TRANSFORM))
        .filter_map(|(id, class_id)| Some((id, class_id, game.read(id).ok()?)))
        .collect();
    let mut transforms = HashMap::new();
    let mut names = HashMap::new();
    for (id, class_id, value) in &values {
        if *class_id == class::GAME_OBJECT {
            let hidden = if value.int("m_IsActive") == 0 { " (inactive)" } else { "" };
            let mut line = format!("{}{hidden}", value.str("m_Name"));
            let components: Vec<String> = value
                .at("m_Component")
                .items()
                .iter()
                .filter_map(|c| c.path("component").or_else(|| c.path("second")).unwrap_or(c).as_pointer())
                .filter_map(|pointer| game.resolve(id.file, pointer))
                .filter(|&component| game.class_id(component) != class::TRANSFORM)
                .map(|component| component_name(game, component))
                .collect();
            if !components.is_empty() {
                let _ = write!(line, "   [{}]", components.join(", "));
            }
            names.insert(*id, line);
        } else {
            transforms.insert(*id, value);
        }
    }
    let order: HashMap<AssetId, usize> = objects.iter().enumerate().map(|(index, &id)| (id, index)).collect();
    let mut roots: Vec<AssetId> =
        transforms.iter().filter(|(id, value)| game.resolve(id.file, value.pointer("m_Father")).is_none()).map(|(&id, _)| id).collect();
    roots.sort_by_key(|id| order.get(id));
    let mut text = String::new();
    let mut seen = HashSet::new();
    let mut waiting: Vec<(AssetId, String, bool, bool)> = roots.into_iter().rev().map(|id| (id, String::new(), true, true)).collect();
    while let Some((id, prefix, is_last, is_root)) = waiting.pop() {
        let Some(value) = transforms.get(&id).filter(|_| seen.insert(id)) else { continue };
        let name = game.resolve(id.file, value.pointer("m_GameObject")).and_then(|object| names.get(&object));
        let branch = match (is_root, is_last) {
            (true, _) => "",
            (_, true) => "└─ ",
            _ => "├─ ",
        };
        let _ = writeln!(text, "{prefix}{branch}{}", name.map_or("?", String::as_str));
        let children: Vec<AssetId> =
            value.at("m_Children").items().iter().filter_map(|c| c.as_pointer().and_then(|p| game.resolve(id.file, p))).collect();
        let below = match (is_root, is_last) {
            (true, _) => String::new(),
            (_, true) => format!("{prefix}   "),
            _ => format!("{prefix}│  "),
        };
        let count = children.len();
        waiting.extend(children.into_iter().enumerate().rev().map(|(index, child)| (child, below.clone(), index + 1 == count, false)));
    }
    text
}

/// The name of the class of a component, or of its script.
pub fn component_name(game: &Game, id: AssetId) -> String {
    let class_id = game.class_id(id);
    if class_id == class::MONO_BEHAVIOUR {
        let script = game.read_start(id, "m_Script").ok().and_then(|value| game.resolve(id.file, value.pointer("m_Script")));
        if let Some(name) = script.and_then(|script| game.script_name(script)) {
            return name.class.clone();
        }
    }
    game.class_name(class_id).to_string()
}
