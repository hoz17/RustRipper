//! Prints how many objects of each class a game has.

use std::collections::BTreeMap;

use ripper_core::{Game, Progress};

fn main() -> ripper_io::Result<()> {
    let paths: Vec<_> = std::env::args().skip(1).collect();
    let game = Game::open(&paths, None, &Progress::default())?;
    let mut classes: BTreeMap<i32, usize> = BTreeMap::new();
    game.assets().for_each(|id| *classes.entry(game.class_id(id)).or_default() += 1);
    for (class, count) in classes {
        println!("{count:7} {class:9} {}", game.class_name(class));
    }
    Ok(())
}
