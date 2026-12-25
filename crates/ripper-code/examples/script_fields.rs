//! Prints the stored fields of a script and the data of the first object with it.

use ripper_code::GameSource;
use ripper_code::script_types::ScriptTypeFinder;
use ripper_core::{Game, Progress, ScriptTypes, class};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let mut game = Game::open(&arguments[..1], None, &Progress::default()).unwrap();
    let source = GameSource::read(&game, &Progress::default()).unwrap();
    source.connect(&mut game);
    let finder = ScriptTypeFinder::new(source.code.clone(), game.version);
    for id in game.assets().filter(|&id| game.class_id(id) == class::MONO_BEHAVIOUR) {
        let (value, rest) = game.read_with_rest(id).unwrap();
        let Some(script) = game.resolve(id.file, value.pointer("m_Script")).and_then(|s| game.script_name(s)) else { continue };
        if *script.class != *arguments[1] || rest < 4 {
            continue;
        }
        println!("{} {}.{} on {}, {rest} bytes are left", script.assembly, script.namespace, script.class, game.version);
        for field in finder.fields(&script.assembly, &script.namespace, &script.class).unwrap().fields {
            print!("{}", field.dump());
        }
        let data = game.data(id).unwrap();
        for (i, line) in data.chunks(16).enumerate() {
            println!("{:4} {}", i * 16, line.iter().map(|b| format!("{b:02x} ")).collect::<String>());
        }
        return;
    }
}
