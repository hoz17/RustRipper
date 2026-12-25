//! Prints the fields of a class in games or in the editor: a version, a class number, and `release` or `editor`.

use ripper_core::io::UnityVersion;
use ripper_core::io::tpk::TypeDatabase;

fn main() {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let version: UnityVersion = arguments[0].parse().unwrap();
    let class = arguments[1].parse().unwrap();
    let types = TypeDatabase::get();
    let tree = if arguments[2] == "editor" { types.editor_type(class, version) } else { types.release_type(class, version) };
    println!("{}", tree.map_or_else(|| "missing".to_owned(), |tree| tree.dump()));
}
