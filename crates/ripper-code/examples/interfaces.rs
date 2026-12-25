//! Draws the interfaces of a game into images: a game, a folder, and optionally a part of the names and how many.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use rayon::prelude::*;
use ripper_code::GameSource;
use ripper_core::options::Folders;
use ripper_core::project::{FileKind, Project};
use ripper_core::{Game, Progress, interface};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let mut game = Game::open(&arguments[..1], None, &Progress::default()).unwrap();
    if let Ok(source) = GameSource::read(&game, &Progress::default()) {
        source.connect(&mut game);
    }
    let project = Project::new(Arc::new(game), None, Folders::default(), &Progress::default()).unwrap();
    let folder = Path::new(&arguments[1]);
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder).unwrap();
    let wanted = arguments.get(2).map_or("", String::as_str).to_lowercase();
    let count = arguments.get(3).map_or(usize::MAX, |count| count.parse().unwrap());
    let files: Vec<_> = project
        .files
        .iter()
        .filter(|f| matches!(f.kind, FileKind::Prefab | FileKind::Scene) && f.path.to_lowercase().contains(&wanted))
        .filter(|f| interface::is_interface(&project.game, &f.objects))
        .take(count)
        .collect();
    let failed: Vec<String> = files
        .par_iter()
        .filter_map(|file| {
            let start = Instant::now();
            let name = file.path.rsplit('/').next().unwrap();
            match interface::draw(&project, &file.objects) {
                Ok(image) => {
                    std::fs::write(folder.join(format!("{name}.png")), image.to_png().unwrap()).unwrap();
                    println!("{name}: {} x {}, {} ms", image.width, image.height, start.elapsed().as_millis());
                    None
                }
                Err(error) => Some(format!("{}: {error}", file.path)),
            }
        })
        .collect();
    failed.iter().for_each(|line| println!("{line}"));
    println!("{} of {} interfaces were drawn", files.len() - failed.len(), files.len());
}
