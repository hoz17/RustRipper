//! Opens a game and prints what is in it.

use std::collections::BTreeMap;

use rayon::prelude::*;
use ripper_core::{Game, Progress};

fn main() -> ripper_io::Result<()> {
    let paths: Vec<_> = std::env::args().skip(1).collect();
    let start = std::time::Instant::now();
    let game = Game::open(&paths, None, &Progress::default())?;
    println!("{} {}: {} files in {:?}", game.name, game.version, game.files.len(), start.elapsed());
    println!(
        "{} assemblies, metadata: {}, binary: {:?}",
        game.code.assemblies.len(),
        game.code.metadata.is_some(),
        game.code.binary.as_ref().map(|b| &b.0)
    );
    println!("missing: {:?}", game.missing_files());
    game.problems.iter().take(10).for_each(|p| println!("problem: {p}"));
    let ids: Vec<_> = game.assets().collect();
    let results: Vec<_> = ids.par_iter().map(|&id| (game.class_id(id), game.read_with_rest(id))).collect();
    let mut classes: BTreeMap<i32, (usize, usize, usize, String)> = BTreeMap::new();
    for (class, result) in results {
        let entry = classes.entry(class).or_default();
        entry.0 += 1;
        match result {
            Ok((_, 0)) => entry.1 += 1,
            Ok((_, rest)) => (entry.2, entry.3) = (entry.2 + 1, format!("{rest} bytes left")),
            Err(error) => entry.3 = error.to_string(),
        }
    }
    for (id, (count, complete, partial, message)) in classes {
        if count != complete || std::env::var("ALL").is_ok() {
            println!("{id:>10} {:<28} {count:>6} complete {complete:>6} with rest {partial:>6}  {message}", game.class_name(id));
        }
    }
    println!("{} objects, {:?}", ids.len(), start.elapsed());
    Ok(())
}
