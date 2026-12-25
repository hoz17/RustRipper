//! Finds the functions of IL2CPP itself. They have no names, but the generated code uses each of them in its own way.

use std::collections::{HashMap, HashSet};

use rayon::prelude::*;

use super::decoder::*;
use super::program::{Program, Usage, class};
use crate::model::*;

const MAX_METHODS: usize = 6000;
const MIN_VOTES: u32 = 3;

type Votes = HashMap<u64, u32>;
type Functions = HashSet<u64>;

/// The addresses of the functions of IL2CPP, by what they do.
#[derive(Clone, Debug, Default)]
pub struct Helpers {
    /// Loads the values which a method needs
    pub load_metadata: Functions,
    /// Runs a static constructor
    pub init_class: Functions,
    /// Tells the garbage collector about a changed reference
    pub write_barrier: Functions,
    pub new_object: Functions,
    pub new_array: Functions,
    pub raise_null: Functions,
    pub raise_range: Functions,
    pub raise_cast: Functions,
    pub raise: Functions,
    pub find_interface: Functions,
    pub is_instance: Functions,
    pub cast: Functions,
    pub compare_exchange: Functions,
    pub make_box: Functions,
    /// The table with the classes of the most important types, and the offset of each class
    pub default_classes: Option<u64>,
    /// Where the number of interfaces is in a class
    pub interface_count: i64,
}

impl Helpers {
    /// Whether a function throws the exception for null or for an index which is too large. C# has these checks without code.
    pub fn is_check_failure(&self, address: u64) -> bool {
        self.raise_null.contains(&address) || self.raise_range.contains(&address)
    }
}

/// What is known about a register
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Kind {
    #[default]
    Unknown,
    Absolute(u64),
    /// The address of a value from the metadata
    Usage(u64),
    Class(u64),
    ArrayClass,
    OtherValue,
    /// Another register at that time, and an offset
    Field(u32, i64),
    Result,
    Stack(i64),
    Global(u64),
    GlobalField(u64, i64),
}

#[derive(Clone, Copy, Debug, Default)]
struct Known {
    kind: Kind,
    version: u32,
}

#[derive(Clone, Copy)]
struct TypeCheck {
    function: u64,
    is_tested: bool,
    /// The function which is called if the result is null
    failure: u64,
}

/// A call with a class from the table of important types
#[derive(Clone, Copy)]
struct DefaultClass {
    function: u64,
    table: u64,
    offset: i64,
    size: u8,
    is_float: bool,
}

#[derive(Default)]
struct Found {
    calls: Votes,
    metadata: Votes,
    class_init: Votes,
    barrier: Votes,
    object: Votes,
    array: Votes,
    null: Votes,
    range: Votes,
    interface: Votes,
    interface_offsets: HashMap<(u64, i64), u32>,
    checks: Vec<TypeCheck>,
    exchange: Votes,
    class_calls: Functions,
    raise: Votes,
    boxes: Votes,
    default_boxes: Vec<DefaultClass>,
}

fn merge(into: &mut Votes, other: Votes) {
    for (address, count) in other {
        *into.entry(address).or_default() += count;
    }
}

impl Found {
    fn add(mut self, other: Self) -> Self {
        merge(&mut self.calls, other.calls);
        merge(&mut self.metadata, other.metadata);
        merge(&mut self.class_init, other.class_init);
        merge(&mut self.barrier, other.barrier);
        merge(&mut self.object, other.object);
        merge(&mut self.array, other.array);
        merge(&mut self.null, other.null);
        merge(&mut self.range, other.range);
        merge(&mut self.interface, other.interface);
        merge(&mut self.exchange, other.exchange);
        merge(&mut self.raise, other.raise);
        merge(&mut self.boxes, other.boxes);
        for (key, count) in other.interface_offsets {
            *self.interface_offsets.entry(key).or_default() += count;
        }
        self.checks.extend(other.checks);
        self.class_calls.extend(other.class_calls);
        self.default_boxes.extend(other.default_boxes);
        self
    }

    /// The functions which are used like this most of the time
    fn winners(&self, votes: &Votes, share: f64) -> Functions {
        let is_winner = |address: u64, count: u32| {
            count >= MIN_VOTES && self.calls.get(&address).is_some_and(|&total| f64::from(count) >= f64::from(total) * share)
        };
        votes.iter().filter(|&(&a, &c)| is_winner(a, c)).map(|(a, _)| *a).collect()
    }
}

/// The most common function, if most votes are for it
fn top(votes: &Votes, exclude: &Functions) -> Functions {
    let rest = || votes.iter().filter(|(a, _)| !exclude.contains(a));
    let total: u32 = rest().map(|(_, c)| c).sum();
    rest().max_by_key(|&(a, c)| (*c, *a)).filter(|(_, c)| **c >= MIN_VOTES && **c >= total / 2).map(|(a, _)| *a).into_iter().collect()
}

/// Finds the functions by how the methods of the game use them.
pub fn find(program: &Program) -> Helpers {
    let methods: Vec<u64> = program.il2cpp.method_addresses.iter().copied().filter(|a| *a != 0).collect();
    // Methods of all assemblies, not only of the first ones
    let step = (methods.len() / MAX_METHODS).max(1);
    let sample: Vec<u64> = methods.into_iter().step_by(step).collect();
    let found = sample.par_iter().map(|&address| scan(program, &program.function(address))).reduce(Found::default, Found::add);
    let mut result = Helpers {
        load_metadata: found.winners(&found.metadata, 0.9),
        init_class: found.winners(&found.class_init, 0.3),
        new_object: found.winners(&found.object, 0.3),
        new_array: found.winners(&found.array, 0.8),
        raise_null: top(&found.null, &Functions::new()),
        find_interface: found.winners(&found.interface, 0.9),
        compare_exchange: found.winners(&found.exchange, 0.3),
        raise: top(&found.raise, &Functions::new()),
        ..Default::default()
    };
    result.raise_range = top(&found.range, &result.raise_null);
    let mut barriers: Vec<(u32, u64)> = found.barrier.iter().map(|(a, c)| (*c, *a)).collect();
    barriers.sort_unstable_by(|a, b| b.cmp(a));
    if let Some(&(count, address)) = barriers.first()
        && count >= 20
        && barriers.get(1).is_none_or(|second| count >= 5 * second.0)
    {
        result.write_barrier.insert(address);
    }
    find_boxes(&found, &mut result);
    // Before the search for an interface, the number of interfaces is tested.
    let lookup = result.find_interface.iter().next().copied();
    let offset = lookup.filter(|_| result.find_interface.len() == 1).and_then(|lookup| {
        let offsets = found.interface_offsets.iter().filter(|(key, _)| key.0 == lookup);
        offsets.max_by_key(|(_, count)| **count).filter(|(_, count)| f64::from(**count) >= f64::from(found.interface[&lookup]) * 0.9)
    });
    match offset {
        Some((&(_, offset), _)) => result.interface_count = offset,
        None => result.find_interface.clear(),
    }
    // Each function has only one meaning, and methods of the game have none.
    let mut seen = Functions::new();
    for set in [
        &mut result.load_metadata,
        &mut result.init_class,
        &mut result.write_barrier,
        &mut result.new_object,
        &mut result.new_array,
        &mut result.raise_null,
        &mut result.raise_range,
        &mut result.find_interface,
        &mut result.compare_exchange,
        &mut result.raise,
        &mut result.make_box,
    ] {
        set.retain(|&address| program.methods_at(address).is_empty() && seen.insert(address));
    }
    for &address in &found.class_calls {
        if !seen.contains(&address) && program.is_class_check(address) {
            result.init_class.insert(address);
            seen.insert(address);
        }
    }
    find_type_checks(program, &found, &mut result, &mut seen);
    add_copies(program, &mut result, &mut seen);
    result
}

fn find_boxes(found: &Found, result: &mut Helpers) {
    let Some((&function, &count)) = found.boxes.iter().max_by_key(|(a, c)| (**c, **a)) else { return };
    let calls: Vec<&DefaultClass> = found.default_boxes.iter().filter(|c| c.function == function).collect();
    if count < MIN_VOTES || f64::from(count + calls.len() as u32) < f64::from(found.calls[&function]) * 0.5 {
        return;
    }
    result.make_box.insert(function);
    let mut tables: HashMap<u64, Vec<&DefaultClass>> = HashMap::new();
    for call in &calls {
        tables.entry(call.table).or_default().push(call);
    }
    let Some((&table, uses)) = tables.iter().max_by_key(|(_, uses)| uses.len()) else { return };
    // The order of the classes could be different in another version. Then the sizes of the values are wrong.
    let fitting = uses.iter().filter(|c| default_class_shape(c.offset) == Some((c.size, c.is_float))).count();
    if uses.len() >= MIN_VOTES as usize && uses.len() * 10 >= calls.len() * 9 && fitting * 10 >= uses.len() * 9 {
        result.default_classes = Some(table);
    }
}

/// The classes in the table `il2cpp_defaults`, whose names never changed their order
const DEFAULT_CLASSES: [(i64, Primitive); 17] = [
    (0x10, Primitive::Object),
    (0x18, Primitive::U8),
    (0x20, Primitive::Void),
    (0x28, Primitive::Bool),
    (0x30, Primitive::I8),
    (0x38, Primitive::I16),
    (0x40, Primitive::U16),
    (0x48, Primitive::I32),
    (0x50, Primitive::U32),
    (0x58, Primitive::IntPtr),
    (0x60, Primitive::UIntPtr),
    (0x68, Primitive::I64),
    (0x70, Primitive::U64),
    (0x78, Primitive::F32),
    (0x80, Primitive::F64),
    (0x88, Primitive::Char),
    (0x90, Primitive::String),
];

/// The other classes in the table
const MORE_DEFAULT_CLASSES: [(i64, &str, &str); 7] = [
    (0x98, "System", "Enum"),
    (0xa0, "System", "Array"),
    (0xa8, "System", "Delegate"),
    (0xb0, "System", "MulticastDelegate"),
    (0xb8, "System.Runtime.Remoting.Messaging", "AsyncResult"),
    (0xc0, "System.Threading", "ManualResetEvent"),
    (0xe0, "System", "Type"),
];

/// A class in the table by its offset
pub fn default_type(code: &Code, offset: i64) -> Option<Type> {
    if let Some(primitive) = default_class(offset) {
        return Some(Type::Primitive(primitive));
    }
    let (_, namespace, name) = MORE_DEFAULT_CLASSES.iter().find(|(o, ..)| *o == offset)?;
    Some(Type::Class(code.find(None, namespace, name)?))
}

fn default_class(offset: i64) -> Option<Primitive> {
    DEFAULT_CLASSES.iter().find(|(o, _)| *o == offset).map(|(_, p)| *p)
}

fn default_class_shape(offset: i64) -> Option<(u8, bool)> {
    use Primitive::*;
    Some(match default_class(offset)? {
        Bool | U8 | I8 => (1, false),
        Char | I16 | U16 => (2, false),
        I32 | U32 => (4, false),
        I64 | U64 | IntPtr | UIntPtr => (8, false),
        F32 => (4, true),
        F64 => (8, true),
        _ => return None,
    })
}

fn find_type_checks(program: &Program, found: &Found, result: &mut Helpers, seen: &mut Functions) {
    let mut groups: HashMap<u64, Vec<&TypeCheck>> = HashMap::new();
    for check in &found.checks {
        groups.entry(check.function).or_default().push(check);
    }
    for (function, checks) in groups {
        if checks.len() < 5 || seen.contains(&function) {
            continue;
        }
        // A test which leads to an exception for null belongs to the next use of the object.
        let tested = checks.iter().filter(|c| c.is_tested && !result.raise_null.contains(&c.failure)).count();
        if tested * 10 >= checks.len() * 6 {
            result.is_instance.insert(function);
            seen.insert(function);
            let mut failures = Votes::new();
            for check in checks.iter().filter(|c| c.is_tested && c.failure != 0) {
                if !seen.contains(&check.failure) && program.methods_at(check.failure).is_empty() {
                    *failures.entry(check.failure).or_default() += 1;
                }
            }
            let mut failures: Vec<(u32, u64)> = failures.into_iter().map(|(a, c)| (c, a)).collect();
            failures.sort_unstable_by(|a, b| b.cmp(a));
            if let Some(&(count, address)) = failures.first()
                && count >= MIN_VOTES
                && failures.get(1).is_none_or(|second| count >= 5 * second.0)
            {
                result.raise_cast.insert(address);
                seen.insert(address);
            }
        } else if tested * 10 <= checks.len() && is_cast(program, function) {
            result.cast.insert(function);
            seen.insert(function);
        }
    }
}

/// Casts allow null, so this is the first thing which they test.
fn is_cast(program: &Program, function: u64) -> bool {
    for instruction in program.instructions(function, 4) {
        match instruction.op {
            Op::BranchZero { wide: true, d: 0, is_zero: true, .. } => return true,
            Op::Store { .. } | Op::Alu { op: Alu::Add | Alu::Subtract | Alu::Or, .. } => {}
            _ => return false,
        }
    }
    false
}

/// Different parts of the program have their own functions which only jump to the same code.
fn add_copies(program: &Program, result: &mut Helpers, seen: &mut Functions) {
    const DISTANCE: u64 = 0x400;
    let implementation = |mut address: u64| {
        for _ in 0..4 {
            let code: Vec<Op> = program.instructions(address, 5).iter().map(|i| i.op).collect();
            address = match code[..] {
                [Op::Branch(target), ..] => target,
                [Op::Store { .. }, Op::Call(target), other, Op::Load { .. }, Op::Return] if !matches!(other, Op::Call(_)) => target,
                _ => break,
            };
        }
        address
    };
    for set in [&mut result.load_metadata, &mut result.new_object, &mut result.new_array, &mut result.make_box] {
        for helper in set.clone() {
            let target = implementation(helper);
            for address in (helper.saturating_sub(DISTANCE)..=helper + DISTANCE).step_by(4) {
                if !seen.contains(&address) && matches!(program.op(address), Op::Branch(_)) && implementation(address) == target {
                    set.insert(address);
                    seen.insert(address);
                }
            }
        }
    }
}

/// The register which an instruction writes, except for the changes of base registers
pub fn written(op: &Op) -> Option<Reg> {
    match *op {
        Op::Alu { d, .. }
        | Op::Set { d, .. }
        | Op::SetPart { d, .. }
        | Op::Address { d, .. }
        | Op::Bits { d, .. }
        | Op::InsertBits { d, .. }
        | Op::Join { d, .. }
        | Op::Select { d, .. }
        | Op::Divide { d, .. }
        | Op::Shift { d, .. }
        | Op::MultiplyAdd { d, .. }
        | Op::MultiplyHigh { d, .. }
        | Op::Load { d, .. }
        | Op::LoadLane { d, .. }
        | Op::ThreadPointer(d)
        | Op::ToFp { d, .. }
        | Op::FromFp { d, .. }
        | Op::IntToFp { d, .. }
        | Op::FpToInt { d, .. }
        | Op::Fp1 { d, .. }
        | Op::Fp2 { d, .. }
        | Op::Fp3 { d, .. }
        | Op::FpSelect { d, .. }
        | Op::FpSet { d, .. }
        | Op::FpZero(d)
        | Op::VectorMove { d, .. }
        | Op::Vector { d, .. } => Some(d).filter(|d| *d != ZR),
        _ => None,
    }
}

/// `d = m`
pub fn moved(op: &Op) -> Option<(Reg, Reg)> {
    match *op {
        Op::Alu { op: Alu::Or, wide: true, flags: false, d, n: ZR, m: Operand::Register(m) } if m != ZR => Some((d, m)),
        _ => None,
    }
}

struct Scanner<'a> {
    program: &'a Program,
    code: &'a [Instruction],
    registers: [Known; REGISTER_COUNT],
    version: u32,
}

impl Scanner<'_> {
    fn set(&mut self, register: Reg, kind: Kind) {
        if !matches!(register, ZR | SP) {
            self.version += 1;
            self.registers[register as usize] = Known { kind, version: self.version };
        }
    }

    fn at(&self, address: u64) -> Option<usize> {
        let start = self.code.first()?.address;
        let index = (address.checked_sub(start)? / 4) as usize;
        (index < self.code.len()).then_some(index)
    }

    fn call_at(&self, address: u64) -> Option<u64> {
        match self.code[self.at(address)?].op {
            Op::Call(target) => Some(target),
            _ => None,
        }
    }

    fn class(&self, place: u64) -> Option<Type> {
        match self.program.usage(place) {
            Some(Usage::Class(of)) => Some(of),
            _ => None,
        }
    }

    /// `if (!class->is_ready) init(class)`
    fn is_class_init(&self, call: usize) -> bool {
        for back in 1..=3.min(call) {
            match self.code[call - back].op {
                Op::BranchZero { d, is_zero, target, .. } if target == self.code[call].address + 4 => {
                    let before = call - back;
                    return !is_zero
                        && self.code[before.saturating_sub(4)..before].iter().any(|i| {
                            matches!(i.op, Op::Load { size: 4, d: loaded, second: None, place: Place::Offset(at), .. }
                                if loaded == d && class::IS_READY.contains(&at))
                        });
                }
                Op::Alu { op: Alu::Or | Alu::Add, .. } | Op::Load { .. } => {}
                _ => return false,
            }
        }
        false
    }

    /// Whether the result of a call is compared with null, and what is called then
    fn null_test(&self, call: usize) -> (bool, u64) {
        let mut copies: u64 = 1;
        let has = |copies: u64, register: Reg| register < 32 && copies & 1 << register != 0;
        for index in call + 1..(call + 4).min(self.code.len()) {
            let instruction = &self.code[index];
            if let Op::BranchZero { wide: true, d, is_zero, target } = instruction.op
                && has(copies, d)
            {
                let path = if is_zero { target } else { instruction.address + 4 };
                let mut failure = 0;
                if let Some(start) = self.at(path) {
                    for next in &self.code[start..(start + 4).min(self.code.len())] {
                        match next.op {
                            Op::Call(function) => {
                                failure = function;
                                break;
                            }
                            Op::Alu { op: Alu::Or, .. } | Op::Set { .. } | Op::Load { .. } => {}
                            _ => break,
                        }
                    }
                }
                return (true, failure);
            }
            if let Some((d, m)) = moved(&instruction.op).filter(|(d, m)| *d < 32 && has(copies, *m)) {
                let _ = m;
                copies |= 1 << d;
                continue;
            }
            if is_jump(&instruction.op) {
                break;
            }
            if let Some(d) = written(&instruction.op).filter(|d| *d < 32) {
                copies &= !(1 << d);
            }
        }
        (false, 0)
    }

    /// The number of interfaces is loaded and tested before the search in the list of interfaces.
    fn interface_search(&self, load: usize) -> Option<u64> {
        let register = written(&self.code[load].op)?;
        for index in load + 1..(load + 5).min(self.code.len()) {
            let instruction = &self.code[index];
            if let Op::BranchZero { d, is_zero, target, .. } = instruction.op
                && d == register
            {
                let start = self.at(if is_zero { target } else { instruction.address + 4 })?;
                for next in &self.code[start..(start + 7).min(self.code.len())] {
                    match next.op {
                        Op::Call(function) => return Some(function),
                        ref op if is_jump(op) => return None,
                        _ => {}
                    }
                }
                return None;
            }
            if written(&instruction.op) == Some(register) || is_jump(&instruction.op) {
                return None;
            }
        }
        None
    }
}

fn is_jump(op: &Op) -> bool {
    matches!(
        op,
        Op::Branch(_)
            | Op::BranchIf(..)
            | Op::BranchZero { .. }
            | Op::BranchBit { .. }
            | Op::BranchTo(_)
            | Op::Call(_)
            | Op::CallTo(_)
            | Op::Return
    )
}

/// `do { old = value; … } while (compare_exchange(…, old) != old)`
fn is_exchange_loop(code: &[Instruction], call: usize) -> bool {
    let mut comparand = None;
    for instruction in code[call.saturating_sub(4)..call].iter().rev() {
        match moved(&instruction.op) {
            Some((2, m)) => {
                comparand = Some(m);
                break;
            }
            Some(_) => {}
            None => break,
        }
    }
    let Some(comparand) = comparand.filter(|c| (19..=28).contains(c)) else { return false };
    let mut is_compared = false;
    for instruction in &code[call + 1..(call + 6).min(code.len())] {
        match instruction.op {
            Op::Alu { op: Alu::Subtract, wide: true, flags: true, d: ZR, n: 0, m: Operand::Register(m) } if m == comparand => {
                is_compared = true;
            }
            Op::BranchIf(condition, target) => {
                return is_compared && condition == Condition::NotEqual && target < code[call].address;
            }
            ref op if moved(op).is_some() => {}
            _ => return false,
        }
    }
    false
}

fn scan(program: &Program, code: &[Instruction]) -> Found {
    let mut found = Found::default();
    let mut s = Scanner { program, code, registers: [Known::default(); REGISTER_COUNT], version: 0 };
    // The version of the base register and the offset
    let mut last_store = (u32::MAX, 0);
    let mut results: HashMap<u32, u64> = HashMap::new();
    let mut exceptions: HashSet<u32> = HashSet::new();
    let mut stack: HashMap<i64, (u8, bool)> = HashMap::new();
    let vote = |votes: &mut Votes, address: u64| *votes.entry(address).or_default() += 1;
    for index in 0..code.len() {
        let instruction = &code[index];
        match instruction.op {
            Op::Address { d, value } => s.set(d, Kind::Absolute(value)),
            Op::Alu { op: Alu::Add, wide: true, flags: false, d, n, m: Operand::Number(number) } => {
                let source = s.registers[n as usize];
                s.set(
                    d,
                    match source.kind {
                        _ if n == SP => Kind::Stack(number),
                        Kind::Absolute(value) => Kind::Absolute(value.wrapping_add(number as u64)),
                        _ => Kind::Field(source.version, number),
                    },
                );
            }
            ref op if moved(op).is_some() => {
                if let Some((d, m)) = moved(op)
                    && d != SP
                {
                    s.registers[d as usize] = s.registers[m as usize];
                }
            }
            Op::Load { size, d, second: None, base, place, .. } if base != SP && d < V0 => {
                if let (2, Place::Offset(offset)) = (size, place)
                    && let Some(function) = s.interface_search(index)
                {
                    vote(&mut found.interface, function);
                    *found.interface_offsets.entry((function, offset)).or_default() += 1;
                }
                let source = s.registers[base as usize];
                let kind = match (size, place, source.kind) {
                    (8, Place::Offset(offset), Kind::Absolute(value)) => {
                        let place = program.il2cpp.binary.u64(value.wrapping_add(offset as u64)).unwrap_or(0);
                        match program.usage(place) {
                            Some(_) => Kind::Usage(place),
                            None if place != 0 => Kind::Global(place),
                            None => Kind::Unknown,
                        }
                    }
                    (8, Place::Offset(offset), Kind::Global(place)) => Kind::GlobalField(place, offset),
                    (8, Place::Offset(0), Kind::Usage(place)) => match program.usage(place) {
                        Some(Usage::Class(Type::Array(_))) => Kind::ArrayClass,
                        Some(Usage::Class(_)) => Kind::Class(place),
                        _ => Kind::OtherValue,
                    },
                    _ => Kind::Unknown,
                };
                s.set(d, kind);
                if let Place::Before(offset) = place {
                    s.set(base, Kind::Field(source.version, offset));
                }
            }
            Op::Store { size, d, second: None, base: SP, place: Place::Offset(offset) } => {
                stack.insert(offset, (size, d >= V0));
            }
            Op::Store { size: 8, d, second: None, base, place } if d < V0 && base != SP => {
                let version = s.registers[base as usize].version;
                match place {
                    Place::Offset(offset) => last_store = (version, offset),
                    Place::Before(offset) => {
                        last_store = (version, offset);
                        s.set(base, Kind::Field(version, offset));
                    }
                    _ => {}
                }
            }
            Op::Call(target) => {
                vote(&mut found.calls, target);
                if is_exchange_loop(code, index) {
                    vote(&mut found.exchange, target);
                }
                let (first, second) = (s.registers[0], s.registers[1]);
                let methods = program.methods_at(target);
                let is_constructor =
                    !methods.is_empty() && methods.iter().all(|m| &*program.definition(program.target_id(*m)).name == ".ctor");
                if first.version != 0 && exceptions.contains(&first.version) && methods.is_empty() {
                    vote(&mut found.raise, target);
                }
                if first.version != 0
                    && is_constructor
                    && methods.iter().all(|m| program.code.inherits(&Type::Class(program.target_id(*m).owner), "System", "Exception"))
                {
                    exceptions.insert(first.version);
                }
                if let Kind::Class(_) = first.kind {
                    found.class_calls.insert(target);
                }
                if let (Kind::Stack(value), true) = (second.kind, methods.is_empty()) {
                    match first.kind {
                        Kind::Class(place) if s.class(place).is_some_and(|c| program.code.is_value_type(&c)) => {
                            vote(&mut found.boxes, target);
                        }
                        Kind::GlobalField(table, offset) => {
                            let (size, is_float) = stack.get(&value).copied().unwrap_or_default();
                            found.default_boxes.push(DefaultClass { function: target, table, offset, size, is_float });
                        }
                        _ => {}
                    }
                }
                if let (Kind::Class(place), Kind::Unknown | Kind::Result) = (second.kind, first.kind)
                    && s.class(place).is_some_and(|c| !program.code.is_value_type(&c))
                {
                    let (is_tested, failure) = s.null_test(index);
                    found.checks.push(TypeCheck { function: target, is_tested, failure });
                }
                match first.kind {
                    Kind::Usage(_) => vote(&mut found.metadata, target),
                    Kind::Class(_) if s.is_class_init(index) => vote(&mut found.class_init, target),
                    Kind::ArrayClass => vote(&mut found.array, target),
                    Kind::Field(version, offset) if last_store == (version, offset) => vote(&mut found.barrier, target),
                    Kind::Result if is_constructor => {
                        if let Some(&function) = results.get(&first.version) {
                            vote(&mut found.object, function);
                        }
                    }
                    _ => {}
                }
                for register in (0..=18).chain([30]) {
                    s.set(register, Kind::Unknown);
                }
                if let Kind::Class(_) = first.kind {
                    s.set(0, Kind::Result);
                    results.insert(s.registers[0].version, target);
                }
            }
            Op::BranchZero { wide: true, target, .. } => {
                if let Some(function) = s.call_at(target) {
                    vote(&mut found.null, function);
                }
            }
            Op::BranchIf(Condition::CarrySet | Condition::LowerOrSame | Condition::Higher | Condition::CarryClear, target) => {
                if let Some(function) = s.call_at(target) {
                    vote(&mut found.range, function);
                }
            }
            ref op => {
                if let Some(d) = written(op) {
                    s.set(d, Kind::Unknown);
                }
                if let Op::Load { second: Some(second), .. } = *op {
                    s.set(second, Kind::Unknown);
                }
            }
        }
    }
    found
}
