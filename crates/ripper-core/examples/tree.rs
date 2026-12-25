//! Prints the first field with a type in the database.
use ripper_core::io::{UnityVersion, tpk::TypeDatabase, types::TypeNode};
use std::sync::Arc;
fn find(node: &Arc<TypeNode>, name: &str) -> Option<Arc<TypeNode>> {
    if &*node.type_name == name {
        return Some(node.clone());
    }
    node.children.iter().find_map(|c| find(c, name))
}
fn main() {
    let version = UnityVersion::new(6000, 3, 16);
    let db = TypeDatabase::get();
    for name in std::env::args().skip(1) {
        if let Ok(id) = name.parse() {
            println!("{}", db.release_type(id, version).unwrap().dump());
            continue;
        }
        let mut ids: Vec<i32> = db.class_ids().collect();
        ids.sort();
        let found = ids.iter().find_map(|&id| db.release_type(id, version).and_then(|t| find(&t, &name)).map(|t| (id, t)));
        match found {
            Some((id, t)) => println!("{name} in {id}:\n{}", t.dump()),
            None => println!("{name}: nothing"),
        }
    }
}
