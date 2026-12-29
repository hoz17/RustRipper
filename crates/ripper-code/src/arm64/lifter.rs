//! Runs the instructions of a method with values which are not known yet, and writes down what they do.
//!
//! All blocks are run in the order of the code until nothing changes any more: only then is it known which registers and which
//! places in the stack have different values when a loop starts again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::blocks::{CodeBlock, Failure, Flow, FlowChange, Registers, changed, read};
use super::decoder::*;
use super::helpers::written;
use super::layout::{Passing, Shape};
use super::pads::KEPT;
use super::program::{Program, Usage};
use super::regions::{HandlerStart, MethodKind, NodeCode};
use super::structs::Pieces;
use super::value::*;
use super::walks::Walk;
use crate::ast::*;
use crate::decompile::flow::{assignment, variable_assignment};
use crate::decompile::stack::{End, FieldData, Graph, Node, is_pure, uses_variable};
use crate::decompile::types::Context;
use crate::model::*;

/// More are only needed if something goes back and forth.
const MAX_ROUNDS: usize = 60;
const MAX_BLOCKS: usize = 20_000;

/// `RIPPER_TRACE=1` prints the values of all instructions.
fn is_traced() -> bool {
    static IS_TRACED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS_TRACED.get_or_init(|| std::env::var_os("RIPPER_TRACE").is_some())
}

/// How often the code of a method is read again with the code of other functions in it
const MAX_ATTEMPTS: usize = 12;
pub const UNNAMED: &str = "a call of an unknown function";

/// Why something could not be read
#[derive(Clone, Debug, PartialEq)]
pub struct Gap(pub String);

/// The result of an instruction, or why it could not be understood.
pub type Lift<T> = Result<T, Gap>;

/// A reason, which is written as a comment into the code.
pub fn gap(text: &str) -> Gap {
    Gap(text.to_owned())
}

/// How a block ends. The numbers are those of blocks.
#[derive(Clone, Debug)]
pub enum Exit {
    Jump(usize),
    Branch(Expr, usize, usize),
    Switch(Expr, Vec<(Expr, usize)>, usize),
    Return(Option<Expr>),
    Throw(Option<Expr>),
    /// The end of a handler, after which the exception goes on
    Rethrow,
    /// The test for the type of a `catch`: the type, the variable for the exception, and where it leads if it is this type or not
    Catch(Type, VarId, usize, usize),
}

impl Exit {
    fn targets(&self) -> Vec<usize> {
        match self {
            Self::Jump(t) => vec![*t],
            Self::Branch(_, a, b) | Self::Catch(_, _, a, b) => vec![*a, *b],
            Self::Switch(_, cases, other) => cases.iter().map(|c| c.1).chain([*other]).collect(),
            _ => Vec::new(),
        }
    }
}

struct Finished {
    state: State,
    exit: Exit,
    statements: Block,
    /// The states for targets where more is known than at the end
    refined: HashMap<usize, State>,
    /// The state after an exception at the end, and the number of the statement with it
    thrown: Option<(State, usize)>,
}

impl Finished {
    fn state_for(&self, target: usize) -> &State {
        self.refined.get(&target).unwrap_or(&self.state)
    }
}

/// A variable for a value which depends on where a block was entered
#[derive(Clone, Debug)]
struct Join {
    variable: VarId,
    form: Form,
    /// The count of bytes at the place
    size: u32,
}

/// The values which a place has at the end of several blocks
#[derive(Clone, Debug)]
struct Item {
    location: Location,
    size: u32,
    values: Vec<Value>,
}

/// Different objects without values are the same as long as no constructor was called.
fn one_object(mut item: Item) -> Item {
    let place = |value: &Value| if let Value::New(of, address) = value { Some((of.clone(), *address)) } else { None };
    let places: Option<Vec<(Type, u64)>> = item.values.iter().map(place).collect();
    if let Some((of, first)) = places.as_deref().and_then(|p| p.iter().min_by_key(|p| p.1))
        && places.iter().flatten().all(|p| p.0 == *of)
    {
        item.values.fill(Value::New(of.clone(), *first));
    }
    item
}

/// Where the parts of a value begin and end
fn add_borders(value: &Value, borders: &mut BTreeSet<u32>) {
    if let Value::Parts(parts) = value {
        for (offset, size, _) in parts {
            borders.extend([*offset, offset + size]);
        }
    }
}

fn borders_are_joined(joins: &BTreeMap<(usize, Location), Join>, block: usize, register: Reg) -> bool {
    joins.range((block, Location::Piece(register, 0))..=(block, Location::Piece(register, u8::MAX))).next().is_some()
}

#[derive(Clone, Debug, PartialEq)]
enum Form {
    Value,
    /// Bytes of a structure
    Part(Type, u32, u32),
    /// The address of a text. The variable has the text itself.
    Behind,
    /// The number of an element in something
    Walk(Walk),
    /// The values are too different.
    Unknown,
}

/// Values which are stored in the parts of the same structure one after the other
pub struct Pending {
    pub place: Expr,
    pub of: Type,
    pub pieces: Vec<(u32, u32, Value)>,
}

/// The number of the start, which is not a block
const START: usize = usize::MAX;

/// Runs the blocks of one method until the values at their starts no longer change.
pub struct Lifter<'a, 'c> {
    pub program: &'c Program,
    pub context: &'c mut Context<'a>,
    pub method: Arc<MethodRef>,
    pub data: FieldData<'c>,
    pub flow: Flow,
    pub first_parameter: VarId,
    /// The variables for the results of instructions
    variables: HashMap<(usize, u64, u32), VarId>,
    /// Functions without a name which are called
    pub unnamed: BTreeSet<u64>,
    /// The function which is called now
    pub called: Option<u64>,
    /// Whether a load or store uses one of the other registers
    pub is_float: bool,
    /// Blocks which are easier to read if they have only one start
    pub mixed: BTreeSet<u64>,
    pub definitions: HashMap<VarId, Expr>,
    /// Those of the round before. Loops use values which are only calculated behind the current place.
    pub last_definitions: HashMap<VarId, Expr>,
    joins: BTreeMap<(usize, Location), Join>,
    /// The variables of a block for the same values
    shared: HashMap<usize, Vec<(Vec<Expr>, VarId)>>,
    /// All values of the variables at the start of the blocks
    seen_sources: HashMap<(usize, Location), Vec<Expr>>,

    /// The blocks which lead to each block in this round. Looking for them in all blocks takes too long in large methods.
    leading: Vec<BTreeSet<usize>>,
    pub block: usize,
    pub state: State,
    pub statements: Block,
    pub refined: HashMap<usize, State>,
    pub address: u64,
    part: u32,
    /// Structures which were read as a whole
    pub wholes: Vec<(Expr, Expr)>,
    pub pending: Option<Pending>,
    /// The number for the next jump through a table
    pub table: Option<Expr>,
    pub gaps: Vec<(u64, String)>,
    /// The variables for exceptions, by the copy of the code and the address of the test for the type
    pub exceptions: HashMap<(usize, u64), VarId>,
    /// The blocks in which the program takes the exceptions
    pub begins: HashMap<usize, usize>,
    /// The registers where the code of another function was put into the method, by the context and the address
    frames: HashMap<(usize, u64), Vec<Value>>,
    /// The joins whose variables count elements instead of bytes since the blocks were run
    new_walks: BTreeSet<(usize, Location)>,
}

/// The result for a method, which the decompiler works on like on the code of .NET.
pub struct Lifted {
    pub graph: Graph,
    /// What could not be read, and where
    pub gaps: Vec<(u64, String)>,
}

/// Turns the code of a method into nodes. The variables of the parameters exist already.
pub fn lift<'a>(
    program: &Program,
    context: &mut Context<'a>,
    method: Arc<MethodRef>,
    first_parameter: VarId,
    data: FieldData,
    address: u64,
) -> Lift<Lifted> {
    let results: Registers = match program.shape(&method.result) {
        Shape::Void => 0,
        Shape::Float(_) => 1 << V0,
        Shape::Struct => 3 | 0xf << V0,
        _ => 1,
    };
    // Functions without a name become a part of the method, if that helps.
    let mut change = FlowChange::default();
    let mut refused: BTreeSet<u64> = BTreeSet::new();
    let count = context.variables.len();
    for attempt in 0..MAX_ATTEMPTS {
        context.variables.truncate(count);
        let flow = Flow::new(program, address, results, &change);
        let is_large = flow.blocks.len() > MAX_BLOCKS;
        if flow.code.is_empty() {
            return Err(gap("the code is not in the program"));
        } else if is_large && change == FlowChange::default() {
            return Err(gap("the method is too large"));
        }
        let (mut unnamed, mut mixed) = (BTreeSet::new(), BTreeSet::new());
        let result = if is_large {
            Err(gap("the method is too large"))
        } else {
            lift_code(program, context, method.clone(), first_parameter, data, flow, &mut unnamed, &mut mixed)
        };
        let has_new = unnamed.iter().any(|f| !change.spliced.contains(f) && !refused.contains(f));
        let failed: BTreeSet<u64> = match &result {
            // What it calls is tried first.
            Ok((_, failed)) => failed.iter().filter(|(_, is_unnamed)| !is_unnamed || !has_new).map(|(f, _)| *f).collect(),
            Err(_) => change.spliced.clone(),
        };
        refused.extend(&failed);
        let mut next = change.clone();
        next.spliced = change.spliced.union(&unnamed).copied().filter(|f| !refused.contains(f)).collect();
        if result.is_err() {
            next.duplicated.clear();
        } else if next.spliced == change.spliced && attempt + 2 < MAX_ATTEMPTS {
            next.duplicated.extend(mixed);
        }
        if next == change {
            return result.map(|r| r.0);
        }
        change = next;
    }
    Err(gap("too many functions without a name"))
}

/// Returns also the functions whose code is a part of the method, but could not be read completely, and whether that is only because
/// of another function.
fn lift_code<'a>(
    program: &Program,
    context: &mut Context<'a>,
    method: Arc<MethodRef>,
    first_parameter: VarId,
    data: FieldData,
    flow: Flow,
    unnamed: &mut BTreeSet<u64>,
    mixed: &mut BTreeSet<u64>,
) -> Lift<(Lifted, BTreeSet<(u64, bool)>)> {
    let mut lifter = Lifter {
        program,
        context,
        method,
        data,
        flow,
        first_parameter,
        variables: HashMap::new(),
        unnamed: BTreeSet::new(),
        called: None,
        is_float: false,
        mixed: BTreeSet::new(),
        definitions: HashMap::new(),
        last_definitions: HashMap::new(),
        joins: BTreeMap::new(),
        shared: HashMap::new(),
        seen_sources: HashMap::new(),
        block: 0,
        leading: Vec::new(),
        state: State::default(),
        statements: Vec::new(),
        refined: HashMap::new(),
        address: 0,
        part: 0,
        wholes: Vec::new(),
        pending: None,
        table: None,
        gaps: Vec::new(),
        exceptions: HashMap::new(),
        begins: HashMap::new(),
        frames: HashMap::new(),
        new_walks: BTreeSet::new(),
    };
    let mut result = lifter.run();
    *unnamed = std::mem::take(&mut lifter.unnamed);
    *mixed = std::mem::take(&mut lifter.mixed);
    let mut failed = BTreeSet::new();
    if let Ok(lifted) = &mut result {
        let start = lifter.flow.code[0].address;
        for (address, text) in &mut lifted.gaps {
            if let Some(site) = lifter.flow.site(*address) {
                *address = site.call;
                failed.insert((site.function, text == UNNAMED));
            }
            *address -= start;
        }
    }
    Ok((result?, failed))
}

/// The nodes which can be reached, also through exceptions
fn with_handlers(graph: &Graph, codes: &[NodeCode]) -> Vec<bool> {
    let mut result = vec![false; graph.nodes.len()];
    let mut open = vec![0];
    while let Some(node) = open.pop() {
        if !std::mem::replace(&mut result[node], true) {
            open.extend(graph.nodes[node].end.targets());
            open.extend(codes[node].pad.map(|p| p.0));
        }
    }
    result
}

impl<'a> Lifter<'a, '_> {
    fn run(&mut self) -> Lift<Lifted> {
        let start = self.enter_method()?;
        for _ in 0..MAX_ROUNDS {
            self.last_definitions = std::mem::take(&mut self.definitions);
            self.gaps.clear();
            self.mixed.clear();
            self.begins.clear();
            self.leading = vec![BTreeSet::new(); self.flow.blocks.len()];
            let mut finished: Vec<Option<Finished>> = self.flow.blocks.iter().map(|_| None).collect();
            let mut entries: Vec<Option<State>> = vec![None; self.flow.blocks.len()];
            for block in self.flow.order.clone() {
                let Some(state) = self.enter(block, &start, &finished) else { continue };
                entries[block] = Some(state.clone());
                let result = self.run_block(block, state);
                for target in result.exit.targets().iter().copied().chain(self.flow.blocks[block].pad) {
                    self.leading[target].insert(block);
                }
                finished[block] = Some(result);
            }
            if !self.check(&start, &entries, &finished) {
                return self.finish(&start, finished);
            }
        }
        Err(gap("the values of a loop do not settle"))
    }

    /// The variable for the next result of the current instruction
    pub fn variable(&mut self, of: Type) -> VarId {
        let key = (self.block, self.address, self.part);
        self.part += 1;
        if let Some(&known) = self.variables.get(&key) {
            self.context.variables[known as usize].var_type = of;
            return known;
        }
        let variable = self.context.add_variable(of);
        self.variables.insert(key, variable);
        variable
    }

    fn enter_method(&mut self) -> Lift<State> {
        let mut state = State::default();
        let (mut integers, mut floats, mut stack, mut copy) = (0, 0, 0, FIRST_COPY);
        let method = self.method.clone();
        if !method.is_static {
            let is_value = self.context.code.is_value_type(&self.context.owner);
            state.registers[0] = if is_value { Value::Place(Expr::This) } else { Value::Expr(Expr::This) };
            integers = 1;
        }
        for (index, of) in method.parameters.iter().enumerate() {
            let value = Expr::Variable(self.first_parameter + index as VarId);
            let shape = self.shape(of);
            let mut words = Vec::new();
            match shape {
                Shape::Float(size) => {
                    let value = Value::Expr(value);
                    if floats < 8 {
                        state.registers[V0 as usize + floats] = value;
                        floats += 1;
                    } else {
                        state.stack.insert(stack, Slot { size: size.into(), value });
                        stack += 8;
                    }
                    continue;
                }
                Shape::Struct => {
                    let layout = self.layout(of).ok_or_else(|| gap("a parameter of an unknown size"))?;
                    let source = Arc::new((value.clone(), of.clone()));
                    match layout.passing() {
                        Passing::Floats(size) => {
                            let count = layout.size / u32::from(size);
                            let parts = (0..count).map(|i| (i * u32::from(size), self.part(&source, i * u32::from(size), size.into())));
                            if floats + count as usize <= 8 {
                                for (_, part) in parts {
                                    state.registers[V0 as usize + floats] = part;
                                    floats += 1;
                                }
                            } else {
                                floats = 8;
                                for (offset, part) in parts {
                                    state.stack.insert(stack + i64::from(offset), Slot { size: size.into(), value: part });
                                }
                                stack += i64::from(layout.size.div_ceil(8) * 8);
                            }
                            continue;
                        }
                        Passing::Registers => {
                            for offset in (0..layout.size).step_by(8) {
                                words.push(self.part(&source, offset, (layout.size - offset).min(8)));
                            }
                        }
                        Passing::Address => {
                            state.stack.insert(copy, Slot { size: layout.size, value: Value::Part(source, 0, layout.size) });
                            words.push(Value::Stack(copy));
                            copy += COPY_DISTANCE;
                        }
                    }
                }
                Shape::Pointer => words.push(self.pointer(value, of)),
                Shape::Unknown | Shape::Void => return Err(gap("a parameter of an unknown type")),
                _ => words.push(Value::Expr(value)),
            }
            if integers + words.len() <= 8 {
                for word in words {
                    state.registers[integers] = word;
                    integers += 1;
                }
            } else {
                integers = 8;
                for word in words {
                    state.stack.insert(stack, Slot { size: 8, value: word });
                    stack += 8;
                }
            }
        }
        // Generic code gets the description of the method after the arguments.
        if let Some(own) = self.own_info(&method) {
            let info = Value::Known(Usage::Method(own));
            if integers < 8 {
                state.registers[integers] = info;
            } else {
                state.stack.insert(stack, Slot { size: 8, value: info });
            }
        }
        if self.shape(&method.result) == Shape::Struct
            && self.layout(&method.result).ok_or_else(|| gap("a result of an unknown size"))?.passing() == Passing::Address
        {
            state.registers[8] = Value::Stack(RESULT);
        }
        Ok(state)
    }

    /// A generic method, or one of a generic type, with its type arguments
    fn own_info(&self, method: &Arc<MethodRef>) -> Option<Arc<MethodRef>> {
        let count = self.program.definition(method.id?).generic_parameters.len();
        if method.owner.arguments().is_empty() && count == 0 {
            return None;
        }
        if count == method.arguments.len() {
            return Some(method.clone());
        }
        let own = (0..count).map(|index| Type::MethodParameter(index as u16)).collect();
        Some(Arc::new(self.program.instance_method(method.id?, method.owner.arguments(), own)))
    }

    /// What a reference or pointer leads to
    pub fn pointer(&self, value: Expr, of: &Type) -> Value {
        match of {
            Type::Reference(inner) => Value::Place(Expr::Dereference(Box::new(value), (**inner).clone())),
            Type::Pointer(inner) if **inner != Type::VOID => Value::Place(Expr::Dereference(Box::new(value), (**inner).clone())),
            _ => Value::Expr(value),
        }
    }

    /// The states with which a block can start
    fn before<'s>(&self, block: usize, start: &'s State, finished: &'s [Option<Finished>]) -> Vec<(usize, &'s State)> {
        let mut result = Vec::new();
        if block == 0 {
            result.push((START, start));
        }
        for &index in &self.leading[block] {
            let other = &finished[index];
            if let Some(other) = other
                && other.exit.targets().contains(&block)
            {
                result.push((index, other.state_for(block)));
            }
            if self.flow.blocks[index].pad == Some(block)
                && let Some((state, _)) = other.as_ref().and_then(|o| o.thrown.as_ref())
            {
                result.push((index, state));
            }
        }
        result
    }

    /// Joins the states of the blocks which lead to a block.
    fn enter(&mut self, block: usize, start: &State, finished: &[Option<Finished>]) -> Option<State> {
        let before = self.before(block, start, finished);
        if before.is_empty() {
            return None;
        }
        let states: Vec<&State> = before.iter().map(|b| b.1).collect();
        let first = states[0];
        let mut result = State { registers: vec![Value::None; REGISTER_COUNT], ..State::default() };
        let items: Vec<Item> = self.items(block, &states).into_iter().map(one_object).collect();
        let is_new = |item: &&Item| {
            !self.joins.contains_key(&(block, item.location))
                && item.values.iter().any(|v| *v != item.values[0])
                && !item.values.contains(&Value::None)
        };
        let new: Vec<Item> = items.iter().filter(is_new).cloned().collect();
        self.add_joins(block, &new);
        let mut pieces: BTreeMap<Reg, Pieces> = BTreeMap::new();
        for item in items {
            let is_mixed = item.values.iter().any(|v| *v != item.values[0]) && !item.values.contains(&Value::None);
            let value = match self.joins.get(&(block, item.location)) {
                Some(join) => self.joined_value(join),
                None if item.values.iter().all(|v| *v == item.values[0]) => item.values[0].clone(),
                None => Value::None,
            };
            if is_mixed && value == Value::None {
                result.mixed.insert(item.location, block);
            } else if let Some(other) = first.mixed.get(&item.location).filter(|_| value == Value::None) {
                result.mixed.insert(item.location, *other);
            }
            match item.location {
                Location::Register(register) => result.registers[register as usize] = value,
                _ if value == Value::None => {}
                Location::Piece(register, offset) => pieces.entry(register).or_default().push((offset.into(), item.size, value)),
                Location::Stack(offset) => {
                    result.stack.insert(offset, Slot { size: item.size, value });
                }
            }
        }
        for (register, parts) in pieces {
            let end = parts.iter().map(|p| p.0 + p.1).max().unwrap_or(0);
            result.registers[register as usize] = Self::joined(parts, if end > 8 { 16 } else { 8 });
        }
        if states.iter().all(|s| s.flags == first.flags) {
            result.flags = first.flags.clone();
        }
        result.caught = first.caught.filter(|_| states.iter().all(|s| s.caught.is_some()));
        result.facts = first.facts.iter().filter(|f| states.iter().all(|s| s.facts.contains(f))).cloned().collect();
        result.lost = first.lost.iter().filter(|f| states.iter().all(|s| s.lost.contains(f))).cloned().collect();
        for (object, _) in &first.facts {
            let is_tested = |facts: &[(Expr, Type)]| facts.iter().any(|(other, _)| other == object);
            if !is_tested(&result.facts) && states.iter().all(|s| is_tested(&s.facts)) {
                result.lost.push((object.clone(), block));
            }
        }
        Some(result)
    }

    /// The values at all places which are used later, split so that the parts are the same in all states
    fn items(&mut self, block: usize, states: &[&State]) -> Vec<Item> {
        let mut result = Vec::new();
        let live = self.flow.blocks[block].live;
        for register in 0..REGISTER_COUNT as Reg {
            if live >> register & 1 == 0 && !matches!(register, SP | ZR) {
                continue;
            }
            let values: Vec<Value> = states.iter().map(|s| s.get(register).clone()).collect();
            let location = Location::Register(register);
            let mut borders: BTreeSet<u32> = BTreeSet::new();
            if !self.joins.contains_key(&(block, location)) {
                values.iter().for_each(|v| add_borders(v, &mut borders));
                // One field of a structure was replaced by a number.
                if borders.is_empty() && values.iter().any(|v| self.is_small(v)) {
                    values.iter().for_each(|v| self.add_field_borders(v, &mut borders));
                }
                for (place, join) in self.joins.range((block, Location::Piece(register, 0))..=(block, Location::Piece(register, u8::MAX))) {
                    let Location::Piece(_, offset) = place.1 else { continue };
                    borders.extend([offset.into(), u32::from(offset) + join.size]);
                }
            }
            if borders.is_empty() || values.iter().all(|v| *v == values[0]) && !borders_are_joined(&self.joins, block, register) {
                result.push(Item { location, size: 8, values });
                continue;
            }
            borders.insert(0);
            let borders: Vec<u32> = borders.into_iter().collect();
            for pair in borders.windows(2) {
                let (offset, size) = (pair[0], pair[1] - pair[0]);
                let values = values.iter().map(|v| self.narrow(v, offset, size)).collect();
                result.push(Item { location: Location::Piece(register, offset as u8), size, values });
            }
        }
        self.stack_items(block, states, &mut result);
        // A smaller part than before
        for item in &result {
            if self.joins.get(&(block, item.location)).is_some_and(|j| j.size != item.size && j.form != Form::Unknown) {
                self.joins.remove(&(block, item.location));
            }
        }
        result
    }

    /// Whether a value only fills the first half of a register
    fn is_small(&self, value: &Value) -> bool {
        matches!(value, Value::Expr(part) if self.size_of(&self.context.type_of(part)).is_some_and(|size| size <= 4))
    }

    /// The places at which the fields of a structure in a register start and end
    fn add_field_borders(&self, value: &Value, borders: &mut BTreeSet<u32>) {
        let Value::Part(source, start, size @ 5..) = value else { return };
        let Some(leaves) = self.layout(&source.1).and_then(|layout| layout.leaves.clone()) else { return };
        for leaf in leaves.iter().filter(|leaf| leaf.offset >= *start && leaf.offset + u32::from(leaf.size) <= start + size) {
            borders.extend([leaf.offset - start, leaf.offset - start + u32::from(leaf.size)]);
        }
    }

    fn stack_items(&mut self, block: usize, states: &[&State], result: &mut Vec<Item>) {
        let known: Vec<(i64, u32, Form)> = self
            .joins
            .range((block, Location::Stack(i64::MIN))..=(block, Location::Stack(i64::MAX)))
            .filter_map(|((_, location), join)| {
                let Location::Stack(offset) = *location else { return None };
                Some((offset, join.size, join.form.clone()))
            })
            .collect();
        // Structures which are known to change in a loop
        let mut wholes: Vec<(i64, u32, Type)> = known
            .iter()
            .filter_map(|(offset, size, form)| match form {
                Form::Part(of, 0, count) if count == size && self.size_of(of) == Some(*size) => Some((*offset, *size, of.clone())),
                _ => None,
            })
            .collect();
        for state in states {
            for (&offset, slot) in &state.stack {
                if let Value::Part(source, 0, size) = &slot.value
                    && self.size_of(&source.1) == Some(*size)
                    && *size == slot.size
                    && !states.iter().all(|s| s.stack.get(&offset) == Some(slot))
                {
                    wholes.push((offset, *size, source.1.clone()));
                }
            }
        }
        // Larger ones contain the others.
        wholes.sort_by_key(|(offset, size, _)| (std::cmp::Reverse(*size), *offset));
        wholes.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        let mut done: Vec<(i64, i64)> = Vec::new();
        for (offset, size, of) in wholes {
            let end = offset + i64::from(size);
            if done.iter().any(|(a, b)| *a < end && offset < *b) {
                continue;
            }
            let Some(layout) = self.layout(&of) else { continue };
            let values: Option<Vec<Value>> = states
                .iter()
                .map(|state| {
                    let value = self.read_stack(state, offset, size);
                    if value.is_zero() {
                        return Some(Value::Part(Arc::new((Expr::Default(of.clone()), of.clone())), 0, size));
                    }
                    Some(self.whole(self.common_source(&of, &layout, &vec![(0, size, value)])?, &of))
                })
                .collect();
            if let Some(values) = values {
                result.push(Item { location: Location::Stack(offset), size, values });
                done.push((offset, end));
            }
        }
        // Everything else, in the smallest pieces of all states
        let mut borders: BTreeSet<i64> = BTreeSet::new();
        for state in states {
            for (&offset, slot) in &state.stack {
                borders.extend([offset, offset + i64::from(slot.size)]);
                let mut inner = BTreeSet::new();
                add_borders(&slot.value, &mut inner);
                borders.extend(inner.into_iter().filter(|b| *b < slot.size).map(|b| offset + i64::from(b)));
            }
        }
        for (offset, size, _) in &known {
            borders.extend([*offset, offset + i64::from(*size)]);
        }
        let borders: Vec<i64> = borders.into_iter().collect();
        for pair in borders.windows(2) {
            let (offset, end) = (pair[0], pair[1]);
            if done.iter().any(|(a, b)| *a < end && offset < *b) || end - offset > 1 << 20 {
                continue;
            }
            let size = (end - offset) as u32;
            let values: Vec<Value> = states.iter().map(|s| self.read_stack(s, offset, size)).collect();
            if values.iter().any(|v| *v != Value::None) {
                result.push(Item { location: Location::Stack(offset), size, values });
            }
        }
    }

    fn joined_value(&self, join: &Join) -> Value {
        let value = Expr::Variable(join.variable);
        match &join.form {
            Form::Unknown => Value::None,
            Form::Behind => Value::Behind(value),
            Form::Walk(walk) => walk.value(join.variable),
            Form::Value => {
                let of = self.context.variable_type(join.variable);
                if matches!(self.shape(&of), Shape::Pointer) { self.pointer(value, &of) } else { Value::Expr(value) }
            }
            Form::Part(of, 0, count) if self.size_of(of) == Some(*count) && *count == join.size => {
                Value::Part(Arc::new((value, of.clone())), 0, *count)
            }
            Form::Part(of, offset, count) => self.part(&Arc::new((value, of.clone())), *offset, *count),
        }
    }

    /// The structure of which a value is a part
    fn origin(&self, value: &Value) -> Option<(Expr, Type, u32, u32)> {
        match value {
            Value::Part(source, offset, size) => Some((source.0.clone(), source.1.clone(), *offset, *size)),
            Value::Expr(part) => {
                let part @ Expr::Field(..) = self.kept_part(part) else { return None };
                let size = self.size_of(&self.context.type_of(part))?;
                let (mut offset, mut current) = (0, part);
                while let Expr::Field(Some(inner), field) = current {
                    let of = self.context.type_of(inner);
                    if self.shape(&of) != Shape::Struct {
                        return None;
                    }
                    offset += self.layout(&of)?.fields.iter().find(|(_, f)| f.id == field.id)?.0;
                    current = inner;
                }
                matches!(current, Expr::Variable(_) | Expr::This).then(|| (current.clone(), self.context.type_of(current), offset, size))
            }
            _ => None,
        }
    }

    /// Creates variables for places with different values. All parts of the same structures get one variable.
    fn add_joins(&mut self, block: usize, items: &[Item]) {
        type Group = (Type, Vec<Option<Expr>>, Vec<(usize, u32, u32)>);
        let mut groups: Vec<Group> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let mut found: Option<(Type, u32, u32)> = None;
            let mut sources = Vec::new();
            let mut is_same = true;
            for value in &item.values {
                if value.is_zero() || matches!(value, Value::Part(source, ..) if matches!(source.0, Expr::Default(_))) {
                    sources.push(None);
                    continue;
                }
                let Some((source, of, offset, size)) = self.origin(value) else {
                    is_same = false;
                    break;
                };
                sources.push(Some(source));
                match &found {
                    None => found = Some((of, offset, size)),
                    Some(known) => is_same &= *known == (of, offset, size),
                }
            }
            let Some((of, offset, size)) = found.filter(|_| is_same) else { continue };
            match groups.iter_mut().find(|g| g.0 == of && g.1 == sources) {
                Some(group) => group.2.push((index, offset, size)),
                None => groups.push((of, sources, vec![(index, offset, size)])),
            }
        }
        let mut done = vec![false; items.len()];
        for (of, sources, members) in groups {
            let Some(layout) = self.layout(&of) else { continue };
            let is_covered = |offset: u32, size: u32| members.iter().any(|(_, o, s)| *o <= offset && offset + size <= o + s);
            let is_complete = match &layout.leaves {
                Some(leaves) => leaves.iter().all(|l| is_covered(l.offset, l.size.into())),
                None => is_covered(0, layout.size),
            };
            if !is_complete {
                continue;
            }
            let sources: Vec<Expr> = sources.into_iter().map(|s| s.unwrap_or(Expr::Default(of.clone()))).collect();
            let variable = self.shared_variable(block, sources, of.clone(), None);
            for (index, offset, size) in members {
                done[index] = true;
                let form = Form::Part(of.clone(), offset, size);
                self.joins.insert((block, items[index].location), Join { variable, form, size: items[index].size });
            }
        }
        for (item, _) in items.iter().zip(done).filter(|(_, done)| !done) {
            self.add_join(block, item);
        }
    }

    /// The variable for values which come from different blocks. Places with the same values share it.
    fn shared_variable(&mut self, block: usize, sources: Vec<Expr>, of: Type, except: Option<VarId>) -> VarId {
        let shared = self.shared.entry(block).or_default();
        if let Some(known) = shared.iter().find(|s| s.0 == sources && Some(s.1) != except) {
            return known.1;
        }
        let variable = self.context.add_variable(of);
        shared.push((sources, variable));
        variable
    }

    /// The text at the address of a constant
    pub fn text_behind(&self, value: &Value) -> Option<Expr> {
        match value {
            Value::Literal(_, Usage::Text(text)) => Some(Expr::Constant(Constant::String(text.to_string()))),
            Value::Behind(value) => Some(value.clone()),
            Value::Number(address) if *address > 0x1_0000 => match self.program.usage(*address as u64)? {
                Usage::Text(text) => Some(Expr::Constant(Constant::String(text.to_string()))),
                _ => None,
            },
            _ => None,
        }
    }

    /// Uses the number of an element instead of its distance in bytes for a variable in a loop.
    pub fn count_elements(&mut self, value: &Expr, size: i64) {
        let Expr::Variable(variable) = value else { return };
        let is_own = |join: &Join| join.variable == *variable && join.form == Form::Value;
        let keys: Vec<(usize, Location)> = self.joins.iter().filter(|(_, j)| is_own(j)).map(|(k, _)| *k).collect();
        let Some(sources) = keys.iter().find_map(|k| self.seen_sources.get(k)) else { return };
        let Some(walk) = self.find_distance(*variable, sources, size) else { return };
        let new = self.context.add_variable(Type::Primitive(Primitive::I32));
        for key in keys {
            if let Some(join) = self.joins.get_mut(&key) {
                join.variable = new;
                join.form = Form::Walk(walk.clone());
                self.new_walks.insert(key);
            }
        }
    }

    /// The expressions of several values, if a variable can have all of them
    fn sources(&self, values: &[Value]) -> Option<(Form, Vec<Expr>)> {
        let first =
            values.iter().find_map(|v| if let Value::Part(source, offset, size) = v { Some((source, *offset, *size)) } else { None });
        if let Some((source, offset, size)) = first {
            let mut result = Vec::new();
            for value in values {
                result.push(match value {
                    Value::Part(other, o, s) if (*o, *s) == (offset, size) && other.1 == source.1 => other.0.clone(),
                    Value::Number(0) => Expr::Default(source.1.clone()),
                    _ => return None,
                });
            }
            return Some((Form::Part(source.1.clone(), offset, size), result));
        }
        if let Some((_, of)) = values.iter().find_map(|v| self.around_hidden(v)) {
            let whole = |value: &Value| match value {
                Value::Number(0) => Some(Expr::Default(of.clone())),
                value => self.around_hidden(value).filter(|(_, other)| *other == of).map(|(source, _)| source),
            };
            let result: Option<Vec<Expr>> = values.iter().map(whole).collect();
            if let (Some(result), Some(size)) = (result, self.size_of(&of)) {
                return Some((Form::Part(of, 0, size), result));
            }
        }
        if values.iter().any(|v| matches!(v, Value::Literal(..) | Value::Behind(_))) || values.iter().all(|v| matches!(v, Value::Number(_)))
        {
            let texts: Option<Vec<Expr>> = values.iter().map(|v| self.text_behind(v)).collect();
            if let Some(texts) = texts {
                return Some((Form::Behind, texts));
            }
        }
        let mut result = Vec::new();
        for value in values {
            result.push(match value {
                Value::Expr(value) => value.clone(),
                Value::Number(number) => match i32::try_from(*number) {
                    Ok(number) => Expr::int(number),
                    Err(_) if *number >> 32 == 0 => Expr::int(*number as i32),
                    Err(_) => Expr::Constant(Constant::I64(*number)),
                },
                Value::Place(Expr::Dereference(pointer, _)) => (**pointer).clone(),
                Value::Place(place) => Expr::AddressOf(Box::new(place.clone())),
                _ => return None,
            });
        }
        Some((Form::Value, result))
    }

    fn add_join(&mut self, block: usize, item: &Item) {
        let key = (block, item.location);
        if let Some(walk) = self.find_walk(&item.values)
            && let Some(sources) = self.walk_sources(&walk, &item.values)
        {
            let variable = self.shared_variable(block, sources, Type::Primitive(Primitive::I32), None);
            self.joins.insert(key, Join { variable, form: Form::Walk(walk), size: item.size });
            return;
        }
        let unknown = Join { variable: 0, form: Form::Unknown, size: item.size };
        let found = if item.values.contains(&Value::None) { None } else { self.sources(&item.values) };
        let Some((form, sources)) = found else {
            self.joins.insert(key, unknown);
            return;
        };
        let of = match &form {
            Form::Part(of, ..) => Some(of.clone()),
            Form::Behind => Some(Type::STRING),
            _ => self.common_type(&sources, None),
        };
        let Some(of) = of else {
            self.joins.insert(key, unknown);
            return;
        };
        let variable = self.shared_variable(block, sources, of, None);
        self.joins.insert(key, Join { variable, form, size: item.size });
    }

    /// The type for all values. Constants say little about it.
    fn common_type(&self, values: &[Expr], own: Option<VarId>) -> Option<Type> {
        let mut result: Option<Type> = None;
        let mut constants = Vec::new();
        for value in values {
            match value {
                Expr::Variable(variable) if Some(*variable) == own => {}
                Expr::Constant(constant) if constant.as_i64().is_some() || *constant == Constant::Null => constants.push(constant),
                other => {
                    let of = self.context.type_of(other);
                    result = Some(match result {
                        None => of,
                        Some(known) => self.merge_types(known, of)?,
                    });
                }
            }
        }
        let Some(result) = result else {
            // Only constants
            let first = constants.iter().find(|c| ***c != Constant::Null)?;
            if constants.iter().all(|c| matches!(c, Constant::I32(0 | 1) | Constant::Bool(_)))
                && constants.iter().any(|c| matches!(c, Constant::Bool(_)))
            {
                return Some(Type::Primitive(Primitive::Bool));
            }
            let is_long = constants.iter().any(|c| matches!(c, Constant::I64(_) | Constant::U64(_)));
            let _ = first;
            return Some(Type::Primitive(if is_long { Primitive::I64 } else { Primitive::I32 }));
        };
        let zero_or = |fits: &dyn Fn(i64) -> bool| constants.iter().all(|c| **c == Constant::Null || c.as_i64().is_some_and(fits));
        Some(match self.shape(&result) {
            Shape::Object | Shape::Pointer | Shape::Unknown if !zero_or(&|v| v == 0) => return None,
            Shape::Integer(1, false) if result == Type::Primitive(Primitive::Bool) && !zero_or(&|v| v == 0 || v == 1) => {
                Type::Primitive(Primitive::I32)
            }
            Shape::Struct | Shape::Void => return None,
            _ => result,
        })
    }

    /// The type of a variable which gets values of two types.
    pub fn merge_types(&self, a: Type, b: Type) -> Option<Type> {
        if a == b {
            return Some(a);
        }
        Some(match (self.shape(&a), self.shape(&b)) {
            (Shape::Object, Shape::Object) => {
                if self.derives(&a, &b) {
                    b
                } else if self.derives(&b, &a) {
                    a
                } else {
                    self.context.common_type(&a, &b).unwrap_or(Type::OBJECT)
                }
            }
            (Shape::Integer(x, _), Shape::Integer(y, _)) => {
                let is_enum = |t: &Type| self.context.code.enum_type(t).is_some();
                match (is_enum(&a), is_enum(&b)) {
                    (true, false) if x == y => a,
                    (false, true) if x == y => b,
                    _ if x > y && !is_enum(&a) => a,
                    _ if y > x && !is_enum(&b) => b,
                    _ => Type::Primitive(if x.max(y) == 8 { Primitive::I64 } else { Primitive::I32 }),
                }
            }
            (Shape::Pointer, Shape::Pointer) => a,
            _ => return None,
        })
    }

    /// Whether a type is another one, or a class or interface below it.
    pub fn derives(&self, from: &Type, to: &Type) -> bool {
        *to == Type::OBJECT || crate::decompile::derives(self.context, from, to)
    }

    /// Looks at the ends of loops. Returns whether something was not known when the blocks were run.
    fn check(&mut self, start: &State, entries: &[Option<State>], finished: &[Option<Finished>]) -> bool {
        let new_walks = std::mem::take(&mut self.new_walks);
        let mut has_changed = !new_walks.is_empty();
        self.seen_sources.clear();
        for (block, entry) in entries.iter().enumerate() {
            let before = self.before(block, start, finished);
            let Some(entry) = entry.as_ref().filter(|_| before.len() > 1) else { continue };
            let states: Vec<&State> = before.iter().map(|b| b.1).collect();
            let items: Vec<Item> = self.items(block, &states).into_iter().map(one_object).collect();
            let mut new = Vec::new();
            for item in items {
                let key = (block, item.location);
                match self.joins.get(&key) {
                    Some(join) if join.form == Form::Unknown => {}
                    // The values of this round are still those of the counter for bytes.
                    Some(_) if new_walks.contains(&key) => {}
                    Some(_) => has_changed |= self.check_join(key, &item),
                    None if item.values.iter().all(|v| *v == item.values[0]) => {}
                    None => {
                        let old = match item.location {
                            Location::Register(register) => entry.get(register).clone(),
                            Location::Piece(register, offset) => self.narrow(entry.get(register), offset.into(), item.size),
                            Location::Stack(offset) => self.read_stack(entry, offset, item.size),
                        };
                        // It was not used, so it does not matter.
                        if old == Value::None && item.values.contains(&Value::None) {
                            continue;
                        }
                        new.push(item);
                    }
                }
            }
            has_changed |= !new.is_empty();
            let (unknown, new): (Vec<Item>, Vec<Item>) = new.into_iter().partition(|i| i.values.contains(&Value::None));
            unknown.iter().for_each(|item| self.add_join(block, item));
            self.add_joins(block, &new);
        }
        has_changed
    }

    /// Whether the variable of a join has to be changed because of the values at the end of a loop
    fn check_join(&mut self, key: (usize, Location), item: &Item) -> bool {
        let Some(sources) = self.join_sources(&self.joins[&key], &item.values) else {
            let was_part = matches!(self.joins[&key].form, Form::Part(..));
            self.joins.insert(key, Join { variable: 0, form: Form::Unknown, size: item.size });
            // The parts of a structure can still have their own variables.
            if was_part {
                self.add_join(key.0, item);
            }
            return true;
        };
        let variable = self.joins[&key].variable;
        let mut has_changed = false;
        if self.joins[&key].form == Form::Value {
            let Some(of) = self.common_type(&sources, Some(variable)) else {
                self.joins.insert(key, Join { variable: 0, form: Form::Unknown, size: item.size });
                return true;
            };
            if of != self.context.variable_type(variable) {
                self.context.variables[variable as usize].var_type = of;
                has_changed = true;
            }
        }
        // Another place with the same variable can have other values.
        let first = self
            .joins
            .range((key.0, Location::Register(0))..key)
            .find(|(_, join)| join.variable == variable && join.form != Form::Unknown)
            .map(|(other, _)| *other);
        if let Some(known) = first.and_then(|first| self.seen_sources.get(&first))
            && *known != sources
        {
            let of = self.context.variable_type(variable);
            let new = self.shared_variable(key.0, sources.clone(), of, Some(variable));
            if let Some(join) = self.joins.get_mut(&key) {
                join.variable = new;
            }
            has_changed = true;
        }
        self.seen_sources.insert(key, sources);
        has_changed
    }

    fn join_sources(&self, join: &Join, values: &[Value]) -> Option<Vec<Expr>> {
        match &join.form {
            Form::Unknown => None,
            Form::Walk(walk) => self.walk_sources(walk, values),
            Form::Behind => values.iter().map(|v| self.text_behind(v)).collect(),
            Form::Value => {
                if values.contains(&Value::None) {
                    return None;
                }
                match self.sources(values)? {
                    (Form::Value, sources) => Some(sources),
                    _ => None,
                }
            }
            Form::Part(of, offset, size) => {
                let layout = self.layout(of)?;
                values
                    .iter()
                    .map(|value| {
                        if value.is_zero() {
                            return Some(Expr::Default(of.clone()));
                        }
                        if let Some((source, from, o, s)) = self.origin(value)
                            && (from, o, s) == (of.clone(), *offset, *size)
                        {
                            return Some(source);
                        }
                        if let Some((source, from)) = self.around_hidden(value)
                            && (from, 0, layout.size) == (of.clone(), *offset, *size)
                        {
                            return Some(source);
                        }
                        if *offset == 0 && *size == layout.size {
                            return self.common_source(of, &layout, &vec![(0, *size, value.clone())]);
                        }
                        None
                    })
                    .collect()
            }
        }
    }

    fn run_block(&mut self, block: usize, state: State) -> Finished {
        self.block = block;
        self.state = state;
        self.statements = Vec::new();
        self.refined.clear();
        self.wholes.clear();
        self.pending = None;
        let (start, end) = (self.flow.blocks[block].start, self.flow.blocks[block].end);
        let mut exit = None;
        let mut first_of_last = 0;
        for index in start..end {
            let instruction = self.flow.code[index];
            self.address = instruction.address;
            self.part = 0;
            let count = self.statements.len();
            first_of_last = count;
            let result = self.execute(&instruction.op);
            if is_traced() {
                let value = written(&instruction.op).map(|r| self.state.get(r));
                let error = result.as_ref().err().map(|e| e.0.as_str());
                eprintln!("{:x} {:x?} -> {value:?} {}", instruction.address, instruction.op, error.unwrap_or_default());
            }
            match result {
                Ok(None) => {}
                Ok(Some(found)) => {
                    exit = Some(found);
                    break;
                }
                Err(Gap(reason)) => {
                    self.statements.truncate(count);
                    exit = self.skip(&instruction.op, reason);
                    if exit.is_some() {
                        break;
                    }
                }
            }
        }
        self.address = self.flow.code[end - 1].address;
        self.part = 1000;
        self.flush();
        let exit = exit.unwrap_or_else(|| match self.flow.blocks[block].targets.as_slice() {
            [next] => Exit::Jump(*next),
            _ => Exit::Return(None),
        });
        let exit = self.leave_handler(exit);
        if self.flow.is_call_site(self.address) {
            self.frames.insert((self.flow.blocks[block].context, self.address), self.state.registers.clone());
        }
        let thrown = self.thrown(first_of_last);
        Finished {
            thrown,
            state: std::mem::take(&mut self.state),
            exit,
            statements: std::mem::take(&mut self.statements),
            refined: std::mem::take(&mut self.refined),
        }
    }

    /// After a `catch`, the method goes on with the code without exceptions.
    fn leave_handler(&mut self, mut exit: Exit) -> Exit {
        if self.state.caught.is_none() {
            return exit;
        }
        let targets = match &mut exit {
            Exit::Jump(t) => vec![t],
            Exit::Branch(_, a, b) => vec![a, b],
            Exit::Switch(_, cases, other) => cases.iter_mut().map(|c| &mut c.1).chain([other]).collect(),
            _ => Vec::new(),
        };
        for target in targets {
            if let Some(outside) = self.flow.blocks[*target].outside {
                if let Some(state) = self.refined.remove(target) {
                    self.refined.insert(outside, state);
                }
                *target = outside;
            }
        }
        exit
    }

    /// The state with which a handler starts after an exception at the end of the current block
    fn thrown(&mut self, first_of_last: usize) -> Option<(State, usize)> {
        let block = &self.flow.blocks[self.block];
        if !block.throws {
            return None;
        }
        let last = &self.flow.code[block.end - 1];
        let has_effect = |s: &Stmt| {
            let mut result = false;
            s.expressions(&mut |e| result |= !is_pure(e));
            result
        };
        let end = self.statements.len();
        let place = match last.op {
            Op::Call(_) | Op::CallTo(_) => (first_of_last..end).rev().find(|&i| has_effect(&self.statements[i])).unwrap_or(end),
            _ => end,
        };
        let Some(pad) = block.pad else { return Some((State::default(), place)) };
        let mut state = self.state.clone();
        // The frame of a function whose code was put into the method is gone.
        if let Some(registers) = self.flow.site(last.address).and_then(|site| self.frames.get(&(block.context, site.call))) {
            state.registers.clone_from(registers);
        }
        for register in (0..REGISTER_COUNT as Reg).filter(|r| KEPT >> r & 1 == 0 && *r != ZR) {
            state.set(register, Value::None);
        }
        // The result of the call does not exist.
        if let Some(result) = self.statements.get(place).and_then(variable_assignment).map(|a| a.0) {
            state.replace(&mut |value| {
                let is_result = match value {
                    Value::Expr(e) | Value::Place(e) => uses_variable(e, result),
                    Value::Part(source, ..) => uses_variable(&source.0, result),
                    _ => false,
                };
                if is_result {
                    *value = Value::None;
                }
            });
        }
        state.stack.retain(|_, slot| slot.value != Value::None);
        state.flags = Flags::None;
        state.caught = None;
        state.set(0, Value::Unwound);
        if let Some(1) = self.flow.selectors.get(&pad) {
            state.set(1, Value::Number(1));
        }
        Some((state, place))
    }

    /// Goes on after an instruction which could not be read.
    fn skip(&mut self, op: &Op, reason: String) -> Option<Exit> {
        self.gaps.push((self.address, reason.clone()));
        let used = read(op, 0);
        for (place, block) in &self.state.mixed {
            if matches!(place, Location::Register(register) if used >> register & 1 != 0) {
                self.mixed.insert(self.flow.code[self.flow.blocks[*block].start].address);
            }
        }
        if !matches!(op, Op::Call(_) | Op::CallTo(_)) {
            let changed = changed(op);
            for register in (0..Registers::BITS as Reg).filter(|r| *r != SP && changed >> r & 1 != 0) {
                self.state.set(register, Value::None);
            }
        }
        match op {
            Op::Alu { flags: true, .. } | Op::FpCompare { .. } | Op::CompareIf { .. } | Op::FpCompareIf { .. } => {
                self.state.flags = Flags::None;
            }
            // Only instructions for general registers set flags.
            Op::Unknown(registers) if registers >> V0 == 0 => self.state.flags = Flags::None,
            _ => {}
        }
        let text: Arc<str> = reason.into();
        match op {
            Op::BranchIf(..) | Op::BranchZero { .. } | Op::BranchBit { .. } => {
                let targets = &self.flow.blocks[self.block].targets;
                let condition = Expr::Unknown(text, Type::Primitive(Primitive::Bool), Vec::new());
                return Some(match targets.as_slice() {
                    [a, b] => Exit::Branch(condition, *a, *b),
                    [a] => Exit::Jump(*a),
                    _ => Exit::Return(None),
                });
            }
            Op::Call(_) | Op::CallTo(_) => {
                self.clear_changed();
                self.statements.push(Stmt::Expr(Expr::Unknown(text, Type::VOID, Vec::new())));
            }
            Op::Store { .. } | Op::StoreLane { .. } => {
                self.statements.push(Stmt::Expr(Expr::Unknown(text, Type::VOID, Vec::new())));
            }
            Op::Return | Op::Branch(_) | Op::BranchTo(_) => {
                self.statements.push(Stmt::Expr(Expr::Unknown(text, Type::VOID, Vec::new())));
                let result = self.method.result.clone();
                return Some(Exit::Return((result != Type::VOID).then(|| Expr::Default(result))));
            }
            _ => {}
        }
        None
    }

    /// The values of the registers which functions do not have to keep
    pub fn clear_changed(&mut self) {
        for register in (0..=18).chain([30]).chain(V0..V0 + 8).chain(V0 + 16..V0 + 32) {
            self.state.registers[register as usize] = Value::None;
        }
        self.state.flags = Flags::None;
        self.wholes.clear();
    }

    /// Whether a block only throws an exception because of a failed check
    pub fn failure(&self, block: usize) -> Option<Failure> {
        self.flow.blocks[block].failure
    }

    fn finish(&mut self, start: &State, finished: Vec<Option<Finished>>) -> Lift<Lifted> {
        // The start stays in front of everything, also if the method begins with a loop.
        let mut nodes = vec![Node { statements: Vec::new(), end: End::Jump(0), offset: 0, scope: 0 }];
        let mut codes = vec![NodeCode::default()];
        let mut first = vec![0; finished.len()];
        let mut last = vec![0; finished.len()];
        for (block, done) in finished.iter().enumerate() {
            let Some(done) = done else { continue };
            let CodeBlock { start, context, pad, .. } = self.flow.blocks[block];
            let mut code = NodeCode { context, ..NodeCode::default() };
            let offset = start as u32 * 4;
            let new = |statements| Node { statements, end: End::Return(None), offset, scope: 0 };
            let mut statements = done.statements.clone();
            first[block] = nodes.len();
            if let Some((state, place)) = &done.thrown {
                let rest = statements.split_off(*place);
                let mut before = new(std::mem::replace(&mut statements, rest));
                if let Some(pad) = pad {
                    before.statements.extend(self.copies(pad, state)?);
                }
                if pad.is_some() || !before.statements.is_empty() {
                    before.end = End::Jump(nodes.len() + 1);
                    code.pad = pad.map(|p| (p, nodes.len()));
                    nodes.push(before);
                    codes.push(NodeCode { context, ..NodeCode::default() });
                }
                code.throws = Some(pad.map(|p| self.flow.blocks[p].context - 1));
            }
            last[block] = nodes.len();
            let mut node = new(statements);
            node.end = match &done.exit {
                Exit::Jump(t) => End::Jump(*t),
                Exit::Branch(condition, a, b) => End::Branch(condition.clone(), *a, *b),
                Exit::Switch(value, cases, other) => End::Switch(value.clone(), cases.clone(), *other),
                Exit::Return(value) => End::Return(value.clone()),
                Exit::Throw(value) => End::Throw(value.clone()),
                Exit::Rethrow => End::Throw(None),
                Exit::Catch(of, variable, a, b) => {
                    code.clause = Some((of.clone(), *variable));
                    End::Branch(Expr::Constant(Constant::Bool(true)), *a, *b)
                }
            };
            nodes.push(node);
            codes.push(code);
        }
        for (pad, _) in codes.iter_mut().filter_map(|c| c.pad.as_mut()) {
            *pad = first[*pad];
        }
        let mut edges: Vec<(usize, usize, usize)> = vec![(START, 0, 0)];
        for (block, done) in finished.iter().enumerate() {
            let targets = done.iter().flat_map(|d| d.exit.targets()).enumerate();
            edges.extend(targets.map(|(index, target)| (block, index, target)));
        }
        for (from, index, target) in edges {
            let state = if from == START { start } else { finished[from].as_ref().map(|f| f.state_for(target)).unwrap_or(start) };
            let copies = self.copies(target, state)?;
            let node = if from == START { 0 } else { last[from] };
            let count = nodes[node].end.targets().len();
            let place = if copies.is_empty() {
                first[target]
            } else if count == 1 {
                nodes[node].statements.extend(copies);
                first[target]
            } else {
                let offset = nodes[node].offset;
                nodes.push(Node { statements: copies, end: End::Jump(first[target] + MARK), offset, scope: 0 });
                codes.push(NodeCode { context: codes[node].context, ..NodeCode::default() });
                nodes.len() - 1
            };
            // The numbers of the targets are still those of the blocks.
            if let Some(slot) = nodes[node].end.targets_mut().into_iter().nth(index) {
                *slot = place + MARK;
            }
        }
        for node in &mut nodes {
            for target in node.end.targets_mut() {
                *target = target.checked_sub(MARK).unwrap_or(*target);
            }
        }
        let mut graph = Graph { nodes, scopes: vec![0], notes: Vec::new() };
        let mut gaps: Vec<(u64, String)> = std::mem::take(&mut self.gaps);
        let first_address = self.flow.code[0].address;
        if let Some(problem) = self.flow.problem {
            gaps.push((first_address, problem.to_owned()));
        }
        if !self.flow.handlers.is_empty() {
            super::cleanup::use_this(self.context, &mut graph);
            let is_reachable = with_handlers(&graph, &codes);
            super::cleanup::remove_unused_in(self.context, &mut graph, &is_reachable);
            let handlers = (0..self.flow.handlers.len()).map(|h| HandlerStart {
                home: self.flow.handlers[h].home,
                pads: self
                    .flow
                    .selectors
                    .keys()
                    .filter(|b| self.flow.blocks[**b].context == h + 1)
                    .map(|b| first[*b])
                    .filter(|n| *n > 0)
                    .collect(),
                begin: self.begins.get(&(h + 1)).map(|b| last[*b]),
                exception: self.exceptions.get(&(h + 1, 0)).copied(),
            });
            let handlers = handlers.collect();
            let kind = match &*self.method.name {
                "MoveNext" if crate::decompile::machines::is_async(self.context.code, &self.method.owner) => MethodKind::Async,
                "MoveNext" if super::calls::is_iterator(self.context.code, &self.method.owner) => MethodKind::Iterator,
                _ => MethodKind::Normal,
            };
            if let Err(reason) = super::regions::add_handlers(self.context, &mut graph, codes, handlers, kind) {
                gaps.push((first_address, format!("an exception handler: {reason}")));
                graph.notes.push(format!("a `catch` or `finally` is missing here: {reason}"));
            }
        }
        let parameters = self.first_parameter..self.first_parameter + self.method.parameters.len() as VarId;
        super::cleanup::clean(self.context, &mut graph, parameters);
        Ok(Lifted { graph, gaps })
    }

    /// The statements which give the variables of a block their values
    fn copies(&mut self, block: usize, state: &State) -> Lift<Block> {
        let joins: Vec<(Location, Join)> = self
            .joins
            .range((block, Location::Register(0))..=(block, Location::Stack(i64::MAX)))
            .filter(|(_, join)| join.form != Form::Unknown)
            .map(|((_, location), join)| (*location, join.clone()))
            .collect();
        let mut copies: Vec<(VarId, Expr)> = Vec::new();
        for (location, join) in joins {
            if copies.iter().any(|(v, _)| *v == join.variable) {
                continue;
            }
            let value = match location {
                Location::Register(register) => state.get(register).clone(),
                Location::Piece(register, offset) => self.narrow(state.get(register), offset.into(), join.size),
                Location::Stack(offset) => self.read_stack(state, offset, join.size),
            };
            let Some(source) = self.join_sources(&join, &[value]).map(|mut s| s.remove(0)) else { continue };
            if source == Expr::Variable(join.variable) {
                continue;
            }
            let of = self.context.variable_type(join.variable);
            // Registers have the bits of numbers, not their values.
            let bits = match (&of, &source) {
                (Type::Primitive(to @ (Primitive::F32 | Primitive::F64)), Expr::Constant(number)) => {
                    number.as_i64().and_then(|bits| super::structs::constant_of(bits, *to))
                }
                _ => None,
            };
            let source = bits.map_or_else(|| self.context.coerce(source, &of), Expr::Constant);
            copies.push((join.variable, source));
        }
        // All variables get their values at the same time, so none may be read after it was changed.
        let mut result = Vec::new();
        while !copies.is_empty() {
            let is_free = |index: usize| {
                let variable = copies[index].0;
                !copies
                    .iter()
                    .enumerate()
                    .any(|(other, (_, value))| other != index && crate::decompile::stack::uses_variable(value, variable))
            };
            if let Some(index) = (0..copies.len()).find(|&i| is_free(i)) {
                let (variable, value) = copies.remove(index);
                result.push(assignment(Expr::Variable(variable), value));
            } else {
                let variable = copies[0].0;
                let old = self.context.add_variable(self.context.variable_type(variable));
                result.push(assignment(Expr::Variable(old), Expr::Variable(variable)));
                for (_, value) in &mut copies {
                    crate::decompile::flow::replace_variable(value, variable, &Expr::Variable(old));
                }
            }
        }
        Ok(result)
    }
}

/// Marks the targets which are already numbers of nodes
const MARK: usize = 1 << (usize::BITS - 1);
