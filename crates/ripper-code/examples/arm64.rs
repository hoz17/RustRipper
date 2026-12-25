//! Shows the instructions of a game with ARM64 code.
//! `arm64 <game>` prints what is known about the program.
//! `arm64 <game> <address>/<count>…` prints instructions.
//! `arm64 <game> <text>…` prints all methods whose `Namespace.Type/Nested.Method` contains the text.

use ripper_code::arm64::decoder::{Instruction, Op};
use ripper_code::arm64::program::{Program, Target};
use ripper_code::load::{GameSource, Origin};
use ripper_code::model::{Code, TypeId};
use ripper_core::{Game, Progress};

fn full_name(code: &Code, id: TypeId) -> String {
    let definition = code.get(id);
    match definition.declaring {
        Some(outer) => format!("{}/{}", full_name(code, outer), definition.name),
        None => format!("{}.{}", definition.namespace, definition.name),
    }
}

/// The names of the methods which start at an address
fn names(program: &Program, address: u64) -> String {
    let name = |target: &Target| {
        let method = program.target_method(*target);
        let owner = method.id.map_or(String::new(), |id| full_name(&program.code, id.owner));
        format!("{owner}.{}", method.name)
    };
    let mut names: Vec<String> = program.methods_at(address).iter().map(name).collect();
    let count = names.len();
    names.truncate(2);
    if count > 2 {
        names.push(format!("and {} more", count - 2));
    }
    names.join(", ")
}

fn show(program: &Program, address: u64, instructions: &[Instruction]) {
    println!("{address:x}: {}", names(program, address));
    for instruction in instructions {
        let target = match instruction.op {
            Op::Call(target) | Op::Branch(target) => names(program, target),
            _ => String::new(),
        };
        println!("  {:x} {:x?} {target}", instruction.address, instruction.op);
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let progress = Progress::default();
    let game = Game::open(&[&arguments[0]], None, &progress).expect("game");
    let source = GameSource::read(&game, &progress).expect("code");
    let Origin::Il2Cpp(il2cpp) = source.origin else { panic!("only IL2CPP code") };
    let program = Program::new(source.code, *il2cpp).expect("ARM64 code");
    if arguments.len() < 2 {
        println!("{:#x?}", program.helpers);
    }
    for argument in &arguments[1..] {
        let place =
            argument.split_once('/').and_then(|(address, count)| Some((u64::from_str_radix(address, 16).ok()?, count.parse().ok()?)));
        if let Some((address, count)) = place {
            show(&program, address, &program.instructions(address, count));
            continue;
        }
        for address in program.addresses() {
            let is_wanted = |target: &Target| {
                let method = program.target_method(*target);
                method.id.is_some_and(|id| format!("{}.{}", full_name(&program.code, id.owner), method.name).contains(argument))
            };
            if program.methods_at(address).iter().any(is_wanted) {
                show(&program, address, &program.function(address));
            }
        }
    }
}
