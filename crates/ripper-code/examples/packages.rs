//! Shows which packages a project of a game would use.
//! `packages <game> [folder of the editor]`

use std::path::Path;
use std::time::Instant;

use ripper_code::load::GameSource;
use ripper_core::{Game, Progress};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let progress = Progress::default();
    let game = Game::open(&[&arguments[0]], None, &progress).expect("game");
    let mut source = GameSource::read(&game, &progress).expect("code");
    let start = Instant::now();
    let packages = source.find_packages(&game, arguments.get(1).map(Path::new), true);
    println!("found in {:?}", start.elapsed());
    for (name, version) in &packages.used {
        println!("used      {name} {version}");
    }
    for (name, reason) in &packages.rejected {
        println!("not used  {name}: {reason}");
    }
    for assembly in source.code.assemblies.iter().filter(|a| !a.is_engine || packages.has_assembly(&a.name)) {
        println!("{:9} {}", if packages.has_assembly(&assembly.name) { "package" } else { "project" }, assembly.name);
    }
}
