//! Turns compiled Lua files into source code: `decompile <folder with compiled files> <folder for source code>`

use std::path::{Path, PathBuf};
use std::{env, fs};

fn files(folder: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() { files(&path, out) } else { out.push(path) }
    }
}

fn main() {
    let arguments: Vec<PathBuf> = env::args_os().skip(1).map(PathBuf::from).collect();
    let [source, target] = arguments.as_slice() else { panic!("two folders are needed") };
    let mut list = Vec::new();
    files(source, &mut list);
    let (mut failed, mut bad) = (0, 0);
    for path in &list {
        let data = fs::read(path).expect("the file can be read");
        let out = target.join(path.strip_prefix(source).expect("the file is in the folder"));
        fs::create_dir_all(out.parent().expect("there is a folder")).expect("the folder can be created");
        match ripper_lua::Compiled::open(&data).map(|c| c.source()) {
            Some(result) => {
                if result.failed > 0 {
                    failed += result.failed;
                    println!("{}: {} functions, {}", path.display(), result.failed, result.first_error.unwrap_or_default());
                }
                fs::write(out, result.text).expect("the file can be written");
            }
            None => {
                bad += 1;
                println!("{}: not read", path.display());
            }
        }
    }
    println!("{} files, {bad} not read, {failed} functions failed", list.len());
}
