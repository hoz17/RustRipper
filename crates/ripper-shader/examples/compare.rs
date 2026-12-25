//! Compares the programs of the same shaders in two games which were built for different graphics systems. Each program runs
//! with the same made-up inputs in both forms: `<game> <other game> [<part of a name>]`.
//! With a folder in the variable `TEXTS`, the programs which differ are written there.

use std::collections::HashMap;

use ripper_core::{Game, Progress};
use ripper_shader::ir::{Expr, Function, Kind, Stmt, Storage};
use ripper_shader::{eval, hlsl, lab};

type Programs = HashMap<String, Vec<(String, [Function; 2])>>;

fn programs(path: &String, part: &str) -> ripper_io::Result<Programs> {
    let game = Game::open(std::slice::from_ref(path), None, &Progress::default())?;
    let mut result = HashMap::new();
    for id in game.assets().filter(|&id| game.class_id(id) == 48) {
        let Ok(shader) = game.read(id) else { continue };
        let name = shader.str("m_ParsedForm.m_Name");
        if name.contains(part) {
            result.insert(name.to_owned(), lab::write(&shader, game.version_of(id), lab::Variants::All).functions);
        }
    }
    Ok(result)
}

/// For Metal, depths are limited before they are compared. This is not a mistake, so it is removed.
fn without_limits(body: &mut [Stmt]) {
    fn change(value: &mut Expr) {
        if let Kind::Method(_, name, arguments) = &mut value.kind
            && name.starts_with("SampleCmp")
            && let Some(Expr { kind: Kind::Call("saturate", inner), .. }) = arguments.get(2)
        {
            arguments[2] = inner[0].clone();
        }
        value.for_each_mut(&mut change);
    }
    for statement in body {
        statement.for_each_expr_mut(&mut change);
        statement.blocks_mut().into_iter().for_each(|block| without_limits(block));
    }
}

/// Gives the values between the programs the names which they have in the other form. Vulkan only has numbers for them, so
/// those with the same values belong together.
fn rename(first: &[Function; 2], second: &mut [Function; 2]) {
    let outputs = |function: &Function| -> Vec<Vec<(String, Vec<u32>)>> {
        let runs = (1..=4).filter_map(|seed| eval::run(function, seed).ok());
        runs.filter_map(|r| if let eval::Outcome::Outputs(all) = r { Some(all.into_iter().map(|o| (o.0, o.1)).collect()) } else { None })
            .collect()
    };
    let (a, b) = (outputs(&first[0]), outputs(&second[0]));
    let (Some(names), Some(others)) = (a.first(), b.first()) else { return };
    let is_close = |x: &[u32], y: &[u32]| {
        x.len().min(y.len()) > 0
            && x.iter().zip(y).all(|(x, y)| {
                let (p, q) = (f32::from_bits(*x), f32::from_bits(*y));
                x == y || (p - q).abs() <= 0.01 * p.abs().max(q.abs()).max(0.001)
            })
    };
    let mut free: Vec<usize> = (0..others.len()).collect();
    let mut known: HashMap<String, String> = HashMap::new();
    for place in 0..names.len() {
        // The same name is preferred, as several outputs can have the same values.
        free.sort_by_key(|&o| others[o].0 != names[place].0);
        let found = free.iter().position(|&o| a.iter().zip(&b).all(|(a, b)| is_close(&a[place].1, &b[o].1)));
        if let Some(found) = found {
            known.insert(others[free.remove(found)].0.clone(), names[place].0.clone());
        }
    }
    for (index, function) in second.iter_mut().enumerate() {
        let storage = if index == 0 { Storage::Output } else { Storage::Input };
        for variable in function.variables.iter_mut().filter(|v| v.storage == storage) {
            if let Some(name) = known.get(&variable.semantic) {
                variable.semantic = name.clone();
                variable.name = name.to_lowercase();
            }
        }
    }
    for variable in second[1].variables.iter_mut().filter(|v| v.storage == Storage::Input) {
        variable.name = variable.semantic.to_lowercase();
    }
}

fn main() -> ripper_io::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    lab::TESTS_RESULTS.store(true, std::sync::atomic::Ordering::Relaxed);
    let part = arguments.get(2).map_or("", String::as_str);
    let (first, second) = (programs(&arguments[0], part)?, programs(&arguments[1], part)?);
    let (mut same, mut different, mut untested, mut missing) = (0, 0, 0, 0);
    for (name, variants) in &first {
        let Some(others) = second.get(name) else { continue };
        for (key, functions) in variants {
            let mut functions = functions.clone();
            functions.iter_mut().for_each(|f| without_limits(&mut f.body));
            for variable in functions[1].variables.iter_mut().filter(|v| v.storage == Storage::Input) {
                variable.name = variable.semantic.to_lowercase();
            }
            let Some((_, other)) = others.iter().find(|(own, _)| own == key) else {
                missing += 1;
                continue;
            };
            let mut other = other.clone();
            rename(&functions, &mut other);
            for (stage, (a, b)) in ["vertex", "fragment"].iter().zip(functions.iter().zip(&other)) {
                let results: Vec<_> = (1..=9).map(|seed| (eval::run(a, seed), eval::run(b, seed))).collect();
                let wrong = results.iter().filter_map(|r| if let (Ok(a), Ok(b)) = r { Some((a, b)) } else { None });
                let wrong: Vec<_> = wrong.filter(|(a, b)| !eval::is_same(a, b)).collect();
                if let Some(error) = results.iter().find_map(|(a, b)| a.as_ref().err().or(b.as_ref().err())) {
                    untested += 1;
                    println!("NOT TESTED {name} {key} {stage}: {error}");
                } else if wrong.len() > 2 {
                    different += 1;
                    if let Some(folder) = std::env::var_os("TEXTS") {
                        for (part, functions) in [("a", &functions), ("b", &other)] {
                            let text = hlsl::write_pass(&functions[0], &mut functions[1].clone());
                            std::fs::write(std::path::Path::new(&folder).join(format!("{different}.{stage}.{part}.hlsl")), text)?;
                        }
                    }
                    println!("DIFFERENT {different} {name} {key} {stage}: {:x?} and {:x?}", wrong[0].0, wrong[0].1);
                } else {
                    same += 1;
                }
            }
        }
    }
    println!("{same} programs give the same results, {different} differ, {untested} were not tested, {missing} are missing");
    Ok(())
}
