//! Reads all meshes of a game and compares them with their stored bounds.

use std::collections::BTreeMap;

use rayon::prelude::*;
use ripper_core::{Game, Progress, class, mesh};

fn main() -> ripper_io::Result<()> {
    let paths: Vec<_> = std::env::args().skip(1).collect();
    let game = Game::open(&paths, None, &Progress::default())?;
    let start = std::time::Instant::now();
    let ids: Vec<_> = game.assets().filter(|&id| game.class_id(id) == class::MESH).collect();
    let results: Vec<_> = ids
        .par_iter()
        .map(|&id| match mesh::read_mesh(&game, id) {
            Ok(mesh) if mesh.positions.is_empty() => "empty".to_owned(),
            Ok(mesh) => {
                let value = game.read(id).unwrap();
                let (min, max) = mesh.bounds();
                let vector = |name: &str| glam::Vec3::from(["x", "y", "z"].map(|a| value.at("m_LocalAABB").at(name).float(a)));
                let error = ((min + max) / 2.0 - vector("m_Center"))
                    .abs()
                    .max_element()
                    .max(((max - min) / 2.0 - vector("m_Extent")).abs().max_element());
                let size = vector("m_Extent").max_element().max(1e-3);
                let normals = mesh.normals.iter().filter(|n| (n.length() - 1.0).abs() < 0.05).count();
                // Vertices without triangles are not part of the bounds, and some games change them.
                let kind = if value.int("m_MeshCompression") > 0 { "compressed" } else { "plain" };
                let skin = if mesh.weights.is_empty() { "" } else { " skinned" };
                let good = error < size * 0.02;
                if !good && std::env::var("SHOW").is_ok() {
                    println!("{} {} {min} {max} {} {}", mesh.name, game.path_id(id), vector("m_Center"), vector("m_Extent"));
                }
                format!("{kind}{skin} bounds {} normals {}", good, normals * 10 >= mesh.normals.len() * 9)
            }
            Err(error) => error.to_string(),
        })
        .collect();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    results.into_iter().for_each(|r| *counts.entry(r).or_default() += 1);
    println!("{counts:#?} {:?}", start.elapsed());
    Ok(())
}
