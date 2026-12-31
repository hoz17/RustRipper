//! Shows the C# code of types, or counts how many methods can be turned into C#.
//! `decompile <game> [Namespace.Type…]`

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ripper_code::arm64::program::Program;
use ripper_code::ast::MethodId;
use ripper_code::decompile::Decompiler;
use ripper_code::load::{GameSource, Origin};
use ripper_code::names::NameIndex;
use ripper_code::source::write_type;
use ripper_core::{Game, Progress};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let progress = Progress::default();
    let game = Game::open(&[&arguments[0]], None, &progress).expect("game");
    let source = GameSource::read(&game, &progress).expect("code");
    let code = source.code.clone();
    let decompiler = match source.origin {
        // If there are both, the code of the game itself is in the assemblies.
        Origin::DotNet(dotnet) | Origin::Both(_, dotnet) => {
            let il = ripper_code::il::DotNetCode { code: code.clone(), dotnet };
            Decompiler::new(code.clone(), Box::new(il))
        }
        Origin::Il2Cpp(il2cpp) => Decompiler::for_program(Program::new(code.clone(), *il2cpp).expect("ARM64 code")),
    };
    let index = NameIndex::new(&code);
    // `=Type` lists what is missing instead of the code.
    if let Some(name) = arguments.get(1).and_then(|n| n.strip_prefix('=')) {
        let owner = find_type(&code, name).expect("type");
        for (index, method) in code.get(owner).methods.iter().enumerate() {
            if arguments.get(2).is_some_and(|n| **n != *method.name) {
                continue;
            }
            let id = MethodId { owner, index: index as u32 };
            let gaps = decompiler.gaps(id);
            println!("{}: {:x?}", method.name, gaps.as_ref().map(Vec::len));
            for (distance, instruction) in decompiler.instructions(id).iter().enumerate() {
                let distance = distance as u64 * 4;
                let missing: Vec<&str> = gaps.iter().flatten().filter(|g| g.0 == distance).map(|g| g.1.as_str()).collect();
                println!("{distance:4x} {:x}  {:x?}  {}", instruction.address, instruction.op, missing.join(", "));
            }
        }
        return;
    }
    for name in &arguments[1..] {
        let Some(id) = find_type(&code, name) else {
            println!("{name} was not found");
            continue;
        };
        println!("{}", write_type(&code, &index, Some(&decompiler), id));
    }
    if arguments.len() > 1 {
        return;
    }
    let decompiler = Arc::new(decompiler);
    let count = code.types.len();
    let threads = 12;
    // The method of every thread, to find those which never end
    let running: Arc<Mutex<Vec<Option<(MethodId, Instant)>>>> = Arc::new(Mutex::new(vec![None; threads]));
    let (watched, names) = (running.clone(), code.clone());
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(10));
            for (id, start) in watched.lock().expect("lock").iter().flatten().filter(|(_, start)| start.elapsed().as_secs() >= 10) {
                let name = &names.types[id.owner as usize].methods[id.index as usize].name;
                eprintln!("slow: {}::{name} since {} s", full_name(&names, id.owner), start.elapsed().as_secs());
            }
        }
    });
    let workers: Vec<_> = (0..threads)
        .map(|worker| {
            let (decompiler, code, running) = (decompiler.clone(), code.clone(), running.clone());
            std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn(move || {
                    let mut results: HashMap<String, (u32, Vec<String>)> = HashMap::new();
                    for owner in (worker..count).step_by(threads) {
                        let definition = &code.types[owner];
                        for (index, method) in definition.methods.iter().enumerate() {
                            let id = MethodId { owner: owner as u32, index: index as u32 };
                            if !decompiler.has_code(id) {
                                continue;
                            }
                            running.lock().expect("lock")[worker] = Some((id, Instant::now()));
                            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decompiler.decompile(id)));
                            let text = match result {
                                Ok(Ok(_)) => match decompiler.gaps(id) {
                                    // `RIPPER_TARGETS=1` counts the unknown functions one by one.
                                    Ok(gaps) if !gaps.is_empty() => {
                                        let (distance, text) = &gaps[0];
                                        if text.contains("unknown function") && std::env::var_os("RIPPER_TARGETS").is_some() {
                                            format!("{text} {:x?}", decompiler.instructions(id)[*distance as usize / 4].op)
                                        } else if text.contains("unknown instruction") && std::env::var_os("RIPPER_TARGETS").is_some() {
                                            format!("{text} {:08x}", decompiler.word(id, *distance).unwrap_or(0))
                                        } else {
                                            text.clone()
                                        }
                                    }
                                    _ => "fine".to_owned(),
                                },
                                Ok(Err(error)) => error.to_string(),
                                Err(_) => "panic".to_owned(),
                            };
                            let entry = results.entry(text).or_default();
                            entry.0 += 1;
                            let assembly = &code.assemblies[definition.assembly as usize].name;
                            entry.1.push(format!("{}::{}\t{assembly}", full_name(&code, owner as u32), method.name));
                        }
                    }
                    running.lock().expect("lock")[worker] = None;
                    results
                })
                .expect("thread")
        })
        .collect();
    let mut all: HashMap<String, (u32, Vec<String>)> = HashMap::new();
    for worker in workers {
        for (text, (count, sample)) in worker.join().expect("worker") {
            let entry = all.entry(text).or_default();
            entry.0 += count;
            entry.1.extend(sample);
        }
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    let mut list = String::new();
    for (text, (count, sample)) in all {
        {
            sample.iter().for_each(|s| list.push_str(&format!("{text}\t{s}\n")));
        }
        println!("{count:7} {text}   {}", sample[0]);
    }
    // All of them
    if let Some(path) = std::env::var_os("RIPPER_LIST") {
        std::fs::write(path, list).expect("list");
    }
}

/// `Namespace.Outer/Inner`
fn full_name(code: &ripper_code::model::Code, id: u32) -> String {
    let definition = code.get(id);
    match definition.declaring {
        Some(outer) => format!("{}/{}", full_name(code, outer), definition.name),
        None => format!("{}.{}", definition.namespace, definition.name),
    }
}

fn find_type(code: &ripper_code::model::Code, name: &str) -> Option<u32> {
    (0..code.types.len() as u32).find(|id| full_name(code, *id).trim_start_matches('.') == name.trim_start_matches('.'))
}
