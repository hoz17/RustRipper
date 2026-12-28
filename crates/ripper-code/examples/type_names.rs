//! Lists the public types of assemblies, for `data/type_names.txt`.
//! `type_names <file or folder>…` prints a line with a namespace and the names in it for each namespace.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ripper_code::dotnet::DotNet;
use ripper_code::model::type_flags;

fn main() {
    let mut files = Vec::new();
    for path in std::env::args().skip(1).map(PathBuf::from) {
        let list = if path.is_dir() { path.read_dir().unwrap().map(|f| f.unwrap().path()).collect() } else { vec![path] };
        for path in list.into_iter().filter(|p| p.extension().is_some_and(|e| e == "dll")) {
            files.push((path.display().to_string(), std::fs::read(path).unwrap().into()));
        }
    }
    let code = DotNet::read(&files).to_code();
    let mut names: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for definition in code.types.iter().filter(|t| t.declaring.is_none() && t.flags & type_flags::VISIBILITY == type_flags::PUBLIC) {
        names.entry(&definition.namespace).or_default().insert(&definition.name);
    }
    for (namespace, names) in names {
        println!("{namespace}: {}", names.into_iter().collect::<Vec<_>>().join(" "));
    }
}
