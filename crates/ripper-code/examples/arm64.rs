//! Shows what was found out about the program of a game with ARM64 code.
//! `arm64 <game> [address/count…]`

use ripper_code::arm64::program::Program;
use ripper_code::load::{GameSource, Origin};
use ripper_core::{Game, Progress};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let progress = Progress::default();
    let game = Game::open(&[&arguments[0]], None, &progress).expect("game");
    let source = GameSource::read(&game, &progress).expect("code");
    let Origin::Il2Cpp(il2cpp) = source.origin else { panic!("only IL2CPP code") };
    let start = std::time::Instant::now();
    let program = Program::new(source.code, *il2cpp).expect("ARM64 code");
    if arguments.len() < 2 {
        println!("{:?}\n{:#x?}", start.elapsed(), program.helpers);
    }
    if arguments.len() < 2 {
        let binary = &program.il2cpp.binary;
        let (mut with, mut without, mut unknown) = (0, 0, 0);
        let mut kinds: std::collections::BTreeMap<String, u32> = Default::default();
        for address in program.addresses() {
            match binary.call_sites(address) {
                None => unknown += 1,
                Some(sites) if sites.iter().all(|s| s.landing_pad == 0) => without += 1,
                Some(sites) => {
                    with += 1;
                    sites.iter().filter(|s| s.landing_pad != 0).for_each(|s| *kinds.entry(format!("{:?}", s.kind)).or_default() += 1);
                }
            }
        }
        println!("{with} functions with handlers, {without} without, {unknown} unknown; {kinds:?}");
        let names = binary.exports.keys().filter(|n| n.starts_with("__cxa") || n.starts_with("_Unwind"));
        println!("{:?}", names.collect::<Vec<_>>());
        for stub in [0x65e2fd0u64] {
            println!("{:?} {:x?} {:?}", program.import(stub), binary.word(0x6a78b58), binary.imports.get(&0x6a78b58));
            println!("{:x?}", binary.exports.iter().filter(|(n, a)| **a == 0x2f4a66c || n.contains("Unwind_Resume")).collect::<Vec<_>>());
        }
    }
    // `<address>/<count>` shows instructions.
    for argument in &arguments[1..] {
        let (address, count) = argument.split_once('/').unwrap_or((argument, "24"));
        let address = u64::from_str_radix(address, 16).expect("address");
        println!("{address:x}: {:?}", program.methods_at(address).iter().map(|t| program.target_method(*t).name).collect::<Vec<_>>());
        for instruction in program.instructions(address, count.parse().expect("count")) {
            let word = program.il2cpp.binary.u32(instruction.address).unwrap_or(0);
            println!("  {:x} {word:08x} {:x?}", instruction.address, instruction.op);
        }
    }
}
