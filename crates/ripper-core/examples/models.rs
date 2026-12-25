//! Puts all prefabs and scenes of a game together and shows what they contain.

use std::sync::Arc;

use rayon::prelude::*;
use ripper_core::model::Model;
use ripper_core::project::{FileKind, Project};
use ripper_core::{Game, Progress};

fn main() -> ripper_io::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let progress = Progress::default();
    let start = std::time::Instant::now();
    let project = Project::new(Arc::new(Game::open(&arguments[..1], None, &progress)?), None, Default::default(), &progress)?;
    println!("{} files after {:?}", project.files.len(), start.elapsed());
    let files: Vec<_> = project.files.iter().filter(|f| matches!(f.kind, FileKind::Prefab | FileKind::Scene)).collect();
    let mut lines: Vec<(usize, String)> = files
        .par_iter()
        .filter_map(|file| {
            let model = Model::from_objects(&project.game, &file.objects).ok()?;
            let (min, max) = model.bounds();
            let (triangles, images) = (model.triangle_count(), model.images().len());
            Some((
                triangles,
                format!("{triangles:8} triangles {:5} draws {images:4} images, size {:.2} {}", model.draws.len(), max - min, file.path),
            ))
        })
        .collect();
    println!("{} of {} have something to show, {:?}", lines.len(), files.len(), start.elapsed());
    lines.sort_by_key(|l| std::cmp::Reverse(l.0));
    lines.iter().take(12).for_each(|(_, line)| println!("{line}"));
    Ok(())
}
