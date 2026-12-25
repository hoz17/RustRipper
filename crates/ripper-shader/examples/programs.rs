//! Lists the programs of the shaders of a game, or prints one: a game, a part of the name of a shader, and the number of an entry.

use ripper_core::{Game, Progress};
use ripper_shader::{blob::Blob, spirv};

fn main() -> ripper_io::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let game = Game::open(&arguments[..1], None, &Progress::default())?;
    let names: Vec<&str> = include_str!("names.txt").lines().collect();
    for id in game.assets().filter(|&id| game.class_id(id) == 48) {
        let Ok(shader) = game.read(id) else { continue };
        let name = shader.str("m_ParsedForm.m_Name");
        if !arguments.get(1).is_none_or(|part| name.contains(part)) {
            continue;
        }
        for (index, platform) in shader.at("platforms").items().iter().enumerate() {
            let mut blob = match Blob::read(&shader, index) {
                Ok(blob) => blob,
                Err(error) => {
                    println!("{name} {platform:?}: {error}");
                    continue;
                }
            };
            let wanted: Option<usize> = arguments.get(2).and_then(|n| n.parse().ok());
            let (mut good, mut errors, mut bytes) = (0, Vec::new(), 0);
            for entry in 0..blob.len() {
                if wanted.is_some_and(|w| w != entry) {
                    continue;
                }
                let program = match blob.program(entry, wanted.and(arguments.get(3)).and_then(|n| n.parse().ok())) {
                    Ok((program, parameters)) => {
                        if wanted.is_some() {
                            println!("{parameters:#?}");
                        }
                        program
                    }
                    Err(error) => {
                        errors.push(error.to_string());
                        continue;
                    }
                };
                if let Some(folder) = std::env::var_os("TEXTS").filter(|_| matches!(program.kind, 1..=8 | 23 | 24)) {
                    let file = format!("{}_{}_{entry}.txt", game.path_id(id), index);
                    std::fs::write(std::path::Path::new(&folder).join(file), &program.data)?;
                }
                good += 1;
                bytes += program.data.len();
                if wanted.is_some() {
                    println!("{name} {platform:?} kind {} keywords {:?} channels {:?}", program.kind, program.keywords, program.channels);
                    // The programs for OpenGL and Metal are texts.
                    if program.kind < 9 || matches!(program.kind, 23 | 24) {
                        println!("{}", String::from_utf8_lossy(&program.data));
                    }
                    for stage in 0..2 {
                        let Some(data) = spirv::stage(&program.data, stage).filter(|_| program.kind == 25) else { continue };
                        for i in spirv::instructions(data)? {
                            println!("%{} = {} t{} {:?}", i.result, names[i.code as usize], i.type_id, i.words);
                        }
                    }
                }
            }
            errors.sort();
            errors.dedup();
            println!("{name} {platform:?}: {} entries, {good} programs, {bytes} bytes {:?}", blob.len(), errors.first());
        }
    }
    Ok(())
}
