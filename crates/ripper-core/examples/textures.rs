//! Decodes all textures and sprites of a game. With a folder as the second argument, they are written as PNG files.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rayon::prelude::*;
use ripper_core::{AssetId, Game, Progress, class, texture};

fn main() -> ripper_io::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let game = Game::open(&arguments[..1], None, &Progress::default())?;
    let start = std::time::Instant::now();
    let ids: Vec<_> = game
        .assets()
        .filter(|&id| {
            matches!(game.class_id(id), class::TEXTURE_2D | class::CUBEMAP | class::TEXTURE_3D | class::TEXTURE_2D_ARRAY | class::SPRITE)
        })
        .collect();
    let cache: Mutex<HashMap<AssetId, Arc<texture::Image>>> = Mutex::default();
    let load = |id| {
        if let Some(image) = cache.lock().unwrap().get(&id) {
            return Ok(image.clone());
        }
        let image = Arc::new(texture::combine(texture::read_texture(&game, id)?));
        cache.lock().unwrap().insert(id, image.clone());
        Ok(image)
    };
    let results: Vec<_> = ids
        .par_iter()
        .map(|&id| {
            let image = if game.class_id(id) == class::SPRITE { texture::read_sprite(&game, id, &load).map(Arc::new) } else { load(id) };
            if let (Ok(image), Some(folder)) = (&image, arguments.get(1)) {
                let name = game.read(id).unwrap().str("m_Name").replace(['/', ':', '"', '|', '<', '>', '*', '?', '\\'], "_");
                std::fs::write(
                    format!("{folder}/{}_{name}_{}.png", game.class_name(game.class_id(id)), game.path_id(id)),
                    image.to_png().unwrap(),
                )
                .unwrap();
            }
            (game.class_id(id), image.map(|_| ()).map_err(|e| e.to_string()))
        })
        .collect();
    let mut counts: HashMap<(i32, String), usize> = HashMap::new();
    for (class, result) in results {
        *counts.entry((class, result.err().unwrap_or("ok".into()))).or_default() += 1;
    }
    println!("{counts:#?} {:?}", start.elapsed());
    Ok(())
}
