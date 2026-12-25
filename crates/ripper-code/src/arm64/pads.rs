//! The code which a function runs after an exception. Each `catch` or `finally` gets its own copy of the blocks, because the compiler
//! uses the same code with and without an exception wherever it can.

use std::collections::{HashMap, HashSet};

use super::blocks::{CodeBlock, Flow, changed};
use super::decoder::*;
use super::program::Program;
use crate::unwind::{CallSite, PadKind};

/// The registers which functions have to keep
pub const KEPT: u128 = 0x3ff8_0000 | 0xff00 << V0 | 1 << SP;

/// The native code for the `catch` clauses or the `finally` block of a `try` statement
#[derive(Clone, Copy, Debug)]
pub struct HandlerCode {
    /// The call which takes the exception. All places where the code starts lead to it.
    key: u64,
    /// The copy of the code in which the `try` statement is
    pub home: usize,
}

/// What a register has right after an exception
#[derive(Clone, Copy, Debug, PartialEq)]
enum Saved {
    Exception,
    Selector,
    Number(i64),
}

const UNSUPPORTED: &str = "the start of an exception handler";

impl Flow {
    /// Where an exception in a call goes: zero if it leaves the function, `None` if there cannot be one
    fn pad_at(&self, sites: &[CallSite], address: u64) -> Option<u64> {
        let address = self.site(address).map_or(address, |s| s.call);
        let index = sites.partition_point(|s| s.start <= address);
        sites[..index].last().filter(|s| address < s.end).map(|s| s.landing_pad)
    }

    /// Where the exceptions at the end of a block go
    fn throws(&self, program: &Program, sites: &[CallSite], block: usize) -> Option<u64> {
        let call_in = |block: usize| {
            let CodeBlock { start, end, .. } = self.blocks[block];
            self.code[start..end].iter().rev().find(|i| matches!(i.op, Op::Call(_) | Op::CallTo(_)))
        };
        let last = self.code[self.blocks[block].end - 1];
        if let Op::Call(target) = last.op {
            let helpers = &program.helpers;
            if [&helpers.load_metadata, &helpers.init_class, &helpers.write_barrier].iter().any(|h| h.contains(&target)) {
                return None;
            }
            // An object which cannot be destroyed is a mistake in the program.
            if matches!(program.import(target), Some("__cxa_begin_catch" | "__cxa_end_catch" | "__cxa_allocate_exception")) {
                return None;
            }
        }
        if matches!(last.op, Op::Call(_) | Op::CallTo(_)) {
            return self.pad_at(sites, last.address);
        }
        // The check before an access
        let mut failed = self.blocks[block].targets.iter().copied().find(|t| self.blocks[*t].failure.is_some())?;
        for _ in 0..6 {
            if let Some(call) = call_in(failed) {
                return self.pad_at(sites, call.address);
            }
            failed = *self.blocks[failed].targets.first()?;
        }
        None
    }

    /// Adds the copies of the blocks for all handlers.
    pub fn add_handlers(&mut self, program: &Program, sites: &[CallSite]) {
        let count = self.blocks.len();
        let block_at: HashMap<u64, usize> = (0..count).map(|b| (self.code[self.blocks[b].start].address, b)).collect();
        let mut kinds: HashMap<u64, PadKind> = HashMap::new();
        for site in sites.iter().filter(|s| s.landing_pad != 0) {
            if *kinds.entry(site.landing_pad).or_insert(site.kind) != site.kind {
                self.problem = Some("an exception handler for several kinds of exceptions");
            }
        }
        let mut keys: HashMap<u64, u64> = HashMap::new();
        // Most of them only matter for exceptions which are not from C#.
        let mut failed: HashSet<u64> = HashSet::new();
        for (&pad, &kind) in &kinds {
            let selector = match kind {
                PadKind::Catch => 1,
                PadKind::Cleanup => 0,
                // Code which ends the program, or of the engine
                PadKind::CatchAll | PadKind::Other => continue,
            };
            match self.find_key(program, sites, pad, selector) {
                Ok(Some(key)) if block_at.contains_key(&pad) => _ = keys.insert(pad, key),
                Ok(None) => {}
                other => {
                    if std::env::var_os("RIPPER_PADS").is_some() {
                        eprintln!("{pad:x} {other:x?}");
                    }
                    failed.insert(pad);
                }
            }
        }
        let throws: Vec<Option<u64>> = (0..count).map(|b| self.throws(program, sites, b)).collect();
        let reach = |starts: Vec<usize>, blocks: &[CodeBlock]| {
            let mut seen: HashSet<usize> = starts.iter().copied().collect();
            let mut open = starts;
            while let Some(block) = open.pop() {
                open.extend(blocks[block].targets.iter().copied().filter(|t| seen.insert(*t)));
            }
            let mut result: Vec<usize> = seen.into_iter().collect();
            result.sort_unstable();
            result
        };
        // The blocks of each copy. The first one is the code without exceptions.
        let mut copies = vec![reach(vec![0], &self.blocks)];
        let mut starts: Vec<Vec<usize>> = vec![vec![0]];
        let mut handler_of: HashMap<u64, usize> = HashMap::new();
        let mut context = 0;
        while context < copies.len() {
            for block in copies[context].clone() {
                let Some(pad) = throws[block].filter(|p| *p != 0) else { continue };
                if failed.contains(&pad) {
                    if std::env::var_os("RIPPER_PADS").is_some() {
                        eprintln!("from {:x} {pad:x}", self.code[self.blocks[block].end - 1].address);
                    }
                    self.problem = Some(UNSUPPORTED);
                }
                let Some(&key) = keys.get(&pad) else { continue };
                if handler_of.contains_key(&key) {
                    continue;
                }
                handler_of.insert(key, copies.len());
                self.handlers.push(HandlerCode { key, home: context });
                let mut pads: Vec<usize> = keys.iter().filter(|(_, k)| **k == key).map(|(pad, _)| block_at[pad]).collect();
                pads.sort_unstable();
                copies.push(reach(pads.clone(), &self.blocks));
                starts.push(pads);
            }
            context += 1;
        }
        let normal: HashSet<usize> = copies[0].iter().copied().collect();
        let originals = std::mem::take(&mut self.blocks);
        let mut numbers: HashMap<(usize, usize), usize> = (0..count).map(|b| ((0, b), b)).collect();
        let mut next = count;
        for (context, blocks) in copies.iter().enumerate().skip(1) {
            for &block in blocks {
                numbers.insert((context, block), next);
                next += 1;
            }
        }
        for (context, blocks) in std::iter::once((0..count).collect()).chain(copies.into_iter().skip(1)).enumerate() {
            for block in blocks {
                let mut copy = originals[block].clone();
                copy.context = context;
                copy.targets.iter_mut().for_each(|t| *t = numbers.get(&(context, *t)).copied().unwrap_or(*t));
                copy.throws = throws[block].is_some();
                copy.pad = throws[block].and_then(|pad| Some(numbers[&(*handler_of.get(keys.get(&pad)?)?, block_at[&pad])]));
                if context > 0 {
                    let home = self.handlers[context - 1].home;
                    copy.outside =
                        if normal.contains(&block) { Some(block) } else { numbers.get(&(home, block)).copied().filter(|_| home > 0) };
                }
                self.blocks.push(copy);
            }
        }
        for (context, pads) in starts.iter().enumerate().skip(1) {
            for pad in pads {
                let address = originals[*pad].start;
                let is_catch = kinds.get(&self.code[address].address) == Some(&PadKind::Catch);
                self.selectors.insert(numbers[&(context, *pad)], i64::from(is_catch));
            }
        }
    }

    /// Follows the code after an exception to the call which takes the exception. `None` if the exception leaves the function.
    fn find_key(&self, program: &Program, sites: &[CallSite], pad: u64, selector: i64) -> Result<Option<u64>, (u64, Option<Op>)> {
        const MAX_STEPS: usize = 64;
        let mut registers: HashMap<Reg, Saved> = HashMap::from([(0, Saved::Exception), (1, Saved::Selector)]);
        let mut stack: HashMap<i64, Saved> = HashMap::new();
        // Whether both sides of the last comparison are equal
        let mut is_equal = None;
        let mut has_matched = false;
        let mut index = self.index_of(pad).ok_or((pad, None))?;
        for _ in 0..MAX_STEPS {
            let Some(&Instruction { address, op }) = self.code.get(index) else { break };
            let error = (address, Some(op));
            index += 1;
            match op {
                Op::Branch(target) => index = self.index_of(target).ok_or(error)?,
                Op::Alu { op: Alu::Or, flags: false, d, n: ZR, m: Operand::Register(m), .. } => {
                    match registers.get(&m).copied().filter(|_| m != ZR) {
                        Some(value) => _ = registers.insert(d, value),
                        None => _ = registers.remove(&d),
                    }
                }
                Op::Set { d, value } => _ = registers.insert(d, Saved::Number(value)),
                Op::Alu { op: Alu::Subtract, flags: true, d: ZR, n, m, .. } => {
                    is_equal = match (registers.get(&n), m) {
                        (Some(Saved::Selector), Operand::Number(number)) => Some(selector == number),
                        (Some(Saved::Selector), Operand::Register(m)) => match registers.get(&m) {
                            Some(Saved::Number(number)) => Some(selector == *number),
                            // There is only one type of exceptions.
                            _ => Some(selector == 1),
                        },
                        _ => None,
                    };
                }
                Op::BranchIf(condition @ (Condition::Equal | Condition::NotEqual), target) => {
                    let target = self.index_of(target).ok_or(error)?;
                    if let Some(is_equal) = is_equal {
                        has_matched |= is_equal;
                        if is_equal == (condition == Condition::Equal) {
                            index = target;
                        }
                        continue;
                    }
                    // The check whether the stack was damaged
                    let fails = |index: usize| {
                        let op = self.code.get(index).map(|i| i.op);
                        matches!(op, Some(Op::Call(t)) if program.import(t) == Some("__stack_chk_fail"))
                    };
                    match (fails(target), fails(index)) {
                        (true, false) => {}
                        (false, true) => index = target,
                        _ => return Err(error),
                    }
                }
                Op::Store { size, d, second, base: SP, place: Place::Offset(offset) } => {
                    let parts = [Some((d, offset)), second.map(|s| (s, offset + i64::from(size)))];
                    for (register, offset) in parts.into_iter().flatten() {
                        match registers.get(&register).copied() {
                            Some(value) => _ = stack.insert(offset, value),
                            None => _ = stack.remove(&offset),
                        }
                    }
                }
                Op::Store { .. } | Op::StoreLane { .. } => {}
                Op::Load { size, d, second, base: SP, place: Place::Offset(offset), .. } => {
                    let parts = [Some((d, offset)), second.map(|s| (s, offset + i64::from(size)))];
                    for (register, offset) in parts.into_iter().flatten() {
                        match stack.get(&offset).copied() {
                            Some(value) => _ = registers.insert(register, value),
                            None => _ = registers.remove(&register),
                        }
                    }
                }
                Op::Call(target) => match program.import(target) {
                    Some("__cxa_begin_catch") => return Ok(Some(address)),
                    Some("_Unwind_Resume") => return Ok(None),
                    Some("__cxa_end_catch") => {
                        registers.retain(|r, _| KEPT >> r & 1 != 0);
                        is_equal = None;
                    }
                    // A function which gets the exception without taking it. The compiler can put it into the program without a name.
                    None if !has_matched
                        && registers.get(&0) == Some(&Saved::Exception)
                        && self.pad_at(sites, address).unwrap_or(0) == 0
                        && program.methods_at(target).is_empty() =>
                    {
                        return Ok(None);
                    }
                    _ => return Err(error),
                },
                Op::BranchIf(..) | Op::BranchZero { .. } | Op::BranchBit { .. } | Op::BranchTo(_) | Op::CallTo(_) | Op::Return => {
                    return Err(error);
                }
                Op::Unknown(_) => return Err(error),
                op => {
                    let changed = changed(&op);
                    registers.retain(|r, _| changed >> r & 1 == 0);
                }
            }
        }
        Err((pad, None))
    }
}
