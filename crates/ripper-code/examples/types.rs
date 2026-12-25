//! Prints numbers about the code of a game and the members of a type.

use std::time::Instant;

use ripper_code::binary::Binary;
use ripper_code::il2cpp::Il2Cpp;
use ripper_code::metadata::Metadata;
use ripper_core::{Game, Progress};

fn main() {
    let mut arguments = std::env::args().skip(1);
    let path = arguments.next().expect("the path of a game");
    let game = Game::open(&[path], None, &Progress::default()).unwrap();
    let start = Instant::now();
    let metadata = Metadata::read(game.code.metadata.clone().expect("metadata"), game.version).unwrap();
    println!("{:?}, {} types, {} methods, {:?}", metadata.format, metadata.types.len(), metadata.methods.len(), start.elapsed());
    let (path, binary) = game.code.binary.clone().expect("a program");
    let binary = Binary::read(binary).unwrap();
    println!("{path}: {:?}, {} exports, {} imports, {:?}", binary.machine, binary.exports.len(), binary.imports.len(), start.elapsed());
    let il2cpp = Il2Cpp::new(binary, metadata).unwrap();
    let with_code = il2cpp.method_addresses.iter().filter(|&&a| a != 0).count();
    println!(
        "{} modules, {} types in the program, {with_code} methods with code, {:?}",
        il2cpp.modules.len(),
        il2cpp.types.len(),
        start.elapsed()
    );
    let code = il2cpp.to_code();
    println!("{} assemblies, {:?}", code.assemblies.len(), start.elapsed());
    for name in arguments {
        let (namespace, name) = name.rsplit_once('.').unwrap_or(("", &name));
        println!("{:#?}", code.find(None, namespace, name).map(|id| code.get(id)));
    }
}
