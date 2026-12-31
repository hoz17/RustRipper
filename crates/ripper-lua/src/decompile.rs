//! Finds the statements from which the instructions of a function were made.
//!
//! The compiler of Lua writes the code of a function in the order of its source. So the instructions are read once from the
//! start to the end: values are collected in registers until an instruction has an effect, which ends a statement. The jumps
//! after comparisons are collected too, and are put together to `and`, `or`, `if` and loops by the places to which they go.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use ripper_io::{Error, Result, bail};

use crate::ast::{Block, Call, Closure, Expression, Field, Line, Statement};
use crate::chunk::{Constant, Function};
use crate::locals::{self, Local, Names};
use crate::op::{Op, Operand, Operator, UnaryOperator, Version};

/// The compiler of Lua does not allow more levels of statements.
const MAX_DEPTH: usize = 250;

/// The source code of a function
pub struct Body {
    pub parameters: Vec<Rc<str>>,
    pub is_vararg: bool,
    pub block: Block,
}

/// What a function can see of the functions around it
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Surroundings {
    /// The names of the variables which it uses
    pub captured: Vec<Rc<str>>,
    /// The names of all variables, which hide global variables with the same names
    pub names: Rc<HashSet<Rc<str>>>,
    /// Whether the names of variables were removed from the file, so that the variables have to be guessed
    pub is_stripped: bool,
    /// Whether the function is a field of a table, so its first parameter can be `self`
    pub is_field: bool,
}

/// Finds the source code of a function.
pub fn decompile(version: Version, function: &Function, around: &Surroundings) -> Result<Body> {
    let Some((Op::Return { .. }, end)) = function.code.last().map(|&op| (op, function.code.len() as u32 - 1)) else {
        bail!("the function has no end")
    };
    let locals = if around.is_stripped { locals::guess(version, function, around) } else { locals::read(function)? };
    let parameters: Vec<_> = locals.iter().take(usize::from(function.parameters)).map(|l| l.name.clone()).collect();
    let mut next = parameters.len();
    // Lua 5.1 gives functions with `...` a hidden variable.
    if version == Version::V51 && function.is_vararg && locals.get(next).is_some_and(|l| l.start == 0 && &*l.name == "arg") {
        next += 1;
    }
    let mut decompiler = Decompiler::new(version, function, around, locals, next);
    let mut block = decompiler.block(0, end, None)?;
    let mut labels = BTreeSet::new();
    find_jumps(&mut block, &mut labels);
    if version == Version::V51 && !labels.is_empty() {
        // This version has no `goto`. Its jumps come from `repeat ... until true`, which can be left with `break`.
        for &label in &labels {
            wrap_in_loop(&mut block, label);
        }
        labels.clear();
        find_jumps(&mut block, &mut labels);
        if !labels.is_empty() {
            bail!("a jump has no equivalent in Lua 5.1");
        }
    }
    place_labels(&mut block, &mut labels);
    if !labels.is_empty() || !sees_labels(&block, &mut Vec::new()) {
        bail!("a jump goes into another statement");
    }
    Ok(Body { parameters, is_vararg: function.is_vararg, block })
}

/// A test and the jump after it, or several of them which belong together
#[derive(Clone, Debug)]
struct Node {
    start: u32,
    /// The instruction after the jump
    after: u32,
    target: u32,
    test: Expression,
    /// The jump happens if the truth of the test is this.
    when: bool,
    /// The register which gets the value of the test when the jump happens
    value: Option<u8>,
    /// The register whose value was tested, which therefore still has it after the jump
    tested: Option<u8>,
    /// How many values wait in registers
    waiting: usize,
}

/// The values which were calculated since the start of a statement
#[derive(Default)]
struct State {
    begin: u32,
    /// The end of the block
    end: u32,
    /// Whether only the condition at the start is searched
    is_probe: bool,
    values: Vec<Option<Expression>>,
    /// The instruction after each value, where its variable would start
    starts: Vec<u32>,
    /// Values which were used already. The compiler sometimes uses copies of variables twice.
    spent: Vec<Option<Expression>>,
    waiting: usize,
    /// The register with a call which returns any number of values
    open: Option<u8>,
    /// The assignments of a statement such as `a, b = b, a`, with the last one first
    stores: Vec<(Expression, Expression)>,
    /// The register from which the last value is assigned
    source: Option<u8>,
    /// Whether the last value of an assignment was in a register although it is `nil`, so it was not written in the source
    has_no_last_value: bool,
    /// Calls whose results are not used, as in `local a = f(), g()`
    extras: Vec<Expression>,
    nodes: Vec<Node>,
    /// The tables which are created now
    tables: Vec<NewTable>,
}

struct NewTable {
    register: u8,
    /// The places of the items which wait in registers
    places: Vec<usize>,
    /// How many named fields it has, and how many it can have
    named: u32,
    limit: u32,
}

enum Step {
    /// The statement is complete, and the next one begins here.
    Next(u32),
    /// The statement begins with a condition.
    Branch(Node),
    /// The statement begins without a condition. Only for probes.
    Other,
}

/// Where the parts of an `if` are
enum Layout {
    If { then_end: u32, other: Option<(u32, u32)>, next: u32 },
    Jump,
}

struct Loop {
    /// The start of `while` and `repeat`
    header: Option<u32>,
    last: u32,
    exit: u32,
    is_while: bool,
}

/// A change of the guessed variables, which became necessary at a later instruction
#[derive(Clone, Copy, Debug)]
enum Change {
    Add {
        register: u8,
        start: u32,
        end: u32,
    },
    /// The variables from this register on end earlier, because the register is used for something else.
    End {
        register: u8,
        start: u32,
        end: u32,
        pc: u32,
    },
}

/// A value which a register got
#[derive(Clone, Copy, Debug)]
struct Written {
    /// The start of the statement
    begin: u32,
    start: u32,
    /// The end of the block
    end: u32,
}

struct Decompiler<'a> {
    version: Version,
    function: &'a Function,
    code: &'a [Op],
    captured: &'a [Rc<str>],
    /// The names of variables of the functions around
    outer_names: &'a Rc<HashSet<Rc<str>>>,
    locals: Vec<Local>,
    /// The variables of each register, in the order of their starts
    by_register: Vec<Vec<u32>>,
    /// The first variable which was not declared yet
    next: usize,
    /// The names of variables which could hide a global variable
    names: HashSet<Rc<str>>,
    /// The jumps to each instruction
    sources: HashMap<u32, Vec<u32>>,
    loops: Vec<Loop>,
    /// Whether the variables are guessed. Then values which are used like variables cause [`Change`]s.
    is_guess: bool,
    changes: RefCell<Vec<Change>>,
    change_count: usize,
    /// The registers and starts of variables which turned out to be wrong
    removed: HashSet<(u8, u32)>,
    /// All values of each register
    written: RefCell<Vec<Vec<Written>>>,
    new_names: RefCell<Names>,
    /// Whether the instructions between two are only reached through the first one
    closed: HashMap<(u32, u32), bool>,
    /// Registers which already are `nil` for the next statement
    carried: Vec<u8>,
    depth: usize,
    spare: State,
}

impl State {
    fn reset(&mut self, (begin, end): (u32, u32), is_probe: bool) {
        self.end = end;
        self.starts.clear();
        self.values.clear();
        self.spent.clear();
        self.stores.clear();
        self.extras.clear();
        self.nodes.clear();
        self.tables.clear();
        (self.begin, self.is_probe, self.waiting) = (begin, is_probe, 0);
        (self.open, self.source, self.has_no_last_value) = (None, None, false);
    }

    fn set(&mut self, register: u8, value: Expression, start: u32) {
        let register = usize::from(register);
        if self.values.len() <= register {
            self.values.resize(register + 1, None);
            self.starts.resize(register + 1, 0);
        }
        self.starts[register] = start;
        if self.values[register].replace(value).is_none() {
            self.waiting += 1;
        }
    }

    fn get(&self, register: u8) -> Option<&Expression> {
        self.values.get(usize::from(register))?.as_ref()
    }

    fn take(&mut self, register: u8) -> Option<Expression> {
        let index = usize::from(register);
        let Some(value) = self.values.get_mut(index).and_then(Option::take) else {
            return self.spent.get(index).cloned().flatten();
        };
        self.waiting -= 1;
        if self.spent.len() <= index {
            self.spent.resize(index + 1, None);
        }
        self.spent[index] = value.is_simple().then(|| value.clone());
        Some(value)
    }

    /// The registers whose values were not used yet
    fn waiting_registers(&self) -> Vec<u8> {
        (0..=255).zip(&self.values).filter(|(_, value)| value.is_some()).map(|(register, _)| register).collect()
    }

    /// Reserves places in a new table for the items which wait in the registers after it.
    fn reserve(&mut self, table: u8, count: Option<usize>) -> Result<()> {
        let first = usize::from(table) + 1;
        let waiting = || self.values.iter().skip(first).take_while(|v| v.is_some()).count();
        let count = count.unwrap_or_else(waiting);
        let Some(NewTable { places, .. }) = self.tables.iter_mut().rev().find(|t| t.register == table) else {
            bail!("the items of a table are not in its constructor")
        };
        if let Some(Some(Expression::Table(fields))) = self.values.get_mut(usize::from(table)) {
            while places.len() < count {
                places.push(fields.len());
                fields.push(Field::Reserved);
            }
        }
        Ok(())
    }
}

fn index(object: Expression, key: Expression) -> Expression {
    Expression::Index(Box::new(object), Box::new(key))
}

fn binary(operator: Operator, left: Expression, right: Expression) -> Expression {
    Expression::Binary(operator, Box::new(left), Box::new(right))
}

fn is_test(op: Option<&Op>) -> bool {
    matches!(op, Some(Op::Compare { .. } | Op::Test { .. } | Op::TestSet { .. }))
}

/// Makes a value true or false, if it is something else.
fn to_boolean(value: Expression) -> Expression {
    if value.is_boolean() {
        return value;
    }
    let not = |value| Expression::Unary(UnaryOperator::Not, Box::new(value));
    not(not(value))
}

/// Replaces the values of calls which return several values by the call itself.
fn join_several(values: &mut Vec<Expression>) -> Result<()> {
    let Some(first) = values.iter().position(|v| matches!(v, Expression::Several(..))) else {
        if values.iter().any(|v| matches!(v, Expression::Following(_))) {
            bail!("a value of a call is used alone");
        }
        return Ok(());
    };
    let rest = values.split_off(first + 1);
    let Some(Expression::Several(call, count)) = values.pop() else { unreachable!() };
    let is_complete = rest.iter().enumerate().all(|(i, v)| *v == Expression::Following(i as u8 + 1));
    if !is_complete || rest.len() + 1 != usize::from(count) {
        bail!("the values of a call are not used together");
    }
    values.push(*call);
    Ok(())
}

/// Removes `nil` at the end of the values of new variables, because variables without a value are `nil` anyway.
fn trim_nil(values: &mut Vec<Expression>) {
    while values.last() == Some(&Expression::Nil) {
        // The call before would return more values without it.
        if values.len() > 1 && matches!(values[values.len() - 2], Expression::Call(_) | Expression::Vararg { .. }) {
            return;
        }
        values.pop();
    }
}

impl<'a> Decompiler<'a> {
    /// Must be asked before a statement is written: tests which are still open mean that it is inside of an `if`.
    fn boundary(&self, state: &mut State) -> Result<Option<Step>> {
        if state.nodes.is_empty() {
            return Ok(state.is_probe.then_some(Step::Other));
        }
        let node = state.nodes.swap_remove(0);
        if node.waiting > 0 {
            // These values were calculated before the condition.
            let mut registers = state.waiting_registers();
            registers.truncate(node.waiting);
            return Err(self.unused(state, &registers));
        }
        Ok(Some(Step::Branch(node)))
    }

    /// Must be asked after a statement has taken its values.
    fn finish(&self, state: &State) -> Result<()> {
        if state.waiting > 0 { Err(self.unused(state, &state.waiting_registers())) } else { Ok(()) }
    }

    /// The error for values which do not belong to the statement. If variables are guessed, these are variables.
    fn unused(&self, state: &State, registers: &[u8]) -> Error {
        if self.is_guess {
            let Some(&highest) = registers.last() else { return Error::new("a value is not used") };
            let mut changes = self.changes.borrow_mut();
            // The registers of variables are always below those of other values.
            for register in state.waiting_registers().into_iter().filter(|&r| r <= highest) {
                let start = state.starts[usize::from(register)];
                // Several values of one call belong to one declaration.
                let (first, count) = match state.get(register) {
                    Some(Expression::Several(_, count)) => (register, *count),
                    Some(Expression::Following(place)) => (register.saturating_sub(*place), *place + 1),
                    _ => (register, 1),
                };
                changes.extend((0..count).map(|i| Change::Add { register: first.saturating_add(i), start, end: state.end }));
            }
        }
        Error::new(format!("values are not used in the statement at instruction {}", state.begin))
    }

    /// Keeps a value in a register until something uses it.
    fn put(&self, state: &mut State, register: u8, value: Expression, start: u32) -> Result<()> {
        if self.is_guess && state.get(register).is_some() {
            return Err(self.unused(state, &[register]));
        }
        self.remember(state, register, start);
        state.set(register, value, start);
        Ok(())
    }

    fn remember(&self, state: &State, register: u8, start: u32) {
        if self.is_guess {
            let list = &mut self.written.borrow_mut()[usize::from(register)];
            while list.pop_if(|w| w.start >= start).is_some() {}
            list.push(Written { begin: state.begin, start, end: state.end });
        }
    }

    /// The compiler puts results into the lowest free register, so values in lower registers belong to variables. Operands are
    /// calculated in their order.
    fn check_operands(&self, state: &State, to: Option<u8>, operands: &[Operand], pc: u32) -> Result<()> {
        if !self.is_guess || to.is_some_and(|to| self.is_late_key(to, pc)) {
            return Ok(());
        }
        // Constants come into a register after the other operand was calculated.
        let is_late = |r: u8, value: &Expression| state.starts[usize::from(r)] == pc && value.is_constant();
        let is_waiting =
            |o: &Operand| if let Operand::Register(r) = o { state.get(*r).filter(|v| !is_late(*r, v)).map(|_| *r) } else { None };
        let registers: Vec<u8> = operands.iter().filter_map(is_waiting).collect();
        let to = to.filter(|&to| self.local_at(to, pc).is_none());
        for (i, &register) in registers.iter().enumerate() {
            if to.is_some_and(|to| register < to) || registers[..i].iter().any(|&r| r > register) {
                return Err(self.unused(state, &[register]));
            }
        }
        Ok(())
    }

    /// A value from before a condition cannot be used inside of what the condition decides about.
    fn check_condition(&self, state: &State, register: u8) -> Result<()> {
        if self.is_guess && !state.nodes.is_empty() {
            let place = state.waiting_registers().iter().position(|&r| r == register);
            if place.is_some_and(|place| state.nodes.iter().any(|n| n.waiting > place)) {
                return Err(self.unused(state, &[register]));
            }
        }
        Ok(())
    }

    /// In `captured[key]`, the captured variable comes into the register below the key after the key was calculated.
    fn is_late_key(&self, to: u8, pc: u32) -> bool {
        matches!(self.code.get(self.after(pc) as usize), Some(Op::GetUpvalue { to: next, .. }) if next + 1 == to)
    }

    /// A statement calculates its first value in the lowest free register, so the registers below it belong to variables.
    fn check_below(&self, state: &State, pc: u32) -> Result<()> {
        if !self.is_guess || state.is_probe {
            return Ok(());
        }
        let to = match self.code[pc as usize] {
            Op::Load { to, .. }
            | Op::Move { to, .. }
            | Op::GetUpvalue { to, .. }
            | Op::GetUpTable { to, .. }
            | Op::GetGlobal { to, .. }
            | Op::GetTable { to, .. }
            | Op::Method { to, .. }
            | Op::NewTable { to, .. } => to,
            _ => return Ok(()),
        };
        if self.local_at(to, pc).is_some() {
            return Ok(());
        }
        if self.is_late_key(to, pc) {
            return Ok(());
        }
        let written = self.written.borrow();
        let mut changes = Vec::new();
        for register in (0..to).rev().take_while(|&r| self.local_at(r, pc).is_none()) {
            let value = written[usize::from(register)].iter().rev().find(|w| w.start <= pc && w.end > pc);
            let Some(&Written { start, end, .. }) = value.filter(|w| !self.removed.contains(&(register, w.start))) else { return Ok(()) };
            changes.push(Change::Add { register, start, end });
        }
        if changes.is_empty() {
            return Ok(());
        }
        self.changes.borrow_mut().append(&mut changes);
        bail!("the registers below {to} are not used at instruction {pc}")
    }

    /// Some instructions only use registers which are free. If such a register has a guessed variable, that has ended before.
    fn check_free(&self, state: &State, register: u8, pc: u32, is_written_before: bool) -> Result<()> {
        if !self.is_guess {
            return Ok(());
        }
        let Some(local) = self.local_at(register, pc).filter(|l| l.is_guess) else { return Ok(()) };
        let end = if is_written_before {
            self.written.borrow()[usize::from(register)].iter().rev().find(|w| w.start <= pc).map_or(0, |w| w.begin)
        } else {
            state.begin
        };
        self.changes.borrow_mut().push(Change::End { register, start: local.start, end, pc });
        bail!("register {register} is used twice at instruction {pc}")
    }

    /// Changes the guessed variables, if they are in the block which began at an instruction.
    fn apply_changes(&mut self, begin: u32, end: u32) -> Option<u32> {
        let start = |change: &Change| match change {
            Change::Add { start, .. } | Change::End { start, .. } => *start,
        };
        let first = self.changes.borrow().iter().map(start).min()?;
        if (first <= begin && begin > 0) || first > end {
            return None;
        }
        self.change_count += 1;
        if self.change_count > 1000 + 2 * self.code.len() {
            return None;
        }
        let mut is_changed = false;
        for change in self.changes.take() {
            match change {
                Change::Add { register, start, end } => {
                    if self.removed.contains(&(register, start)) {
                        return None;
                    }
                    let is_new = !self.locals.iter().any(|l| l.register == register && l.start == start);
                    is_changed |= is_new;
                    if is_new {
                        // A variable before it cannot be in the same register at the same time.
                        self.locals
                            .iter_mut()
                            .filter(|l| l.register == register && l.start < start && l.end > start)
                            .for_each(|l| l.end = start);
                        let at = self.locals.partition_point(|l| (l.start, l.register) < (start, register));
                        self.locals.insert(at, Local { name: "".into(), register, start, end, is_guess: true });
                    }
                }
                Change::End { register, end, pc, start: _ } => {
                    let is_active = |l: &Local| l.is_guess && l.register >= register && l.start <= pc && l.end > end;
                    is_changed |= self.locals.iter().any(is_active);
                    self.locals.iter_mut().filter(|l| is_active(l)).for_each(|l| l.end = end);
                    let is_wrong = |l: &Local| l.is_guess && l.end < l.start;
                    self.removed.extend(self.locals.iter().filter(|l| is_wrong(l)).map(|l| (l.register, l.start)));
                    self.locals.retain(|l| !is_wrong(l));
                }
            }
        }
        self.sort_locals();
        is_changed.then_some(first)
    }

    fn new(version: Version, function: &'a Function, around: &'a Surroundings, locals: Vec<Local>, next: usize) -> Self {
        let code = &function.code;
        let mut sources: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pc, op) in code.iter().enumerate() {
            if let Op::Jump { target } = op {
                sources.entry(*target).or_default().push(pc as u32);
            }
        }
        let names = locals.iter().map(|l| l.name.clone()).collect();
        let mut result = Self {
            version,
            function,
            code,
            captured: &around.captured,
            outer_names: &around.names,
            locals,
            by_register: Vec::new(),
            next,
            names,
            sources,
            loops: Vec::new(),
            is_guess: around.is_stripped,
            changes: RefCell::default(),
            change_count: 0,
            removed: HashSet::new(),
            written: RefCell::new(vec![Vec::new(); 256]),
            new_names: RefCell::new(Names::new(function, around)),
            closed: HashMap::new(),
            carried: Vec::new(),
            depth: 0,
            spare: State::default(),
        };
        result.sort_locals();
        result
    }

    fn sort_locals(&mut self) {
        self.by_register = vec![Vec::new(); 256];
        for (i, local) in self.locals.iter().enumerate() {
            self.by_register[usize::from(local.register)].push(i as u32);
        }
    }

    fn local_at(&self, register: u8, pc: u32) -> Option<&Local> {
        let list = &self.by_register[usize::from(register)];
        let count = list.partition_point(|&i| self.locals[i as usize].start <= pc);
        // Variables whose scope is empty can start at the same place.
        list[..count].iter().rev().map(|&i| &self.locals[i as usize]).take_while(|l| l.end >= l.start).find(|l| l.end > pc)
    }

    /// Where the program really goes from here, because the compiler leads jumps to other jumps directly to their targets
    fn destination(&self, mut pc: u32) -> u32 {
        for _ in 0..100 {
            pc = match self.code.get(pc as usize) {
                Some(Op::Close) => pc + 1,
                Some(Op::Jump { target }) => *target,
                _ => break,
            };
        }
        pc
    }

    fn is_same(&self, a: u32, b: u32) -> bool {
        a == b || self.destination(a) == self.destination(b)
    }

    /// The target of a jump which does not depend on a test
    fn plain_jump(&self, pc: u32) -> Option<u32> {
        match self.code.get(pc as usize) {
            Some(Op::Jump { target }) if pc == 0 || !is_test(self.code.get(pc as usize - 1)) => Some(*target),
            _ => None,
        }
    }

    fn after(&self, pc: u32) -> u32 {
        let rest = self.code.get(pc as usize + 1..).unwrap_or_default();
        pc + 1 + rest.iter().take_while(|op| **op == Op::Nothing).count() as u32
    }

    fn constant(&self, index: u32) -> Result<Expression> {
        Ok(match self.function.constants.get(index as usize) {
            Some(Constant::Nil) => Expression::Nil,
            Some(Constant::Boolean(value)) => Expression::Boolean(*value),
            Some(Constant::Integer(value)) => Expression::Integer(*value),
            Some(Constant::Float(value)) => Expression::Float(*value),
            Some(Constant::String(value)) => Expression::String(value.clone()),
            None => bail!("a constant is missing"),
        })
    }

    fn captured_name(&self, index: u8) -> Result<Rc<str>> {
        self.captured.get(usize::from(index)).cloned().map_or_else(|| bail!("a captured variable is missing"), Ok)
    }

    fn read(&self, state: &mut State, register: u8, pc: u32) -> Result<Expression> {
        if let Some(local) = self.local_at(register, pc) {
            return Ok(Expression::Name(local.name.clone()));
        }
        self.check_condition(state, register)?;
        let is_spent = self.is_guess && state.get(register).is_none();
        match state.take(register).filter(|_| !is_spent) {
            Some(value) => {
                if value == Expression::Nil && state.stores.is_empty() {
                    state.has_no_last_value = true;
                }
                Ok(value)
            }
            // Lua 5.1 does not write `nil` into registers at the start of a function, because they are empty.
            None if self.version == Version::V51 && state.begin == 0 && !self.is_guess => Ok(Expression::Nil),
            None => {
                if self.is_guess {
                    // The value was used before, so it is a variable. It is in a block which has not ended yet.
                    let written = self.written.borrow();
                    let mut values = written[usize::from(register)].iter().rev().filter(|w| w.start <= pc);
                    // A variable can have ended too late, so that it still got the first value of this statement.
                    let is_last = |l: &&Local| l.is_guess && l.register == register && l.end <= pc;
                    let ended = self.locals.iter().rev().find(is_last);
                    if let Some(local) = ended
                        && let Some(last) = values.clone().next()
                        && last.start > local.start
                        && local.end >= last.start
                    {
                        self.changes.borrow_mut().push(Change::End { register, start: local.start, end: last.begin, pc: local.end - 1 });
                    } else if let Some(&Written { start, end, .. }) = values.find(|w| w.end > pc) {
                        self.changes.borrow_mut().push(Change::Add { register, start, end });
                    } else if self.version == Version::V51 {
                        let end = self.code.len() as u32;
                        let first = self.function.parameters;
                        let new = (first..=register).filter(|&r| self.local_at(r, 0).is_none());
                        self.changes.borrow_mut().extend(new.map(|register| Change::Add { register, start: 0, end }));
                    }
                }
                bail!("register {register} has no value at instruction {pc}")
            }
        }
    }

    fn operand(&self, state: &mut State, operand: Operand, pc: u32) -> Result<Expression> {
        match operand {
            Operand::Register(register) => {
                self.check_single(state, register)?;
                self.read(state, register, pc)
            }
            Operand::Constant(index) => self.constant(index),
            Operand::Integer(value) => Ok(Expression::Integer(value)),
            Operand::Float(value) => Ok(Expression::Float(value)),
        }
    }

    /// Several values of a call are only used together by assignments, declarations and loops.
    fn check_single(&self, state: &State, register: u8) -> Result<()> {
        if self.is_guess && matches!(state.get(register), Some(Expression::Several(..) | Expression::Following(_))) {
            return Err(self.unused(state, &[register]));
        }
        Ok(())
    }

    /// A value which is assigned
    fn stored(&self, state: &mut State, operand: Operand, pc: u32) -> Result<Expression> {
        let result = match operand {
            Operand::Register(register) => self.read(state, register, pc),
            _ => self.operand(state, operand, pc),
        };
        state.source = match operand {
            Operand::Register(register) if self.local_at(register, pc).is_none() => Some(register),
            _ => None,
        };
        result
    }

    fn global(&self, name: Expression, pc: u32) -> Expression {
        if let Expression::String(bytes) = &name
            && let Ok(text) = std::str::from_utf8(bytes)
            && crate::print::is_identifier(text)
        {
            let is_hidden = self.outer_names.contains(text)
                || (self.names.contains(text) && self.locals.iter().any(|l| l.start <= pc && pc < l.end && &*l.name == text));
            if !is_hidden {
                return Expression::name(text);
            }
        }
        index(Expression::name(if self.version == Version::V51 { "_G" } else { "_ENV" }), name)
    }

    fn captured_field(&self, table: u8, key: Expression, pc: u32) -> Result<Expression> {
        let name = self.captured_name(table)?;
        Ok(if &*name == "_ENV" { self.global(key, pc) } else { index(Expression::Name(name), key) })
    }

    /// Values from `first` on. Without a count, the last one is the call which returns any number of values.
    fn collect(&self, state: &mut State, first: u8, count: Option<u8>, pc: u32) -> Result<Vec<Expression>> {
        let end = match (count, state.open.take()) {
            (Some(count), _) => u16::from(first) + u16::from(count),
            (None, Some(open)) => u16::from(open) + 1,
            (None, None) => bail!("a call with any number of results is missing"),
        };
        let mut result = Vec::with_capacity(usize::from(end.saturating_sub(u16::from(first))));
        for register in u16::from(first)..end.min(256) {
            let register = register as u8;
            // Several values of one call stay together here.
            let is_several = matches!(state.get(register), Some(Expression::Several(..)));
            result.push(if is_several { state.take(register).unwrap_or(Expression::Nil) } else { self.read(state, register, pc)? });
        }
        join_several(&mut result)?;
        Ok(result)
    }

    /// The last jump back to an instruction, if a loop begins there which was not found yet
    fn loop_end(&mut self, pc: u32, end: u32) -> Option<u32> {
        let sources = self.sources.get(&pc)?;
        let mut limit = end;
        for open in self.loops.iter().filter(|l| l.header == Some(pc)) {
            if open.is_while {
                return None;
            }
            limit = limit.min(open.last);
        }
        let count = sources.partition_point(|&s| s < limit);
        for i in (0..count).rev() {
            let last = self.sources[&pc][i];
            if last < pc {
                break;
            }
            let is_closed = match self.closed.get(&(pc, last)) {
                Some(&is_closed) => is_closed,
                None => {
                    // Something else can jump into the instructions if they were written with `goto`.
                    let inside = pc..=last;
                    let is_closed = (pc + 1..=last).all(|t| self.sources.get(&t).is_none_or(|s| s.iter().all(|s| inside.contains(s))));
                    self.closed.insert((pc, last), is_closed);
                    is_closed
                }
            };
            if is_closed {
                return Some(last);
            }
        }
        None
    }

    /// Reads statements up to an instruction. With `until`, the block ends with a condition that jumps to that instruction.
    fn block(&mut self, begin: u32, end: u32, mut until: Option<(u32, &mut Option<Expression>)>) -> Result<Block> {
        let (depth, loops) = (self.depth, self.loops.len());
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            bail!("the statements are nested too deeply");
        }
        let mut out = Vec::new();
        // The places to which the function goes back when it finds that a value belongs to a variable
        let mut places = Vec::new();
        let mut pc = begin;
        while pc < end {
            if self.is_guess {
                places.push((pc, out.len(), self.next));
            }
            match self.block_statement(pc, end, &mut until, &mut out) {
                Ok(next) => pc = next,
                Err(error) => {
                    let Some(start) = self.apply_changes(begin, end) else { return Err(error) };
                    let place = places.iter().rposition(|p| p.0 < start).unwrap_or(0);
                    let count;
                    (pc, count, self.next) = places[place];
                    places.truncate(place);
                    out.truncate(count);
                    self.loops.truncate(loops);
                    self.depth = depth + 1;
                    self.carried.clear();
                }
            }
        }
        // A place for a label at the end
        out.push(Line { pc: end, statement: Statement::Label(u32::MAX) });
        self.depth -= 1;
        Ok(out)
    }

    /// Reads the next statement of a block and returns the instruction after it.
    fn block_statement(&mut self, pc: u32, end: u32, until: &mut Option<(u32, &mut Option<Expression>)>, out: &mut Block) -> Result<u32> {
        // Labels are before these, because they belong to the end of a statement.
        if self.code[pc as usize] == Op::Close {
            return Ok(pc + 1);
        }
        if let Some(last) = self.loop_end(pc, end) {
            let statement = self.loop_statement(pc, last)?;
            out.push(Line { pc, statement });
            return Ok(last + 1);
        }
        let count = out.len();
        let first_local = self.next;
        match self.scan(pc, end, out, false)? {
            Step::Next(next) => {
                if next <= pc && out.len() == count {
                    bail!("instruction {pc} has no meaning");
                }
                let is_local = matches!(out.last(), Some(Line { statement: Statement::Local { .. } | Statement::LocalFunction(..), .. }));
                let scope = self.locals.get(first_local).map_or(end, |l| l.end);
                if is_local && out.len() > count && self.ends_before(scope, end) && scope >= next {
                    // The variable ends before the block, so it was in a block of its own.
                    let rest = self.block(next, scope, None)?;
                    let declaration = out.pop().expect("the declaration was added");
                    let start = declaration.pc;
                    let inner = std::iter::once(declaration).chain(rest).collect();
                    out.push(Line { pc: start, statement: Statement::Do(inner) });
                    return Ok(scope);
                }
                Ok(next)
            }
            Step::Branch(node) => {
                if let Some((target, condition)) = until
                    && node.after == end
                    && node.target == *target
                {
                    **condition = Some(if node.when { node.test.opposite() } else { node.test });
                    return Ok(end);
                }
                self.branch(node, pc, end, out)
            }
            Step::Other => unreachable!("this is only for probes"),
        }
    }

    /// The condition with which the instructions begin, if they do
    fn probe(&mut self, begin: u32, end: u32) -> Result<Option<Node>> {
        let next = self.next;
        let result = self.scan(begin, end, &mut Vec::new(), true);
        self.next = next;
        match result {
            Ok(Step::Branch(node)) if node.value.is_none() => Ok(Some(node)),
            Err(error) if !self.changes.borrow().is_empty() => Err(error),
            _ => Ok(None),
        }
    }

    fn ends_before(&self, scope: u32, end: u32) -> bool {
        scope < end && self.code[scope as usize..end as usize].iter().any(|op| !matches!(op, Op::Close | Op::Nothing))
    }

    fn loop_statement(&mut self, header: u32, last: u32) -> Result<Statement> {
        let exit = last + 1;
        if self.plain_jump(last).is_none() {
            return self.repeat_statement(header, last, exit, exit, header);
        }
        self.loops.push(Loop { header: Some(header), last, exit, is_while: true });
        if let Some(node) = self.probe(header, last)?
            && self.is_same(node.target, exit)
            && node.after <= last
        {
            let body = self.block(node.after, last, None)?;
            self.loops.pop();
            return Ok(Statement::While(if node.when { node.test.opposite() } else { node.test }, body));
        }
        // `repeat` with variables which functions have captured: they are closed before the jump back.
        if last >= header + 3
            && self.code[last as usize - 1] == Op::Close
            && self.plain_jump(last - 2).is_some_and(|t| self.is_same(t, exit))
            && self.sources.get(&(last - 1)).is_some_and(|s| s.iter().any(|&s| s < last && self.plain_jump(s).is_none()))
        {
            self.loops.pop();
            let mut end = last - 2;
            while end > header && self.code[end as usize - 1] == Op::Close {
                end -= 1;
            }
            return self.repeat_statement(header, last, exit, end, last - 1);
        }
        let body = self.block(header, last, None)?;
        self.loops.pop();
        Ok(Statement::While(Expression::Boolean(true), body))
    }

    fn repeat_statement(&mut self, header: u32, last: u32, exit: u32, end: u32, target: u32) -> Result<Statement> {
        self.loops.push(Loop { header: Some(header), last, exit, is_while: false });
        let mut condition = None;
        let body = self.block(header, end, Some((target, &mut condition)))?;
        self.loops.pop();
        let Some(condition) = condition else { bail!("the condition of a loop is not at its end") };
        Ok(Statement::Repeat(body, condition))
    }

    fn layout(&self, node: &Node, end: u32) -> Layout {
        let (start, target) = (node.after, node.target);
        let leads_to_end = |jump: u32| self.is_same(jump, end);
        let then_end = if (start..=end).contains(&target) {
            target
        } else if leads_to_end(target) {
            end
        } else {
            // If the part after `else` begins with a jump, the condition jumps directly to the target of that.
            let sources = self.sources.get(&target).map_or(&[][..], Vec::as_slice);
            let Some(&other) = sources.get(sources.partition_point(|&s| s < start)) else { return Layout::Jump };
            let is_else = other < end
                && other > start
                && self.plain_jump(other).is_some()
                && self.plain_jump(other - 1).is_some_and(|t| (t > other && t <= end) || leads_to_end(t));
            if !is_else {
                return Layout::Jump;
            }
            other
        };
        if then_end > start
            && let Some(jump) = self.plain_jump(then_end - 1)
        {
            if (then_end..=end).contains(&jump) {
                return Layout::If { then_end: then_end - 1, other: Some((then_end, jump)), next: jump };
            }
            // A jump back into the body belongs to a loop in it.
            if !(start..then_end).contains(&jump) && leads_to_end(jump) {
                let other = (then_end < end).then_some((then_end, end));
                return Layout::If { then_end: then_end - 1, other, next: end };
            }
        }
        Layout::If { then_end, other: None, next: then_end }
    }

    /// Writes the `if` which begins with a condition, and returns the instruction after it.
    fn branch(&mut self, mut node: Node, pc: u32, mut end: u32, out: &mut Block) -> Result<u32> {
        let mut arms = Vec::new();
        let mut result = None;
        loop {
            if node.value.is_some() {
                bail!("a condition at instruction {} has a value which is not used", node.start);
            }
            let condition = if node.when { node.test.clone().opposite() } else { node.test.clone() };
            let Layout::If { then_end, other, next } = self.layout(&node, end) else {
                let jump = vec![Line { pc: node.after, statement: self.jump_statement(node.target) }];
                out.push(Line { pc, statement: Statement::If { arms: vec![(condition.opposite(), jump)], other: None } });
                return Ok(node.after);
            };
            let next = *result.get_or_insert(next);
            let body = self.block(node.after, then_end, None)?;
            arms.push((condition, body));
            let Some((from, to)) = other else {
                out.push(Line { pc, statement: Statement::If { arms, other: None } });
                return Ok(next);
            };
            // The part after `else` can be another `if`.
            if from < to
                && self.loop_end(from, to).is_none()
                && let Some(second) = self.probe(from, to)?
                && matches!(self.layout(&second, to), Layout::If { next, .. } if next == to)
            {
                (node, end) = (second, to);
                continue;
            }
            let other = self.block(from, to, None)?;
            out.push(Line { pc, statement: Statement::If { arms, other: Some(other) } });
            return Ok(next);
        }
    }

    fn jump_statement(&self, target: u32) -> Statement {
        if let Some(innermost) = self.loops.last() {
            if self.is_same(target, innermost.exit) {
                return Statement::Break;
            }
            // A jump to the start of the loop goes to the end of its body in the source.
            if innermost.is_while && innermost.header == Some(target) {
                return Statement::Goto(innermost.last);
            }
        }
        let mut target = target;
        while self.code.get(target as usize) == Some(&Op::Close) {
            target += 1;
        }
        Statement::Goto(target)
    }

    fn push_node(&self, state: &mut State, mut node: Node) {
        while let Some(before) = state.nodes.last() {
            // The second test must be reached only through the first one.
            let is_alone = before.waiting == node.waiting
                && self.sources.get(&before.after).is_none_or(|s| s.iter().all(|&s| (before.start..before.after).contains(&s)));
            if !is_alone {
                break;
            }
            let has_same_value = before.value == node.value
                || (before.value.is_none() && before.tested.is_some() && before.tested == node.value)
                || (node.value.is_none() && node.tested.is_some() && node.tested == before.value);
            let has_value = before.value.is_some() || node.value.is_some();
            let is_same_target = self.is_same(before.target, node.target);
            let (operator, is_changed) = if is_same_target && has_same_value && (!has_value || before.when == node.when) {
                (if node.when { Operator::Or } else { Operator::And }, before.when != node.when)
            } else if before.value.is_none() && self.is_same(before.target, node.after) {
                (if node.when { Operator::And } else { Operator::Or }, before.when == node.when)
            } else {
                break;
            };
            let before = state.nodes.pop().expect("there is a test before");
            let left = if is_changed { before.test.opposite() } else { before.test };
            // The value of the first test does not matter if it leads to what follows after the second one.
            let tested = if !is_same_target || before.tested == node.tested { node.tested } else { None };
            let value = if is_same_target { before.value.or(node.value) } else { node.value };
            node = Node { start: before.start, test: binary(operator, left, node.test), value, tested, ..node };
        }
        state.nodes.push(node);
    }

    /// Puts tests before a value, which skip it, together with it: `a and value`.
    fn complete(&self, state: &mut State, register: u8, mut value: Expression, next: u32, is_local: bool) -> Expression {
        while let Some(node) = state.nodes.last() {
            let keeps_value = node.value == Some(register) || (node.value.is_none() && node.tested == Some(register) && !is_local);
            if !keeps_value || !self.is_same(node.target, next) {
                break;
            }
            let node = state.nodes.pop().expect("there is a test");
            value = binary(if node.when { Operator::Or } else { Operator::And }, node.test, value);
        }
        value
    }

    /// The same for a table, whose fields follow after the instruction which creates it: `a or { b = 1 }`
    fn complete_table(&self, state: &mut State, table: u8, next: u32) {
        let keeps_value = |n: &Node| n.value == Some(table) || (n.value.is_none() && n.tested == Some(table));
        if state.nodes.last().is_some_and(|n| keeps_value(n) && self.is_same(n.target, next))
            && let Some(value) = state.take(table)
        {
            let value = self.complete(state, table, value, next, false);
            state.set(table, value, next);
        } else if let Some(start) = state.starts.get_mut(usize::from(table)) {
            // A variable with the table starts after all of its fields.
            *start = next;
            self.remember(state, table, next);
        }
    }

    /// The compiler writes two instructions which load `false` and `true` for tests that need those as values. Changes such
    /// tests so that they skip the value instead.
    fn load_booleans(&self, state: &mut State, register: u8, load: u32) {
        let next = load + 2;
        for node in state.nodes.iter_mut().rev() {
            if node.target != load && node.target != load + 1 {
                if self.is_same(node.target, next) && (node.value == Some(register) || node.tested == Some(register)) {
                    continue;
                }
                break;
            }
            let when = node.target == load + 1;
            let test = std::mem::replace(&mut node.test, Expression::Nil);
            node.test = to_boolean(if node.when == when { test } else { test.opposite() });
            (node.when, node.target, node.value) = (when, next, Some(register));
        }
    }

    /// Puts a value into a register. This is an assignment if the register belongs to a variable.
    fn write(&self, state: &mut State, register: u8, mut value: Expression, pc: u32, out: &mut Block) -> Result<Option<Step>> {
        let mut next = self.after(pc);
        let local = self.local_at(register, pc);
        if let Some(local) = local.filter(|l| l.is_guess)
            && self.is_function(register, next)
        {
            self.changes.borrow_mut().push(Change::End { register, start: local.start, end: state.begin, pc });
            bail!("register {register} is used twice at instruction {pc}");
        }
        if local.is_some()
            && let Some(target) = self.plain_jump(next)
            && matches!(self.code.get(next as usize + 1), Some(Op::Boolean { to, value: false, skips: true }) if *to == register)
            && self.is_same(target, next + 3)
            && !state.nodes.is_empty()
        {
            self.load_booleans(state, register, next + 1);
            next += 3;
        }
        value = self.complete(state, register, value, next, local.is_some());
        match local {
            Some(local) => {
                self.remember(state, register, next);
                self.store(state, Expression::Name(local.name.clone()), value, next, out)
            }
            None => self.put(state, register, value, next).map(|()| None),
        }
    }

    /// Whether the value of a register is the function of a call that follows. Then the register does not belong to a variable.
    fn is_function(&self, register: u8, next: u32) -> bool {
        for op in &self.code[next as usize..] {
            match *op {
                Op::Call { function, .. } if function == register => return true,
                Op::Call { results: Some(0), .. }
                | Op::SetUpTable { .. }
                | Op::SetUpvalue { .. }
                | Op::SetGlobal { .. }
                | Op::Return { .. }
                | Op::ForPrepare { .. }
                | Op::ForLoop { .. }
                | Op::IteratePrepare { .. }
                | Op::IterateCall { .. }
                | Op::Close => return false,
                Op::GetTable { to, table, key } if to == register && table == register && key != Operand::Register(register) => {}
                Op::SetTable { table, .. } if table <= register => return false,
                _ if op.reads(register) || (0..=register).any(|r| op.writes(r)) => return false,
                _ => {}
            }
        }
        false
    }

    /// Whether the next instruction assigns another value that was calculated already, as in `a, b = b, a`
    fn continues_assignment(&self, state: &State, next: u32, is_from_register: bool) -> bool {
        let source = match self.code.get(next as usize) {
            Some(Op::SetTable { value: Operand::Register(r), .. } | Op::SetUpTable { value: Operand::Register(r), .. }) => *r,
            Some(Op::SetUpvalue { from, .. } | Op::SetGlobal { from, .. }) => *from,
            Some(Op::Move { to, from }) if to < from => *from,
            _ => return false,
        };
        let Some(value) = state.get(source) else { return false };
        // `local x = t.a; y = 1; z = x` has the same instructions as `z, y = t.a, 1`, but it is much more common.
        value.is_constant()
            || state.stores.len() > 1
            || is_from_register
            || state.stores.first().is_some_and(|(target, _)| value.contains(target))
    }

    /// Assigns a value. Nothing is written while other values wait, because then the assignment has several targets.
    fn store(&self, state: &mut State, target: Expression, value: Expression, next: u32, out: &mut Block) -> Result<Option<Step>> {
        if let Some(step) = self.boundary(state)? {
            return Ok(Some(step));
        }
        state.stores.push((target, value));
        // The values of targets which come before have lower registers. Values after the last target are not used.
        let source = state.source.take();
        if state.values.iter().take(source.map_or(256, usize::from)).any(Option::is_some) {
            if self.is_guess && !self.continues_assignment(state, next, source.is_some()) {
                self.finish(state)?;
            }
            return Ok(None);
        }
        if self.is_guess {
            self.finish(state)?;
        }
        let mut extras: Vec<_> = state.values.iter_mut().filter_map(Option::take).collect();
        state.waiting = 0;
        extras.append(&mut state.extras);
        let (targets, mut values): (Vec<_>, Vec<_>) = state.stores.drain(..).rev().unzip();
        join_several(&mut values)?;
        if state.has_no_last_value && targets.len() > 1 {
            trim_nil(&mut values);
            if values.is_empty() {
                values.push(Expression::Nil);
            }
        }
        values.append(&mut extras);
        out.push(Line { pc: state.begin, statement: Statement::Assign { targets, values } });
        Ok(Some(Step::Next(next)))
    }

    fn scan(&mut self, begin: u32, end: u32, out: &mut Block, is_probe: bool) -> Result<Step> {
        let mut state = std::mem::take(&mut self.spare);
        state.reset((begin, end), is_probe);
        for &register in &self.carried {
            state.set(register, Expression::Nil, begin);
        }
        if !is_probe {
            self.carried.clear();
        }
        let result = self.scan_with(&mut state, end, out);
        self.spare = state;
        result
    }

    /// Reads one statement.
    fn scan_with(&mut self, state: &mut State, end: u32, out: &mut Block) -> Result<Step> {
        let mut pc = state.begin;
        loop {
            let is_loop = matches!(self.code[pc as usize], Op::ForPrepare { .. } | Op::IteratePrepare { .. });
            if let Some(local) = self.locals.get(self.next)
                && local.start == pc
                && !is_loop
                && (pc < end || local.end <= pc || state.waiting > 0)
            {
                if let Some(step) = self.boundary(state)? {
                    return Ok(step);
                }
                return self.declare(state, pc, out);
            }
            if pc >= end {
                if let Some(step) = self.boundary(state)? {
                    return Ok(step);
                }
                self.finish(state)?;
                if !state.stores.is_empty() {
                    bail!("values are not used at instruction {pc}");
                }
                return Ok(Step::Next(end));
            }
            // Loops begin with a new statement.
            let has_values = !state.nodes.is_empty() || (self.is_guess && state.waiting > 0);
            if has_values && pc > state.begin && self.loop_end(pc, end).is_some() {
                if let Some(step) = self.boundary(state)? {
                    return Ok(step);
                }
                self.finish(state)?;
            }
            if pc == state.begin {
                self.check_below(state, pc)?;
            }
            let mut next = self.after(pc);
            state.source = None;
            let step = match self.code[pc as usize] {
                Op::ToBeClosed { from } if self.is_guess && state.get(from).is_some() => return Err(self.unused(state, &[from])),
                Op::Nothing | Op::ToBeClosed { .. } | Op::ForLoop { .. } | Op::IterateCall { .. } | Op::IterateLoop { .. } => None,
                Op::Close => {
                    if let Some(step) = self.boundary(state)? {
                        return Ok(step);
                    }
                    if self.is_guess {
                        self.finish(state)?;
                    }
                    if state.waiting == 0 { Some(Step::Next(next)) } else { None }
                }
                Op::Load { to, value } => {
                    let value = self.operand(state, value, pc)?;
                    self.write(state, to, value, pc, out)?
                }
                Op::Boolean { to, value: false, skips: true } => {
                    next = pc + 2;
                    let Some(node) = state.nodes.pop_if(|n| n.after == pc && n.target == pc + 1) else {
                        bail!("a comparison before instruction {pc} is missing")
                    };
                    let value = to_boolean(if node.when { node.test } else { node.test.opposite() });
                    self.load_booleans(state, to, pc);
                    let local = self.local_at(to, pc).map(|l| l.name.clone());
                    let value = self.complete(state, to, value, next, local.is_some());
                    match local {
                        Some(name) => {
                            self.remember(state, to, next);
                            self.store(state, Expression::Name(name), value, next, out)?
                        }
                        None => {
                            self.put(state, to, value, next)?;
                            None
                        }
                    }
                }
                Op::Boolean { to, value, .. } => self.write(state, to, Expression::Boolean(value), pc, out)?,
                Op::Nil { to, last } if to < last => {
                    // The compiler joins `a = nil` with the following `b = nil` and also with a new variable.
                    let variables: Vec<_> = (to..=last).map_while(|r| Some(self.local_at(r, pc)?.name.clone())).collect();
                    if !variables.is_empty()
                        && let Some(step) = self.boundary(state)?
                    {
                        return Ok(step);
                    }
                    let first = to.saturating_add(variables.len() as u8);
                    for name in variables {
                        let (targets, values) = (vec![Expression::Name(name)], vec![Expression::Nil]);
                        out.push(Line { pc: state.begin, statement: Statement::Assign { targets, values } });
                    }
                    if first > last {
                        return Ok(Step::Next(next));
                    }
                    for register in first..=last {
                        self.put(state, register, Expression::Nil, next)?;
                    }
                    None
                }
                Op::Nil { to, .. } => self.write(state, to, Expression::Nil, pc, out)?,
                Op::Move { to, from } => {
                    self.check_operands(state, Some(to), &[Operand::Register(from)], pc)?;
                    let value = self.stored(state, Operand::Register(from), pc)?;
                    self.write(state, to, value, pc, out)?
                }
                Op::GetUpvalue { to, index } => {
                    let value = Expression::Name(self.captured_name(index)?);
                    self.write(state, to, value, pc, out)?
                }
                Op::SetUpvalue { index, from } => {
                    let value = self.stored(state, Operand::Register(from), pc)?;
                    self.store(state, Expression::Name(self.captured_name(index)?), value, next, out)?
                }
                Op::GetGlobal { to, name } => {
                    let value = self.global(self.constant(name)?, pc);
                    self.write(state, to, value, pc, out)?
                }
                Op::SetGlobal { name, from } => {
                    let value = self.stored(state, Operand::Register(from), pc)?;
                    self.store(state, self.global(self.constant(name)?, pc), value, next, out)?
                }
                Op::GetUpTable { to, table, key } => {
                    let key = self.operand(state, key, pc)?;
                    let value = self.captured_field(table, key, pc)?;
                    self.write(state, to, value, pc, out)?
                }
                Op::SetUpTable { table, key, value } => {
                    self.check_operands(state, None, &[key, value], pc)?;
                    let value = self.stored(state, value, pc)?;
                    let key = self.operand(state, key, pc)?;
                    self.store(state, self.captured_field(table, key, pc)?, value, next, out)?
                }
                Op::GetTable { to, table, key } => {
                    // A captured variable comes into a register after the key was calculated.
                    let is_captured =
                        state.starts.get(usize::from(table)) == Some(&pc) && matches!(state.get(table), Some(Expression::Name(_)));
                    if !is_captured {
                        self.check_operands(state, Some(to), &[Operand::Register(table), key], pc)?;
                    }
                    let key = self.operand(state, key, pc)?;
                    let value = index(self.read(state, table, pc)?, key);
                    self.write(state, to, value, pc, out)?
                }
                Op::SetTable { table, key, value } => {
                    if self.is_guess && self.local_at(table, pc).is_none() && matches!(state.get(table), Some(Expression::Table(_))) {
                        self.check_condition(state, table)?;
                        let new = state.tables.iter_mut().rev().find(|t| t.register == table);
                        // The table was complete with fewer fields, so it is in a variable now.
                        if !new.is_some_and(|new| {
                            new.named += 1;
                            new.named <= new.limit
                        }) {
                            return Err(self.unused(state, &[table]));
                        }
                    }
                    self.check_operands(state, None, &[Operand::Register(table), key, value], pc)?;
                    let value = self.stored(state, value, pc)?;
                    let key = self.operand(state, key, pc)?;
                    if self.local_at(table, pc).is_none() && matches!(state.get(table), Some(Expression::Table(_))) {
                        state.reserve(table, None)?;
                        if let Some(Some(Expression::Table(fields))) = state.values.get_mut(usize::from(table)) {
                            fields.push(Field::Named(key, value));
                        }
                        self.complete_table(state, table, next);
                        None
                    } else {
                        let target = index(self.read(state, table, pc)?, key);
                        self.store(state, target, value, next, out)?
                    }
                }
                Op::NewTable { to, fields } => {
                    self.check_free(state, to, pc, false)?;
                    state.tables.retain(|t| t.register < to);
                    state.tables.push(NewTable { register: to, places: Vec::new(), named: 0, limit: fields });
                    self.write(state, to, Expression::Table(Vec::new()), pc, out)?
                }
                Op::SetList { table, count, start: _ } => {
                    let count = match (count, state.open.take()) {
                        (Some(count), _) => usize::from(count),
                        (None, Some(open)) => usize::from(open.saturating_sub(table)),
                        (None, None) => bail!("the last items of a table are missing"),
                    };
                    state.reserve(table, Some(count))?;
                    let mut items = Vec::with_capacity(count);
                    for i in 0..count {
                        let register = usize::from(table) + 1 + i;
                        items.push(self.read(state, register.min(255) as u8, pc)?);
                    }
                    let places = state.tables.iter_mut().rev().find(|t| t.register == table).map(|t| std::mem::take(&mut t.places));
                    let Some(Some(Expression::Table(fields))) = state.values.get_mut(usize::from(table)) else {
                        bail!("the items of a table are not in its constructor")
                    };
                    for (place, item) in places.unwrap_or_default().into_iter().zip(items) {
                        fields[place] = Field::Item(item);
                    }
                    self.complete_table(state, table, next);
                    None
                }
                Op::Method { to, object, name } => {
                    self.check_free(state, to, pc, object == to)?;
                    self.check_operands(state, Some(to), &[Operand::Register(object), name], pc)?;
                    let name = match self.operand(state, name, pc)? {
                        Expression::String(name) => String::from_utf8_lossy(&name).into_owned(),
                        _ => bail!("the name of a method is not a text"),
                    };
                    let object = self.read(state, object, pc)?;
                    if crate::print::is_identifier(&name) {
                        self.put(state, to, Expression::Method(Box::new(object), name.into()), next)?;
                        None
                    } else {
                        bail!("the name of a method is not valid")
                    }
                }
                Op::Binary { to, operator, left, right } => {
                    self.check_operands(state, Some(to), &[left, right], pc)?;
                    let right = self.operand(state, right, pc)?;
                    let left = self.operand(state, left, pc)?;
                    self.write(state, to, binary(operator, left, right), pc, out)?
                }
                Op::Unary { to, operator, from } => {
                    self.check_operands(state, Some(to), &[Operand::Register(from)], pc)?;
                    let value = Expression::Unary(operator, Box::new(self.read(state, from, pc)?));
                    self.write(state, to, value, pc, out)?
                }
                Op::Concat { to, first, last } => {
                    self.check_free(state, first, pc, true)?;
                    let parts = (first..=last).map(|r| self.read(state, r, pc)).collect::<Result<_>>()?;
                    self.write(state, to, Expression::Concat(parts), pc, out)?
                }
                Op::Jump { target } => {
                    let boolean = match self.code.get(pc as usize + 1) {
                        Some(Op::Boolean { to, value: false, skips: true }) if !state.nodes.is_empty() => Some(*to),
                        _ => None,
                    };
                    match boolean.filter(|_| self.is_same(target, pc + 3)).and_then(|to| Some((to, state.take(to)?))) {
                        Some((to, value)) => {
                            next = pc + 3;
                            self.load_booleans(state, to, pc + 1);
                            let value = self.complete(state, to, value, next, false);
                            self.put(state, to, value, next)?;
                            None
                        }
                        None => {
                            if let Some(step) = self.boundary(state)? {
                                return Ok(step);
                            }
                            self.finish(state)?;
                            out.push(Line { pc: state.begin, statement: self.jump_statement(target) });
                            Some(Step::Next(next))
                        }
                    }
                }
                Op::Compare { .. } | Op::Test { .. } | Op::TestSet { .. } => {
                    self.test(state, pc)?;
                    next = pc + 2;
                    // `a = b or a` has no instruction for the last part.
                    let own = state.nodes.last().filter(|n| self.is_same(n.target, next)).and_then(|n| self.local_at(n.value?, pc));
                    match own.map(|l| (l.register, l.name.clone())) {
                        Some((register, name)) => {
                            let value = self.complete(state, register, Expression::Name(name.clone()), next, true);
                            self.store(state, Expression::Name(name), value, next, out)?
                        }
                        None => None,
                    }
                }
                Op::Call { function, arguments, results } => self.call(state, pc, (function, arguments, results), out)?,
                Op::Vararg { to, count } => {
                    let value = |is_single| Expression::Vararg { is_single };
                    match count {
                        Some(1) => self.write(state, to, value(true), pc, out)?,
                        None => {
                            self.put(state, to, value(false), next)?;
                            state.open = Some(to);
                            None
                        }
                        Some(count) => {
                            self.put_several(state, to, count, value(false), next)?;
                            None
                        }
                    }
                }
                Op::Return { first, count } => {
                    if let Some(step) = self.boundary(state)? {
                        return Ok(step);
                    }
                    // `return (f())` is unusual, so there was a variable for the result.
                    if self.is_guess && count == Some(1) && matches!(state.get(first), Some(Expression::Call(call)) if call.is_single) {
                        return Err(self.unused(state, &[first]));
                    }
                    let values = self.collect(state, first, count, pc)?;
                    self.finish(state)?;
                    out.push(Line { pc: state.begin, statement: Statement::Return(values) });
                    Some(Step::Next(next))
                }
                Op::Closure { to, index } => {
                    if self.version > Version::V51 {
                        self.check_free(state, to, pc, false)?;
                    }
                    let closure = self.closure(state, to, index, pc)?;
                    self.write(state, to, Expression::Function(Rc::new(closure)), pc, out)?
                }
                Op::ForPrepare { base, target } => {
                    if let Some(step) = self.boundary(state)? {
                        return Ok(step);
                    }
                    self.check_free(state, base, pc.saturating_sub(1), true)?;
                    // The hidden variables of the loop start here already.
                    let mut range = self.collect(state, base, Some(3), pc.saturating_sub(1))?;
                    self.finish(state)?;
                    range.pop_if(|step| {
                        matches!(step, Expression::Integer(1)) || *step == Expression::Float(1.0) && self.version < Version::V53
                    });
                    let names = self.loop_names(pc, 3)?;
                    let [name] = names.as_slice() else { bail!("a loop at instruction {pc} does not have one variable") };
                    let body = self.loop_body(pc + 1, target, target + 1)?;
                    out.push(Line { pc: state.begin, statement: Statement::Count { name: name.clone(), range, body } });
                    Some(Step::Next(target + 1))
                }
                Op::IteratePrepare { base, target } => {
                    if let Some(step) = self.boundary(state)? {
                        return Ok(step);
                    }
                    self.check_free(state, base, pc.saturating_sub(1), true)?;
                    let hidden = if self.version == Version::V54 { 4 } else { 3 };
                    let mut values = self.collect(state, base, Some(hidden), pc.saturating_sub(1))?;
                    self.finish(state)?;
                    trim_nil(&mut values);
                    let names = self.loop_names(pc, usize::from(hidden))?;
                    if names.is_empty() {
                        bail!("a loop at instruction {pc} has no variable");
                    }
                    let body = self.loop_body(pc + 1, target, target + 2)?;
                    out.push(Line { pc: state.begin, statement: Statement::Iterate { names, values, body } });
                    Some(Step::Next(target + 2))
                }
            };
            if let Some(step) = step {
                return Ok(step);
            }
            if next <= pc {
                bail!("instruction {pc} goes back");
            }
            pc = next;
            if pc as usize >= self.code.len() {
                bail!("the function has no end");
            }
        }
    }

    /// The names of the variables of a loop, which follow after its hidden variables
    fn loop_names(&mut self, pc: u32, hidden: usize) -> Result<Vec<Rc<str>>> {
        let first = self.next + hidden;
        let is_hidden = |local: &Local| local.start == pc;
        if self.locals.len() < first || !self.locals[self.next..first].iter().all(is_hidden) {
            bail!("the hidden variables of a loop at instruction {pc} are missing");
        }
        let names: Vec<_> = self.locals[first..].iter().take_while(|l| l.start == pc + 1).map(|l| l.name.clone()).collect();
        self.next = first + names.len();
        Ok(names)
    }

    fn loop_body(&mut self, begin: u32, last: u32, exit: u32) -> Result<Block> {
        self.loops.push(Loop { header: None, last, exit, is_while: false });
        let body = self.block(begin, last, None)?;
        self.loops.pop();
        Ok(body)
    }

    fn test(&self, state: &mut State, pc: u32) -> Result<()> {
        let Some(&Op::Jump { target }) = self.code.get(pc as usize + 1) else { bail!("the jump after a test is missing") };
        let mut value = None;
        let mut tested = None;
        if let Op::TestSet { to, from, .. } = self.code[pc as usize] {
            self.check_operands(state, Some(to), &[Operand::Register(from)], pc)?;
        }
        let (test, when) = match self.code[pc as usize] {
            Op::Test { from, when } => {
                tested = Some(from);
                (self.read(state, from, pc)?, when)
            }
            Op::TestSet { to, from, when } => {
                value = Some(to);
                (self.read(state, from, pc)?, when)
            }
            Op::Compare { operator, left, right, when } => {
                let is_free = |o: Operand| matches!(o, Operand::Register(r) if self.local_at(r, pc).is_none());
                // `a > b` is stored as `b < a`. The values were calculated in the order of the source.
                let is_exchanged = match (left, right) {
                    (Operand::Register(a), Operand::Register(b)) => is_free(left) && is_free(right) && a > b,
                    (Operand::Constant(_), Operand::Register(_)) => true,
                    _ => false,
                };
                // `x > 5` and `5 < x` are the same instructions, but the first one is much more common.
                let is_exchanged = is_exchanged
                    || (!is_free(right) && matches!(left, Operand::Register(r) if state.get(r).is_some_and(Expression::is_constant)));
                let right = self.operand(state, right, pc)?;
                let left = self.operand(state, left, pc)?;
                let operator = match operator {
                    Operator::Less if is_exchanged => Operator::Greater,
                    Operator::LessEqual if is_exchanged => Operator::GreaterEqual,
                    other => other,
                };
                (if is_exchanged { binary(operator, right, left) } else { binary(operator, left, right) }, when)
            }
            _ => unreachable!("only tests are given"),
        };
        let start = state.nodes.last().map_or(state.begin, |n| n.after);
        let node = Node { start, after: pc + 2, target, test, when, value, tested, waiting: state.waiting };
        self.push_node(state, node);
        Ok(())
    }

    fn call(
        &self,
        state: &mut State,
        pc: u32,
        (function, arguments, results): (u8, Option<u8>, Option<u8>),
        out: &mut Block,
    ) -> Result<Option<Step>> {
        if results == Some(0)
            && let Some(step) = self.boundary(state)?
        {
            return Ok(Some(step));
        }
        self.check_free(state, function, pc, true)?;
        let is_method = matches!(state.get(function), Some(Expression::Method(..)));
        let skipped = 1 + u8::from(is_method);
        let count = match arguments {
            Some(count) => Some(count.checked_sub(u8::from(is_method)).map_or_else(|| bail!("a method has no object"), Ok)?),
            None => None,
        };
        let arguments = self.collect(state, function.saturating_add(skipped), count, pc)?;
        let function_value = self.read(state, function, pc)?;
        let call = Expression::Call(Box::new(Call { function: function_value, arguments, is_single: results == Some(1) }));
        if results == Some(0) && self.is_guess {
            self.finish(state)?;
        }
        let next = self.after(pc);
        match results {
            Some(0) if state.waiting > 0 || !state.stores.is_empty() => state.extras.push(call),
            Some(0) => {
                out.push(Line { pc: state.begin, statement: Statement::Call(call) });
                return Ok(Some(Step::Next(next)));
            }
            Some(1) => return self.write(state, function, call, pc, out),
            None => {
                self.put(state, function, call, next)?;
                state.open = Some(function);
            }
            Some(count) => self.put_several(state, function, count, call, next)?,
        }
        Ok(None)
    }

    fn put_several(&self, state: &mut State, first: u8, count: u8, value: Expression, next: u32) -> Result<()> {
        self.put(state, first, Expression::Several(Box::new(value), count), next)?;
        (1..count).try_for_each(|i| self.put(state, first.saturating_add(i), Expression::Following(i), next))
    }

    fn closure(&mut self, state: &mut State, to: u8, index: u32, pc: u32) -> Result<Closure> {
        let function = self.function;
        let Some(function) = function.functions.get(index as usize) else { bail!("a function is missing") };
        let mut own_name = None;
        let own_start = self.after(pc);
        if self.is_guess {
            for captured in function.captured.iter().filter(|c| c.is_register) {
                if self.local_at(captured.index, pc).is_some() {
                    continue;
                }
                if captured.index != to {
                    // The register belongs to a variable, whether its value was used already or not.
                    if state.get(captured.index).is_none() {
                        self.read(state, captured.index, pc)?;
                    }
                    return Err(self.unused(state, &[captured.index]));
                }
                match self.locals.iter().position(|l| l.register == to && l.start == own_start) {
                    Some(own) => self.name_local(own, None),
                    None => {
                        self.changes.borrow_mut().push(Change::Add { register: to, start: own_start, end: state.end });
                        bail!("a function uses itself at instruction {pc}");
                    }
                }
            }
        }
        let captured = function
            .captured
            .iter()
            .map(|captured| {
                if !captured.is_register {
                    return self.captured_name(captured.index);
                }
                if let Some(local) = self.local_at(captured.index, pc) {
                    return Ok(local.name.clone());
                }
                // A local function can use itself, although its variable only starts after it.
                let own = self.locals.get(self.next).filter(|l| captured.index == to && l.register == to && l.start == own_start);
                match own {
                    Some(local) => {
                        own_name = Some(to);
                        Ok(local.name.clone())
                    }
                    None => bail!("a function at instruction {pc} uses a register without a variable"),
                }
            })
            .collect::<Result<_>>()?;
        let mut names = HashSet::clone(self.outer_names);
        let active = self.locals.iter().take_while(|l| l.start <= self.after(pc)).filter(|l| l.end > pc);
        names.extend(active.map(|l| l.name.clone()));
        let around = Surroundings { captured, names: Rc::new(names), is_stripped: self.is_guess, is_field: false };
        Ok(Closure { index, around, own_name })
    }

    /// Gives a guessed variable a name which fits to its value.
    fn name_local(&mut self, index: usize, value: Option<&Expression>) {
        let local = &mut self.locals[index];
        if local.name.is_empty() {
            local.name = self.new_names.borrow_mut().create(value);
        }
    }

    /// Writes the declaration of the variables which start at an instruction.
    fn declare(&mut self, state: &mut State, pc: u32, out: &mut Block) -> Result<Step> {
        let first = self.next;
        let register = self.locals[first].register;
        let mut names: Vec<Rc<str>> = Vec::new();
        let mut values = Vec::new();
        while let Some(local) =
            self.locals.get(self.next).cloned().filter(|l| l.start == pc && usize::from(l.register) == usize::from(register) + names.len())
        {
            let value = state.values.get_mut(usize::from(local.register)).and_then(Option::take);
            self.name_local(self.next, value.as_ref());
            if local.is_guess {
                // The end of the block was not known when the variable was found.
                let end = &mut self.locals[self.next].end;
                *end = (*end).min(state.end);
            }
            names.push(self.locals[self.next].name.clone());
            values.push(value);
            self.next += 1;
        }
        state.waiting -= values.iter().flatten().count();
        // Lua 5.1 has no instruction for variables without a value at the start of a function.
        let mut values: Vec<_> = values.into_iter().map(|v| v.unwrap_or(Expression::Nil)).collect();
        let is_last = |register: u8| usize::from(register) + 1 == usize::from(self.locals[first].register) + names.len();
        let is_closed = matches!(self.code[pc as usize], Op::ToBeClosed { from } if is_last(from));
        // The compiler joins `nil` for a new variable with `nil` for the next statement.
        let last = state.values.len();
        self.carried =
            (0..last as u32).map(|r| r as u8).filter(|&r| state.get(r) == Some(&Expression::Nil) && self.is_read_next(r, pc)).collect();
        for &register in &self.carried {
            state.take(register);
        }
        if self.is_guess {
            self.finish(state)?;
        }
        let mut extras: Vec<_> = state.values.iter_mut().filter_map(Option::take).collect();
        extras.append(&mut state.extras);
        if !state.stores.is_empty() {
            bail!("an assignment before instruction {pc} is not complete");
        }
        if extras.is_empty() {
            join_several(&mut values)?;
            if !is_closed {
                trim_nil(&mut values);
            }
        } else {
            values.append(&mut extras);
            join_several(&mut values)?;
        }
        let statement = match values.as_slice() {
            [Expression::Function(closure)] if names.len() == 1 && !is_closed && self.can_be_local_function(closure, &names[0]) => {
                Statement::LocalFunction(names.remove(0), closure.clone())
            }
            _ => Statement::Local { names, values, is_closed },
        };
        out.push(Line { pc: state.begin, statement });
        Ok(Step::Next(pc))
    }

    /// Whether the value of a register is used before it changes
    fn is_read_next(&self, register: u8, pc: u32) -> bool {
        for op in &self.code[pc as usize..] {
            if op.reads(register) {
                return true;
            }
            if op.writes(register) || matches!(op, Op::Jump { .. } | Op::Return { .. }) {
                return false;
            }
        }
        false
    }

    /// `local function f` and `local f = function` only differ if the function uses the name of the variable.
    fn can_be_local_function(&self, closure: &Closure, name: &str) -> bool {
        fn uses(function: &Function, name: &[u8]) -> bool {
            function.constants.iter().any(|c| matches!(c, Constant::String(s) if **s == *name))
                || function.functions.iter().any(|f| uses(f, name))
        }
        closure.own_name.is_some()
            || (!uses(&self.function.functions[closure.index as usize], name.as_bytes())
                && !closure.around.captured.iter().any(|c| &**c == name))
    }
}

/// The blocks in a statement
pub fn blocks(statement: &mut Statement) -> Vec<&mut Block> {
    match statement {
        Statement::If { arms, other } => arms.iter_mut().map(|(_, block)| block).chain(other).collect(),
        Statement::While(_, block) | Statement::Repeat(block, _) | Statement::Do(block) => vec![block],
        Statement::Count { body, .. } | Statement::Iterate { body, .. } => vec![body],
        _ => Vec::new(),
    }
}

/// Puts labels before the statements at which they are, and removes the unused places for labels. `missing` keeps those which are
/// not found.
fn place_labels(block: &mut Block, missing: &mut BTreeSet<u32>) {
    let mut result = Vec::with_capacity(block.len());
    let mut lines = std::mem::take(block);
    // Outer blocks come first, because labels in inner blocks cannot be seen outside.
    let found: Vec<bool> = lines.iter().map(|line| missing.remove(&line.pc)).collect();
    for (mut line, has_label) in lines.drain(..).zip(found) {
        for inner in blocks(&mut line.statement) {
            place_labels(inner, missing);
        }
        if has_label {
            result.push(Line { pc: line.pc, statement: Statement::Label(line.pc) });
        }
        if line.statement != Statement::Label(u32::MAX) {
            result.push(line);
        }
    }
    *block = result;
}

/// Whether all jumps go to labels in the blocks around them
fn sees_labels(block: &Block, labels: &mut Vec<u32>) -> bool {
    let count = labels.len();
    labels.extend(block.iter().filter_map(|l| if let Statement::Label(label) = l.statement { Some(label) } else { None }));
    let result = block.iter().all(|line| match &line.statement {
        Statement::Goto(label) => labels.contains(label),
        Statement::If { arms, other } => arms.iter().map(|(_, b)| b).chain(other).all(|b| sees_labels(b, labels)),
        Statement::While(_, b) | Statement::Repeat(b, _) | Statement::Do(b) => sees_labels(b, labels),
        Statement::Count { body, .. } | Statement::Iterate { body, .. } => sees_labels(body, labels),
        _ => true,
    });
    labels.truncate(count);
    result
}

fn jumps_to(line: &mut Line, label: u32) -> bool {
    line.statement == Statement::Goto(label) || blocks(&mut line.statement).into_iter().any(|b| b.iter_mut().any(|l| jumps_to(l, label)))
}

/// Puts the statements before a label into a loop that runs once, so that `break` jumps to the label.
fn wrap_in_loop(block: &mut Block, label: u32) -> bool {
    if let Some(end) = block.iter().position(|l| l.pc >= label && (l.pc == label || l.statement == Statement::Label(u32::MAX)))
        && let Some(start) = block[..end].iter_mut().position(|l| jumps_to(l, label))
        && block[end].pc == label
    {
        let mut body: Block = block.drain(start..end).collect();
        body.iter_mut().for_each(|line| replace_jumps(line, label));
        let pc = body[0].pc;
        body.push(Line { pc: label, statement: Statement::Label(u32::MAX) });
        block.insert(start, Line { pc, statement: Statement::Repeat(body, Expression::Boolean(true)) });
        return true;
    }
    block.iter_mut().any(|line| blocks(&mut line.statement).into_iter().any(|b| wrap_in_loop(b, label)))
}

/// Replaces jumps by `break`, except in inner loops, which `break` would leave instead.
fn replace_jumps(line: &mut Line, label: u32) {
    if line.statement == Statement::Goto(label) {
        line.statement = Statement::Break;
    }
    if matches!(line.statement, Statement::If { .. } | Statement::Do(_)) {
        blocks(&mut line.statement).into_iter().flatten().for_each(|l| replace_jumps(l, label));
    }
}

/// The labels to which a block jumps
fn find_jumps(block: &mut Block, labels: &mut BTreeSet<u32>) {
    for line in block {
        if let Statement::Goto(label) = line.statement {
            labels.insert(label);
        }
        blocks(&mut line.statement).into_iter().for_each(|b| find_jumps(b, labels));
    }
}
