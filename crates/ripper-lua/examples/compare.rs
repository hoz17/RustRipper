//! Compares compiled files function by function: `compare <folder> <folder with other files>`. It is used to check that the source
//! code of the decompiler gives the same instructions again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{env, fs};

use ripper_lua::chunk::{self, Function};
use ripper_lua::op::{Op, Operand};

fn files(folder: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() { files(&path, out) } else { out.push(path) }
    }
}

/// The instructions with the values of constants instead of their numbers, which depend on the order of the source
fn listing(function: &Function) -> Vec<String> {
    let constant = |index: u32| format!("{:?}", function.constants.get(index as usize));
    let show = |operand: &Operand| if let Operand::Constant(index) = operand { constant(*index) } else { format!("{operand:?}") };
    function
        .code
        .iter()
        .map(|op| match op {
            Op::Load { to, value } => format!("load {to} {}", show(value)),
            Op::GetGlobal { to, name } => format!("global {to} {}", constant(*name)),
            Op::SetGlobal { name, from } => format!("set global {} {from}", constant(*name)),
            Op::GetUpTable { to, table, key } => format!("up {to} {table} {}", show(key)),
            Op::SetUpTable { table, key, value } => format!("set up {table} {} {}", show(key), show(value)),
            Op::GetTable { to, table, key } => format!("get {to} {table} {}", show(key)),
            Op::SetTable { table, key, value } => format!("set {table} {} {}", show(key), show(value)),
            Op::Method { to, object, name } => format!("method {to} {object} {}", show(name)),
            Op::Binary { to, operator, left, right } => format!("{operator:?} {to} {} {}", show(left), show(right)),
            Op::Compare { operator, left, right, when } => format!("{operator:?} {} {} {when}", show(left), show(right)),
            Op::NewTable { to, .. } => format!("table {to}"),
            // The register does not matter without values.
            Op::Return { count: Some(0), .. } => "return".to_owned(),
            other => format!("{other:?}"),
        })
        .collect()
}

fn compare(a: &Function, b: &Function, place: &str, counts: &mut [usize; 2], shown: &mut usize) {
    counts[0] += 1;
    let (x, y) = (listing(a), listing(b));
    if x == y && a.functions.len() == b.functions.len() {
        counts[1] += 1;
    } else if *shown > 0 {
        *shown -= 1;
        let at = x.iter().zip(&y).take_while(|(x, y)| x == y).count();
        println!("== {place}, line {} ({} and {} instructions), at {at}", a.first_line, x.len(), y.len());
        for i in at.saturating_sub(2)..at + 5 {
            println!("  {i:5} {:60} | {}", x.get(i).map_or("", String::as_str), y.get(i).map_or("", String::as_str));
        }
    }
    for (i, (a, b)) in a.functions.iter().zip(&b.functions).enumerate() {
        compare(a, b, &format!("{place}/{i}"), counts, shown);
    }
}

fn main() {
    let arguments: Vec<PathBuf> = env::args_os().skip(1).map(PathBuf::from).collect();
    let [first, second, ..] = arguments.as_slice() else { panic!("two folders are needed") };
    let mut shown = arguments.get(2).and_then(|n| n.to_str()?.parse().ok()).unwrap_or(5);
    let mut list = Vec::new();
    files(first, &mut list);
    let mut counts = [0; 2];
    let mut missing = BTreeMap::new();
    for path in &list {
        let name = path.strip_prefix(first).expect("the file is in the folder");
        let read = |path: &Path| fs::read(path).map_err(|e| e.to_string()).and_then(|d| chunk::read(&d).map_err(|e| e.to_string()));
        match (read(path), read(&second.join(name))) {
            (Ok(a), Ok(b)) => compare(&a.main, &b.main, &name.display().to_string(), &mut counts, &mut shown),
            (Err(error), _) | (_, Err(error)) => *missing.entry(error).or_insert(0) += 1,
        }
    }
    println!("{} files, {} of {} functions have the same instructions, not compared: {missing:?}", list.len(), counts[1], counts[0]);
}
