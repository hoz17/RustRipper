//! Counts the scripts of a game whose fields can be read completely.

use std::collections::BTreeMap;
use std::time::Instant;

use ripper_code::GameSource;
use ripper_core::{Game, Progress, class};

fn main() {
    let mut arguments = std::env::args().skip(1);
    let mut game = Game::open(&[arguments.next().expect("the path of a game")], None, &Progress::default()).unwrap();
    let start = Instant::now();
    let source = GameSource::read(&game, &Progress::default()).unwrap();
    println!("{} types in {:?}", source.code.types.len(), start.elapsed());
    source.connect(&mut game);
    let start = Instant::now();
    let mut results: BTreeMap<String, [usize; 3]> = BTreeMap::new();
    let mut total = [0; 3];
    for id in game.assets().filter(|&id| game.class_id(id) == class::MONO_BEHAVIOUR) {
        let (value, rest) = game.read_with_rest(id).unwrap();
        let script = game.resolve(id.file, value.pointer("m_Script")).and_then(|s| game.script_name(s));
        let name = script.map_or_else(|| "?".to_owned(), |s| format!("{} {}.{}", s.assembly, s.namespace, s.class));
        let entry = results.entry(name).or_default();
        let index = if rest >= 4 { 1 } else { 0 };
        entry[index] += 1;
        total[index] += 1;
        entry[2] = entry[2].max(rest);
    }
    println!("{} complete, {} with missing fields, {:?}", total[0], total[1], start.elapsed());
    for (name, counts) in results.iter().filter(|(_, c)| c[1] > 0).take(40) {
        println!("{name}: {counts:?}");
    }
}
