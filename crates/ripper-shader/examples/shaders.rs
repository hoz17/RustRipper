//! Writes all shaders of a game into a folder, and each program into a file of its own: `<game> <folder> [<part of a name>] [one|all]`.

use rayon::prelude::*;
use ripper_core::{Game, Progress};
use ripper_shader::lab;

fn main() -> ripper_io::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let game = Game::open(&arguments[..1], None, &Progress::default())?;
    lab::TESTS_RESULTS.store(true, std::sync::atomic::Ordering::Relaxed);
    let folder = std::path::Path::new(&arguments[1]);
    let _ = std::fs::create_dir_all(folder);
    let shaders: Vec<_> = game.assets().filter(|&id| game.class_id(id) == 48).collect();
    let programs = std::sync::atomic::AtomicUsize::new(0);
    let lines: Vec<(usize, usize, String)> = shaders
        .par_iter()
        .filter_map(|&id| {
            let shader = game.read(id).ok()?;
            let name = shader.str("m_ParsedForm.m_Name").to_owned();
            if !arguments.get(2).is_none_or(|part| name.contains(part)) {
                return None;
            }
            let start = std::time::Instant::now();
            let how_many = match arguments.get(3).map(String::as_str) {
                Some("one") => lab::Variants::One,
                Some("all") => lab::Variants::All,
                _ => lab::Variants::Keywords,
            };
            let result = lab::write(&shader, game.version_of(id), how_many);
            let file = format!("{}_{}", name.replace(['/', ' ', ':'], "_"), game.path_id(id));
            let _ = std::fs::write(folder.join(format!("{file}.shader")), &result.text);
            programs.fetch_add(result.programs.len(), std::sync::atomic::Ordering::Relaxed);
            for (index, program) in result.programs.iter().enumerate() {
                let _ = std::fs::write(folder.join(format!("{file}.{index}.hlsl")), program);
            }
            let problems = result.problems.iter().cloned().chain(
                result
                    .changed
                    .iter()
                    .map(|c| if c.starts_with("not tested") { c.clone() } else { format!("CHANGED {}", &c[..c.len().min(400)]) }),
            );
            let problems: String = problems.map(|p| format!("\n    {p}")).collect();
            let time = start.elapsed().as_millis();
            Some((result.passes, result.complete, format!("{name}: {} of {} passes, {time} ms{problems}", result.complete, result.passes)))
        })
        .collect();
    lines.iter().for_each(|l| println!("{}", l.2));
    println!("{} programs", programs.load(std::sync::atomic::Ordering::Relaxed));
    println!("all: {} of {} passes", lines.iter().map(|l| l.1).sum::<usize>(), lines.iter().map(|l| l.0).sum::<usize>());
    Ok(())
}
