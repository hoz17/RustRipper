//! Splits the code of a function into blocks.

use std::collections::{BTreeSet, HashMap};

use super::decoder::*;
use super::helpers::{moved, written};
use super::pads::{HandlerCode, KEPT};
use super::program::Program;
use super::splice::{SPLICED, Site, splice};

const MAX_TABLE: i64 = 512;
/// How far apart the instructions for a table of jumps are
const MAX_DISTANCE: usize = 24;

/// A set of registers
pub type Registers = u128;

const ARGUMENTS: Registers = 0x1ff | 0xff << V0;
/// The registers which functions do not have to keep
const CHANGED: Registers = 0x4007_ffff | 0xffff_00ff << V0;

/// Instructions which always run together.
#[derive(Clone, Debug)]
pub struct CodeBlock {
    /// The instructions from the first one up to the end
    pub start: usize,
    pub end: usize,
    pub targets: Vec<usize>,
    /// The registers which can be used before they are written again
    pub live: Registers,
    /// Why the block never comes to its end, if it only creates an exception for a failed check
    pub failure: Option<Failure>,
    /// The copy of the code to which the block belongs: zero without exceptions, otherwise one more than the number of the handler
    pub context: usize,
    /// Whether there can be an exception at the end of the block, and where it leads in this function
    pub throws: bool,
    pub pad: Option<usize>,
    /// The same block in the code around the `try` statement of the handler
    pub outside: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Null or an index which is too large
    Check,
    Cast,
}

/// Changes of the code which make it easier to read
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlowChange {
    /// The functions whose code is used instead of calls
    pub spliced: BTreeSet<u64>,
    /// The blocks of which each one that leads to them gets its own copy
    pub duplicated: Vec<u64>,
}

/// The code of a method, with the functions which were put into it, as connected blocks.
pub struct Flow {
    pub code: Vec<Instruction>,
    pub blocks: Vec<CodeBlock>,
    /// The targets of jumps through tables, by the address of the jump
    pub tables: HashMap<u64, Vec<u64>>,
    /// The other instructions for them. The one which loads the distance has the register with the number.
    pub table_parts: HashMap<u64, Option<Reg>>,
    /// The blocks which can be reached, each one after those which lead to it, except for loops
    pub order: Vec<usize>,
    /// The count of instructions which belong to the method itself
    own: usize,
    /// Where the other instructions come from
    pub sites: Vec<Site>,
    pub handlers: Vec<HandlerCode>,
    /// The first blocks after exceptions, and the number which tells them what kind of exception it is
    pub selectors: HashMap<usize, i64>,
    /// Why some of the handlers are missing
    pub problem: Option<&'static str>,
}

/// The registers which an instruction reads
pub fn read(op: &Op, results: Registers) -> Registers {
    let bit = |r: Reg| if r == ZR { 0 } else { 1 << r };
    let operand = |m: &Operand| match *m {
        Operand::Register(r) | Operand::Shifted(r, ..) | Operand::Extended(r, ..) => bit(r),
        Operand::Number(_) => 0,
    };
    let at = |place: &Place| if let Place::Index(m) = place { operand(m) } else { 0 };
    match op {
        Op::Nop | Op::Unknown(_) | Op::Set { .. } | Op::Address { .. } | Op::ThreadPointer(_) => 0,
        Op::FpSet { .. } | Op::FpZero(_) | Op::Branch(_) | Op::BranchIf(..) => 0,
        Op::Alu { n, m, .. } => bit(*n) | operand(m),
        Op::SetPart { d, .. } => bit(*d),
        Op::Bits { n, .. } => bit(*n),
        Op::InsertBits { d, n, .. } => bit(*d) | bit(*n),
        Op::Join { n, m, .. } | Op::Select { n, m, .. } | Op::Divide { n, m, .. } | Op::Shift { n, m, .. } => bit(*n) | bit(*m),
        Op::MultiplyAdd { n, m, a, .. } | Op::Fp3 { n, m, a, .. } => bit(*n) | bit(*m) | bit(*a),
        Op::MultiplyHigh { n, m, .. } | Op::Fp2 { n, m, .. } | Op::FpSelect { n, m, .. } => bit(*n) | bit(*m),
        Op::Load { base, place, .. } => bit(*base) | at(place),
        Op::Store { d, second, base, place, .. } => bit(*d) | second.map_or(0, bit) | bit(*base) | at(place),
        Op::LoadLane { d, base, lane, .. } => bit(*base) | if lane.is_some() { bit(*d) } else { 0 },
        Op::StoreLane { d, base, .. } => bit(*d) | bit(*base),
        Op::BranchZero { d, .. } | Op::BranchBit { d, .. } => bit(*d),
        Op::BranchTo(r) | Op::CallTo(r) => bit(*r) | ARGUMENTS,
        Op::Call(_) => ARGUMENTS,
        Op::Return => results,
        Op::CompareIf { n, m, .. } => bit(*n) | operand(m),
        Op::FpCompareIf { n, m, .. } => bit(*n) | bit(*m),
        Op::ToFp { n, .. } | Op::FromFp { n, .. } | Op::IntToFp { n, .. } | Op::FpToInt { n, .. } | Op::Fp1 { n, .. } => bit(*n),
        Op::FpCompare { n, m, .. } => bit(*n) | m.map_or(0, bit),
        Op::VectorMove { n, .. } => bit(*n),
        Op::Vector { op, d, n, m, .. } => {
            let keeps = matches!(
                op,
                VectorOp::InsertLane(..)
                    | VectorOp::Insert(_)
                    | VectorOp::InsertLane64(..)
                    | VectorOp::MultiplyAdd
                    | VectorOp::MultiplySubtract
                    | VectorOp::Choose
                    | VectorOp::InsertIf
                    | VectorOp::InsertUnless
            );
            bit(*n) | bit(*m) | if keeps { bit(*d) } else { 0 }
        }
    }
}

/// The registers which have another value after an instruction
pub fn changed(op: &Op) -> Registers {
    let mut result = written(op).map_or(0, |d| 1 << d);
    match op {
        Op::Load { second: Some(second), .. } if *second != ZR => result |= 1 << second,
        Op::Call(_) | Op::CallTo(_) => return CHANGED,
        Op::Unknown(registers) => return *registers,
        _ => {}
    }
    if let Op::Load { base, place: Place::Before(_) | Place::After(_), .. }
    | Op::Store { base, place: Place::Before(_) | Place::After(_), .. } = op
    {
        result |= 1 << base;
    }
    result
}

fn is_jump(op: &Op) -> bool {
    matches!(op, Op::Branch(_) | Op::BranchIf(..) | Op::BranchZero { .. } | Op::BranchBit { .. } | Op::BranchTo(_) | Op::Return)
}

impl Program {
    /// Whether a function uses the value of a register at its start. The compiler does not pass arguments which are not used.
    pub fn reads_argument(&self, function: u64, register: Reg) -> bool {
        let key = (function, register);
        if let Some(known) = self.read_arguments.read().ok().and_then(|r| r.get(&key).copied()) {
            return known;
        }
        let result = self.find_read(function, register, 0);
        if let Ok(mut known) = self.read_arguments.write() {
            known.insert(key, result);
        }
        result
    }

    fn find_read(&self, function: u64, register: Reg, depth: u32) -> bool {
        const MAX_DEPTH: u32 = 3;
        const MAX_LENGTH: usize = 512;
        if depth > MAX_DEPTH {
            return true;
        }
        let helpers = &self.helpers;
        let code = self.instructions(function, MAX_LENGTH);
        let mut seen = vec![false; code.len()];
        let mut open = vec![0];
        while let Some(mut index) = open.pop() {
            loop {
                if index >= code.len() {
                    return true;
                }
                if std::mem::replace(&mut seen[index], true) {
                    break;
                }
                let op = &code[index].op;
                let place = |target: u64| target.checked_sub(function).map(|d| (d / 4) as usize).filter(|i| *i < code.len());
                index += 1;
                match *op {
                    Op::Unknown(_) | Op::BranchTo(_) | Op::CallTo(_) => return true,
                    Op::Return => break,
                    Op::Call(target) => {
                        let count = if helpers.is_check_failure(target) {
                            0
                        } else if helpers.load_metadata.contains(&target) || helpers.init_class.contains(&target) {
                            1
                        } else {
                            Reg::MAX
                        };
                        // The register has another value after the call.
                        if register < count && self.find_read(target, register, depth + 1) {
                            return true;
                        }
                        break;
                    }
                    Op::Branch(target) => match place(target) {
                        Some(next) => index = next,
                        None if self.find_read(target, register, depth + 1) => return true,
                        None => break,
                    },
                    _ if read(op, 0) >> register & 1 != 0 => return true,
                    Op::BranchIf(_, target) | Op::BranchZero { target, .. } | Op::BranchBit { target, .. } => match place(target) {
                        Some(next) => open.push(next),
                        None => return true,
                    },
                    _ if changed(op) >> register & 1 != 0 => break,
                    _ => {}
                }
            }
        }
        false
    }

    /// Whether a function never returns, because it throws an exception
    pub fn never_returns(&self, address: u64) -> bool {
        let helpers = &self.helpers;
        if helpers.is_check_failure(address) || helpers.raise_cast.contains(&address) || helpers.raise.contains(&address) {
            return true;
        }
        if !self.methods_at(address).is_empty() {
            return false;
        }
        if let Some(name) = self.import(address) {
            return matches!(name, "__cxa_throw" | "__cxa_rethrow" | "_Unwind_Resume" | "_ZSt9terminatev");
        }
        // Small functions which only create an exception
        let code = self.instructions(address, 24);
        let is_entry = |op: &Op| matches!(op, Op::Store { place: Place::Before(_), base: SP, .. });
        if !code.first().is_some_and(|i| is_entry(&i.op)) {
            return false;
        }
        let mut has_call = false;
        for instruction in &code[1..] {
            match instruction.op {
                Op::Call(target) if helpers.raise.contains(&target) => return true,
                Op::Call(_) => has_call = true,
                Op::Unknown(_) => return has_call,
                ref op if is_entry(op) => return has_call,
                ref op if is_jump(op) => return false,
                _ => {}
            }
        }
        false
    }
}

impl Flow {
    pub fn new(program: &Program, address: u64, results: Registers, change: &FlowChange) -> Self {
        let mut code = program.function(address);
        let (tables, table_parts) = find_tables(program, &code);
        let own = code.len();
        let sites = if change.spliced.is_empty() || own == 0 { Vec::new() } else { splice(program, &mut code, &change.spliced) };
        let mut result = Self {
            tables,
            table_parts,
            code,
            blocks: Vec::new(),
            order: Vec::new(),
            own,
            sites,
            handlers: Vec::new(),
            selectors: HashMap::new(),
            problem: None,
        };
        let calls = program.il2cpp.binary.call_sites(address).unwrap_or_default();
        let mut pads: Vec<usize> = calls.iter().filter(|s| s.landing_pad != 0).filter_map(|s| result.index_of(s.landing_pad)).collect();
        pads.dedup();
        let has_pads = !pads.is_empty();
        result.split(program, pads);
        result.find_failures(program);
        if has_pads {
            result.add_handlers(program, &calls);
        }
        change.duplicated.iter().for_each(|address| result.duplicate(*address));
        result.find_live(results);
        result.sort();
        result
    }

    pub fn index_of(&self, address: u64) -> Option<usize> {
        let (first, start, end) =
            if address >= SPLICED { (SPLICED, self.own, self.code.len()) } else { (self.code.first()?.address, 0, self.own) };
        let index = start + (address.checked_sub(first)? / 4) as usize;
        (index < end).then_some(index)
    }

    /// The block at an address which follows another one
    pub fn target(&self, block: usize, address: u64) -> usize {
        let targets = &self.blocks[block].targets;
        targets.iter().copied().find(|t| self.code[self.blocks[*t].start].address == address).unwrap_or(block)
    }

    /// Creates a copy of a block for each block which leads to it.
    fn duplicate(&mut self, address: u64) {
        const MAX_LENGTH: usize = 60;
        const MAX_COPIES: usize = 24;
        const MAX_BLOCKS: usize = 1500;
        let has_address = |b: &CodeBlock| self.code[b.start].address == address && b.end - b.start <= MAX_LENGTH;
        let originals: Vec<usize> = (0..self.blocks.len()).filter(|b| has_address(&self.blocks[*b])).collect();
        for original in originals {
            let before: Vec<usize> = (0..self.blocks.len()).filter(|b| self.blocks[*b].targets.contains(&original)).collect();
            // Copies of copies grow without an end if there are many such blocks one after the other.
            if before.len() > MAX_COPIES || self.blocks.len() + before.len() > MAX_BLOCKS {
                continue;
            }
            for &other in before.iter().skip(usize::from(original != 0)) {
                let copy = self.blocks.len();
                let block = self.blocks[original].clone();
                self.blocks.push(block);
                let targets = if other == original { copy } else { other };
                for block in [other, targets] {
                    self.blocks[block].targets.iter_mut().filter(|t| **t == original).for_each(|t| *t = copy);
                }
            }
        }
    }

    /// Where the instruction with an address comes from, if it does not belong to the method itself
    /// Whether the code of another function replaced a call here
    pub fn is_call_site(&self, address: u64) -> bool {
        self.sites.iter().any(|s| s.call == address)
    }

    /// The call for which an instruction was put into the method, or nothing if the instruction belongs to the method.
    pub fn site(&self, address: u64) -> Option<&Site> {
        let index = self.index_of(address).filter(|i| *i >= self.own)?;
        self.sites.iter().rev().find(|s| s.start <= index)
    }

    /// Finds the blocks. If exceptions can lead to some places, each call is at the end of its block.
    fn split(&mut self, program: &Program, pads: Vec<usize>) {
        let is_last = |op: &Op| matches!(op, Op::Call(t) if program.never_returns(*t));
        let is_call = |op: &Op| !pads.is_empty() && matches!(op, Op::Call(_) | Op::CallTo(_));
        let ends = |op: &Op| is_jump(op) || is_call(op) || is_last(op);
        let mut starts: BTreeSet<usize> = pads.iter().copied().chain([0]).collect();
        let mut seen = vec![false; self.code.len()];
        let mut open: Vec<usize> = starts.iter().copied().collect();
        let mut targets_of: HashMap<usize, Vec<usize>> = HashMap::new();
        while let Some(start) = open.pop() {
            let mut index = start;
            while index < self.code.len() && !std::mem::replace(&mut seen[index], true) {
                let Instruction { address, op } = self.code[index];
                if ends(&op) {
                    let place = |target: u64| self.index_of(target);
                    let next = Some(index + 1).filter(|n| *n < self.code.len());
                    let targets: Vec<usize> = match op {
                        Op::Branch(target) => place(target).into_iter().collect(),
                        Op::BranchIf(Condition::Always, target) => place(target).into_iter().collect(),
                        Op::BranchIf(_, target) | Op::BranchZero { target, .. } | Op::BranchBit { target, .. } => {
                            place(target).into_iter().chain(next).collect()
                        }
                        Op::Call(_) | Op::CallTo(_) if !is_last(&op) => next.into_iter().collect(),
                        Op::BranchTo(_) => self.tables.get(&address).into_iter().flatten().filter_map(|t| place(*t)).collect(),
                        _ => Vec::new(),
                    };
                    starts.extend(targets.iter().copied());
                    open.extend(targets.iter().copied());
                    targets_of.insert(index, targets);
                    break;
                }
                index += 1;
            }
        }
        let starts: Vec<usize> = starts.into_iter().collect();
        let number: HashMap<usize, usize> = starts.iter().enumerate().map(|(n, s)| (*s, n)).collect();
        for (block, &start) in starts.iter().enumerate() {
            let limit = starts.get(block + 1).copied().unwrap_or(self.code.len());
            let mut end = start;
            let mut targets = None;
            while end < limit {
                end += 1;
                if let Some(found) = targets_of.get(&(end - 1)) {
                    targets = Some(found.iter().map(|t| number[t]).collect());
                    break;
                }
            }
            let targets = targets.unwrap_or_else(|| number.get(&end).copied().into_iter().collect());
            self.blocks.push(CodeBlock {
                start,
                end,
                targets,
                live: 0,
                failure: None,
                context: 0,
                throws: false,
                pad: None,
                outside: None,
            });
        }
    }

    fn find_failures(&mut self, program: &Program) {
        for block in &mut self.blocks {
            for instruction in &self.code[block.start..block.end] {
                match instruction.op {
                    Op::Call(target) | Op::Branch(target) if program.helpers.is_check_failure(target) => {
                        block.failure = Some(Failure::Check);
                    }
                    Op::Call(target) | Op::Branch(target) if program.helpers.raise_cast.contains(&target) => {
                        block.failure = Some(Failure::Cast);
                    }
                    // The registers are only saved here if nothing else needs that.
                    Op::Store { base: SP, place: Place::Before(_), .. } => {}
                    Op::Call(_) | Op::CallTo(_) | Op::Store { .. } => break,
                    _ => {}
                }
            }
        }
        // The stack is checked before a method is left, also in front of these functions.
        let is_stack_check = |block: &CodeBlock| {
            self.code[block.start..block.end]
                .iter()
                .any(|i| matches!(i.op, Op::Call(target) if program.import(target) == Some("__stack_chk_fail")))
        };
        let stack_checks: Vec<bool> = self.blocks.iter().map(is_stack_check).collect();
        // Blocks which only lead to one of these
        for _ in 0..4 {
            for index in 0..self.blocks.len() {
                let mut targets = self.blocks[index].targets.iter().filter(|t| !stack_checks[**t]);
                if let (Some(next), None, None) = (targets.next(), targets.next(), self.blocks[index].failure)
                    && let Some(failure) = self.blocks[*next].failure
                    && self.code[self.blocks[index].start..self.blocks[index].end]
                        .iter()
                        .all(|i| !matches!(i.op, Op::Call(_) | Op::CallTo(_) | Op::Store { .. }))
                {
                    self.blocks[index].failure = Some(failure);
                }
            }
        }
    }

    fn find_live(&mut self, results: Registers) {
        let summary: Vec<(Registers, Registers)> = self
            .blocks
            .iter()
            .map(|block| {
                let (mut used, mut set) = (0, 0);
                for instruction in &self.code[block.start..block.end] {
                    used |= read(&instruction.op, results) & !set;
                    if let Op::Branch(target) = instruction.op
                        && self.index_of(target).is_none()
                    {
                        used |= ARGUMENTS & !set;
                    }
                    set |= changed(&instruction.op);
                }
                (used, set)
            })
            .collect();
        loop {
            let mut has_changed = false;
            for index in (0..self.blocks.len()).rev() {
                let after = self.blocks[index].targets.iter().fold(0, |all, &t| all | self.blocks[t].live);
                let after = after | self.blocks[index].pad.map_or(0, |p| self.blocks[p].live & KEPT);
                let live = summary[index].0 | after & !summary[index].1 | 1 << SP;
                has_changed |= live != self.blocks[index].live;
                self.blocks[index].live = live;
            }
            if !has_changed {
                break;
            }
        }
    }

    fn sort(&mut self) {
        let mut seen = vec![false; self.blocks.len()];
        let mut open = vec![(0, 0)];
        seen[0] = true;
        while let Some((block, next)) = open.last_mut() {
            // The last target comes first, so that the code before a jump stays before its target.
            let CodeBlock { targets, pad, outside, .. } = &self.blocks[*block];
            if let Some(&target) = outside.iter().chain(pad).chain(targets).nth(*next) {
                *next += 1;
                if !std::mem::replace(&mut seen[target], true) {
                    open.push((target, 0));
                }
            } else {
                self.order.push(*block);
                open.pop();
            }
        }
        self.order.reverse();
    }
}

/// Finds jumps to one of several places, for which there is a table with distances.
pub fn find_tables(program: &Program, code: &[Instruction]) -> (HashMap<u64, Vec<u64>>, HashMap<u64, Option<Reg>>) {
    let (mut tables, mut parts) = (HashMap::new(), HashMap::new());
    for (index, instruction) in code.iter().enumerate() {
        if let Op::BranchTo(register) = instruction.op
            && let Some(table) = read_table(program, code, index, register)
        {
            tables.insert(instruction.address, table.targets);
            parts.insert(code[table.load].address, Some(table.index));
            parts.insert(code[table.sum].address, None);
        }
    }
    (tables, parts)
}

struct Table {
    load: usize,
    sum: usize,
    index: Reg,
    targets: Vec<u64>,
}

fn last_write(code: &[Instruction], before: usize, register: Reg) -> Option<usize> {
    for index in (before.saturating_sub(MAX_DISTANCE)..before).rev() {
        let op = &code[index].op;
        if is_jump(op) || matches!(op, Op::Call(_) | Op::CallTo(_)) {
            return None;
        }
        if changed(op) >> register & 1 != 0 {
            return Some(index);
        }
    }
    None
}

fn address_in(code: &[Instruction], before: usize, mut register: Reg) -> Option<u64> {
    let mut offset = 0;
    for instruction in code[..before].iter().rev() {
        if changed(&instruction.op) >> register & 1 == 0 {
            continue;
        }
        match instruction.op {
            Op::Address { value, .. } => return Some(value.wrapping_add_signed(offset)),
            Op::Alu { op: Alu::Add, flags: false, n, m: Operand::Number(number), .. } => {
                offset += number;
                register = n;
            }
            _ => return None,
        }
    }
    None
}

fn read_table(program: &Program, code: &[Instruction], jump: usize, register: Reg) -> Option<Table> {
    let sum = last_write(code, jump, register)?;
    let Op::Alu { op: Alu::Add, wide: true, flags: false, n, m, .. } = code[sum].op else { return None };
    let (m, shift) = match m {
        Operand::Register(m) => (m, 0),
        Operand::Shifted(m, Shift::Left, by) | Operand::Extended(m, _, _, by) => (m, by),
        _ => return None,
    };
    let entry = |register: Reg| {
        last_write(code, sum, register)
            .filter(|&i| matches!(code[i].op, Op::Load { size: 1 | 2 | 4, second: None, place: Place::Index(_), d, .. } if d < SP))
    };
    let (load, start) = match entry(m) {
        Some(load) => (load, n),
        None => (entry(n).filter(|_| shift == 0)?, m),
    };
    let start = address_in(code, sum, start)?;
    let Op::Load { size, signed, base, place: Place::Index(index), .. } = code[load].op else { return None };
    let table = address_in(code, load, base)?;
    let (index, scale) = match index {
        Operand::Register(r) => (r, 0),
        Operand::Shifted(r, Shift::Left, by) | Operand::Extended(r, _, _, by) => (r, by),
        _ => return None,
    };
    if 1 << scale != size {
        return None;
    }
    let count = count_of(code, load, index)?;
    let bytes = program.il2cpp.binary.bytes(table, count as usize * usize::from(size)).ok()?;
    let (first, last) = (code.first()?.address, code.last()?.address);
    let targets: Option<Vec<u64>> = bytes
        .chunks_exact(size.into())
        .map(|entry| {
            let mut value = [0; 8];
            value[..entry.len()].copy_from_slice(entry);
            let unused = 64 - u32::from(size) * 8;
            let bits = i64::from_le_bytes(value) << unused;
            let distance = if signed.is_some() { bits >> unused } else { (bits as u64 >> unused) as i64 };
            let target = start.wrapping_add_signed(distance << shift);
            (target >= first && target <= last && target & 3 == 0).then_some(target)
        })
        .collect();
    Some(Table { load, sum, index, targets: targets? })
}

/// How many entries of a table are used, from the comparison in front of it
fn count_of(code: &[Instruction], load: usize, mut index: Reg) -> Option<i64> {
    for place in (load.saturating_sub(MAX_DISTANCE).max(1)..load).rev() {
        let op = &code[place].op;
        if let Op::BranchIf(condition, _) = op {
            for compare in code[place.saturating_sub(6)..place].iter().rev() {
                if let Op::Alu { op: Alu::Subtract, wide: false, flags: true, d: ZR, n, m: Operand::Number(limit) } = compare.op {
                    let count = match condition {
                        Condition::Higher | Condition::LowerOrSame => limit + 1,
                        Condition::CarrySet | Condition::CarryClear => limit,
                        _ => return None,
                    };
                    return (n == index && count > 0 && count <= MAX_TABLE).then_some(count);
                }
            }
            return None;
        }
        if changed(op) >> index & 1 != 0 {
            index = match op {
                Op::Alu { op: Alu::Or, n: ZR, m: Operand::Register(m), .. } => *m,
                other => moved(other)?.1,
            };
        }
    }
    None
}
