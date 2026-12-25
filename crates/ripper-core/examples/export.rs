//! Writes the project of a game into a folder: a game and the folder.

use std::path::Path;
use std::sync::Arc;

use rayon::prelude::*;
use ripper_core::project::Project;
use ripper_core::{Game, Progress};

fn main() -> ripper_io::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let start = std::time::Instant::now();
    let progress = Progress::default();
    let project = Project::new(Arc::new(Game::open(&arguments[..1], None, &progress)?), None, Default::default(), &progress)?;
    println!("{} files, {:?}", project.files.len(), start.elapsed());
    let failed: usize = (0..project.files.len())
        .into_par_iter()
        .map(|index| match project.render(index, &Default::default()) {
            Ok(outputs) => {
                for output in outputs {
                    let path = Path::new(&arguments[1]).join(&output.path);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, &output.data).unwrap();
                }
                0
            }
            Err(error) => {
                println!("{}: {error}", project.files[index].path);
                1
            }
        })
        .sum();
    println!("{failed} failed, {:?}", start.elapsed());
    Ok(())
}
