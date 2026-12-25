//! Converts all sounds of a game and writes them into a folder.

use std::collections::BTreeMap;

use rayon::prelude::*;
use ripper_core::{Game, Progress, audio, class};

fn main() -> ripper_io::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let game = Game::open(&arguments[..1], None, &Progress::default())?;
    let start = std::time::Instant::now();
    let ids: Vec<_> = game.assets().filter(|&id| game.class_id(id) == class::AUDIO_CLIP).collect();
    let results: Vec<_> = ids
        .par_iter()
        .map(|&id| match audio::read_audio_clip(&game, id) {
            Ok(sound) => {
                let clip = game.read(id).unwrap();
                std::fs::write(
                    format!(
                        "{}/{}_{}.{}",
                        arguments[1],
                        clip.str("m_Name").replace(['/', ':', '"', '?', '*'], "_"),
                        game.path_id(id),
                        sound.extension
                    ),
                    &sound.data,
                )
                .unwrap();
                println!(
                    "{}_{}\t{}\t{}\t{}",
                    clip.str("m_Name"),
                    game.path_id(id),
                    clip.float("m_Length"),
                    clip.int("m_Channels"),
                    clip.int("m_Frequency")
                );
                sound.extension.to_owned()
            }
            Err(error) => error.to_string(),
        })
        .collect();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    results.into_iter().for_each(|r| *counts.entry(r).or_default() += 1);
    eprintln!("{counts:?} {:?}", start.elapsed());
    Ok(())
}
