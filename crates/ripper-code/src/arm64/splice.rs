//! Functions without a name, which the compiler made from parts of methods, are put into the methods that call them.

use std::collections::{BTreeSet, HashMap};

use super::blocks::find_tables;
use super::decoder::{Condition, Instruction, Op};
use super::program::Program;

/// The addresses of all code which was put into a method start here.
pub const SPLICED: u64 = 1 << 60;
const MAX_LENGTH: usize = 400;
/// Where its parts are looked for. The start of the next function is not always known, and that one can have a table for jumps.
const MAX_DISTANCE: usize = 4096;
/// How many instructions are added to a method. Its own do not count, because its end is not always known.
const MAX_ADDED: usize = 6000;
const MAX_DEPTH: u32 = 6;

/// A part of the code of a method which comes from another function
#[derive(Clone, Copy, Debug)]
pub struct Site {
    /// The first instruction in the code of the method
    pub start: usize,
    /// The address of the call in the method itself
    pub call: u64,
    /// The function that the method itself calls
    pub function: u64,
    depth: u32,
}

/// The instructions of a function which can be reached, by their address
fn body(program: &Program, address: u64) -> Option<Vec<Instruction>> {
    let mut code = program.function(address);
    code.truncate(MAX_DISTANCE);
    if !find_tables(program, &code).0.is_empty() {
        return None;
    }
    let place = |target: u64| target.checked_sub(address).map(|d| (d / 4) as usize).filter(|i| *i < code.len());
    let mut seen = vec![false; code.len()];
    let mut open = vec![0];
    let mut count = 0;
    while let Some(mut index) = open.pop() {
        while index < code.len() && !std::mem::replace(&mut seen[index], true) {
            count += 1;
            match code[index].op {
                Op::Unknown(_) => return None,
                Op::Branch(target) | Op::BranchIf(Condition::Always, target) => {
                    open.extend(place(target));
                    break;
                }
                Op::BranchIf(_, target) | Op::BranchZero { target, .. } | Op::BranchBit { target, .. } => open.extend(place(target)),
                Op::BranchTo(_) | Op::Return => break,
                Op::Call(target) if program.never_returns(target) => break,
                _ => {}
            }
            index += 1;
        }
    }
    (count > 0 && count <= MAX_LENGTH).then(|| code.into_iter().zip(seen).filter(|(_, seen)| *seen).map(|(i, _)| i).collect())
}

/// Replaces the calls of some functions with their code, which is added at the end.
pub fn splice(program: &Program, code: &mut Vec<Instruction>, functions: &BTreeSet<u64>) -> Vec<Site> {
    let own = code.len();
    let (start, end) = (code[0].address, code[0].address + own as u64 * 4);
    let mut sites: Vec<Site> = Vec::new();
    let mut bodies: HashMap<u64, Option<Vec<Instruction>>> = HashMap::new();
    let mut index = 0;
    while index < code.len() {
        let Instruction { address, op } = code[index];
        index += 1;
        let (target, is_call) = match op {
            Op::Call(target) => (target, true),
            Op::Branch(target) if !(start..end).contains(&target) && target < SPLICED => (target, false),
            _ => continue,
        };
        let target = program.follow(target);
        if !functions.contains(&target) || code.len() - own > MAX_ADDED {
            continue;
        }
        let outer = sites.iter().rev().find(|s| s.start < index).filter(|_| index > own).copied();
        let depth = outer.map_or(0, |s| s.depth + 1);
        if depth > MAX_DEPTH {
            continue;
        }
        let Some(body) = bodies.entry(target).or_insert_with(|| body(program, target)) else { continue };
        let at = code.len();
        let place = |index: usize| SPLICED + (index - own) as u64 * 4;
        sites.push(Site { start: at, call: outer.map_or(address, |s| s.call), function: outer.map_or(target, |s| s.function), depth });
        code[index - 1].op = Op::Branch(place(at));
        // What is after the call
        let next = is_call.then_some(address + 4);
        let is_leaving = |target: u64| !body.iter().any(|i| i.address == target);
        // Some instructions need two.
        let mut places: HashMap<u64, usize> = HashMap::new();
        let mut length = at;
        let after = |op: &Op| match op {
            Op::Branch(target) if is_leaving(*target) => next,
            Op::BranchTo(_) => next,
            _ => None,
        };
        for instruction in body.iter() {
            places.insert(instruction.address, length);
            length += if after(&instruction.op).is_some() { 2 } else { 1 };
        }
        // Jumps out of the function which depend on something go to a call at the end.
        let mut outside: Vec<u64> = Vec::new();
        for instruction in body.iter() {
            let mut move_target = |target: u64| match places.get(&target) {
                Some(found) => place(*found),
                None => {
                    let number = outside.iter().position(|o| *o == target).unwrap_or_else(|| {
                        outside.push(target);
                        outside.len() - 1
                    });
                    place(length + number * 2)
                }
            };
            let op = match (instruction.op, next) {
                (Op::Return, Some(next)) => Op::Branch(next),
                (Op::BranchTo(register), Some(_)) => Op::CallTo(register),
                (Op::Branch(target), _) if is_leaving(target) => {
                    if next.is_some() {
                        Op::Call(target)
                    } else {
                        Op::Branch(target)
                    }
                }
                (Op::Branch(target), _) => Op::Branch(move_target(target)),
                (Op::BranchIf(condition, target), _) => Op::BranchIf(condition, move_target(target)),
                (Op::BranchZero { wide, d, is_zero, target }, _) => Op::BranchZero { wide, d, is_zero, target: move_target(target) },
                (Op::BranchBit { d, bit, is_set, target }, _) => Op::BranchBit { d, bit, is_set, target: move_target(target) },
                (op, _) => op,
            };
            code.push(Instruction { address: place(code.len()), op });
            if let Some(next) = after(&instruction.op) {
                code.push(Instruction { address: place(code.len()), op: Op::Branch(next) });
            }
        }
        for target in outside {
            code.push(Instruction { address: place(code.len()), op: if next.is_some() { Op::Call(target) } else { Op::Branch(target) } });
            let op = Op::Branch(next.unwrap_or(target));
            code.push(Instruction { address: place(code.len()), op });
        }
    }
    sites
}
