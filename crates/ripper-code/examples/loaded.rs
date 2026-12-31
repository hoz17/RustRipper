//! Shows which assemblies a game loads itself: `loaded <game>`.
fn main() {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    let progress = ripper_core::Progress::default();
    let game = ripper_core::Game::open(&paths, None, &progress).unwrap();
    let start = std::time::Instant::now();
    let found = ripper_code::loaded::find(&game, None, &Vec::new);
    println!("{:?}", start.elapsed());
    for module in &found.modules {
        let count = module.count(6);
        let with_code = (1..=count).filter(|&row| module.cell(6, row, 0) != 0).count();
        println!("{}: {} types, {count} methods, {with_code} with code", module.name, module.count(2));
    }
    found.problems.iter().for_each(|problem| println!("{problem}"));
}
