//! Prints the values of objects: a game, a class number or 0, a part of the name, and optionally the path of a field.

use ripper_core::{Game, Progress};
use ripper_io::Value;

fn print(value: &Value, name: &str, level: usize) {
    let indent = "  ".repeat(level);
    match value {
        Value::Object(node, values) => {
            println!("{indent}{name}: {}", node.type_name);
            node.children.iter().zip(values).for_each(|(child, value)| print(value, &child.name, level + 1));
        }
        Value::Array(_, items) => {
            println!("{indent}{name}: {} items", items.len());
            items.iter().take(20).for_each(|item| print(item, "-", level + 1));
        }
        Value::Map(_, entries) => {
            println!("{indent}{name}: {} entries", entries.len());
            for (key, value) in entries.iter().take(20) {
                print(key, "key", level + 1);
                print(value, "value", level + 1);
            }
        }
        Value::Bytes(data) => println!("{indent}{name}: {} bytes {:02x?}", data.len(), &data[..data.len().min(16)]),
        other => println!("{indent}{name}: {other:?}"),
    }
}

fn main() -> ripper_io::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let game = Game::open(&arguments[..1], None, &Progress::default())?;
    let class: i32 = arguments[1].parse().unwrap();
    let mut shown = 0;
    for id in game.assets().filter(|&id| class == 0 || game.class_id(id) == class) {
        let Ok((value, rest)) = game.read_with_rest(id) else {
            continue;
        };
        if shown < 3
            && ([value.str("m_Name"), value.str("m_ParsedForm.m_Name")].iter().any(|n| n.contains(&arguments[2]))
                || game.path_id(id).to_string() == arguments[2])
        {
            println!("=== {} {} {} {rest}", game.file(id).path, game.path_id(id), game.class_name(game.class_id(id)));
            print(arguments.get(3).map_or(&value, |path| value.at(path)), "value", 0);
            shown += 1;
        }
    }
    Ok(())
}
