//! C# only allows code to read variables which have a value on every way to that place, and wants a result at the end of
//! every way through a method. Programs do not have these rules: the first value of a variable is zero.
//!
//! This follows the rules of the language for the finished code of a method, and adds the values which are missing.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use super::closures::{is_local_function, local_name};
use super::types::Context;
use crate::ast::*;
use crate::il::definition_ref;
use crate::model::*;

/// Structures with more parts are treated as one value.
const MAX_PARTS: usize = 400;

/// What gets values: a variable or the object which a constructor creates
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Root {
    Variable(VarId),
    This,
}

/// The numbers of the parts of a value. A structure has a value as soon as all of its fields have one.
#[derive(Clone, Debug)]
enum Parts {
    Whole,
    Fields(Vec<(u32, Range<usize>, Parts)>),
}

/// Which parts have a value. Nothing if the place cannot be reached.
type State = Option<Vec<u64>>;

fn join(a: &mut State, b: State) {
    match (a.as_mut(), b) {
        (None, b) => *a = b,
        (Some(a), Some(b)) => a.iter_mut().zip(b).for_each(|(a, b)| *a &= b),
        (Some(_), None) => {}
    }
}

/// The ways out of a loop or `switch`
#[derive(Default)]
struct Frame {
    breaks: State,
    continues: State,
    is_loop: bool,
}

struct Flow<'a> {
    context: &'a Context<'a>,
    roots: HashMap<Root, (Range<usize>, Parts)>,
    count: usize,
    labels: HashMap<u32, State>,
    frames: Vec<Frame>,
    /// What needs a value when the method ends
    results: Vec<Root>,
    /// What local functions need when they are called, by their names
    needs: HashMap<String, Vec<Root>>,
    missing: HashSet<Root>,
}

/// Whether a parameter gets its value from the method which is called
fn is_out(code: &Code, method: &MethodRef, index: usize) -> bool {
    let definition = method.id.map(|id| &code.get(id.owner).methods[id.index as usize]);
    definition.and_then(|d| d.parameters.get(index)).is_some_and(|p| {
        p.flags & (parameter_flags::OUT | parameter_flags::IN) == parameter_flags::OUT && matches!(p.parameter_type, Type::Reference(_))
    })
}

fn constant_condition(value: &Expr) -> Option<bool> {
    match value {
        Expr::Constant(Constant::Bool(value)) => Some(*value),
        Expr::Unary(UnaryOp::Not, inner) => constant_condition(inner).map(|v| !v),
        _ => None,
    }
}

impl<'a> Flow<'a> {
    fn new(context: &'a Context<'a>) -> Self {
        Self {
            context,
            roots: HashMap::new(),
            count: 0,
            labels: HashMap::new(),
            frames: Vec::new(),
            results: Vec::new(),
            needs: HashMap::new(),
            missing: HashSet::new(),
        }
    }

    fn add(&mut self, root: Root, of: &Type) {
        let start = self.count;
        let parts = self.parts(of, 0).unwrap_or_else(|| {
            self.count = start + 1;
            Parts::Whole
        });
        self.roots.insert(root, (start..self.count, parts));
    }

    /// Gives numbers to the parts of a type. Nothing if there are too many.
    fn parts(&mut self, of: &Type, depth: u32) -> Option<Parts> {
        let code = self.context.code;
        let id = code.definition(of).filter(|id| code.get(*id).kind == Kind::Struct && !matches!(of, Type::Primitive(_)));
        let Some(id) = id else {
            self.count += 1;
            return Some(Parts::Whole);
        };
        if depth > 6 {
            return None;
        }
        let mut fields = Vec::new();
        for (index, field) in code.get(id).fields.iter().enumerate() {
            if field.flags & (field_flags::STATIC | field_flags::CONSTANT) != 0 {
                continue;
            }
            let start = self.count;
            let parts = self.parts(&field.field_type.substitute(of.arguments(), &[]), depth + 1)?;
            fields.push((index as u32, start..self.count, parts));
            if self.count - self.count.min(start) > MAX_PARTS || self.count > 40 * MAX_PARTS {
                return None;
            }
        }
        Some(Parts::Fields(fields))
    }

    /// The parts for which an expression stands, if it is a variable or something in it
    fn place(&self, value: &Expr) -> Option<(Root, Range<usize>)> {
        fn find<'b>(flow: &'b Flow, value: &Expr) -> Option<(Root, Range<usize>, &'b Parts)> {
            match value {
                Expr::Variable(variable) => {
                    let root = Root::Variable(*variable);
                    flow.roots.get(&root).map(|(range, parts)| (root, range.clone(), parts))
                }
                Expr::This => flow.roots.get(&Root::This).map(|(range, parts)| (Root::This, range.clone(), parts)),
                Expr::AddressOf(inner) | Expr::Dereference(inner, _) => find(flow, inner),
                Expr::Field(Some(target), field) if !field.is_static => {
                    let (root, _, parts) = find(flow, target)?;
                    let Parts::Fields(fields) = parts else { return None };
                    let (_, index) = field.id?;
                    let (_, range, parts) = fields.iter().find(|(i, ..)| *i == index)?;
                    Some((root, range.clone(), parts))
                }
                _ => None,
            }
        }
        find(self, value).map(|(root, range, _)| (root, range))
    }

    fn read(&mut self, root: Root, range: Range<usize>, state: &State) {
        if let Some(state) = state
            && range.into_iter().any(|i| state[i / 64] & (1 << (i % 64)) == 0)
        {
            self.missing.insert(root);
        }
    }

    fn write(range: Range<usize>, state: &mut State, has_value: bool) {
        if let Some(state) = state {
            for i in range {
                match has_value {
                    true => state[i / 64] |= 1 << (i % 64),
                    false => state[i / 64] &= !(1 << (i % 64)),
                }
            }
        }
    }

    fn end(&mut self, state: &State) {
        for root in self.results.clone() {
            let range = self.roots[&root].0.clone();
            self.read(root, range, state);
        }
    }

    /// Follows a condition: the states if it is true and if it is false
    fn condition(&mut self, value: &Expr, state: State) -> (State, State) {
        if let Some(value) = constant_condition(value) {
            return if value { (state, None) } else { (None, state) };
        }
        match value {
            Expr::Unary(UnaryOp::Not, inner) => {
                let (yes, no) = self.condition(inner, state);
                (no, yes)
            }
            Expr::Binary(BinaryOp::AndAlso, a, b) => {
                let (yes, mut no) = self.condition(a, state);
                let (yes, second) = self.condition(b, yes);
                join(&mut no, second);
                (yes, no)
            }
            Expr::Binary(BinaryOp::OrElse, a, b) => {
                let (mut yes, no) = self.condition(a, state);
                let (second, no) = self.condition(b, no);
                join(&mut yes, second);
                (yes, no)
            }
            _ => {
                let mut state = state;
                self.expression(value, &mut state);
                let mut yes = state.clone();
                if let Expr::Is(_, _, Some(variable)) = value
                    && let Some((range, _)) = self.roots.get(&Root::Variable(*variable))
                {
                    Self::write(range.clone(), &mut yes, true);
                }
                (yes, state)
            }
        }
    }

    fn arguments(&mut self, method: &MethodRef, arguments: &[Expr], state: &mut State) {
        let mut written = Vec::new();
        for (index, argument) in arguments.iter().enumerate() {
            let inner = match argument {
                Expr::AddressOf(inner) if matches!(method.parameters.get(index), Some(Type::Reference(_))) => inner,
                other => {
                    self.expression(other, state);
                    continue;
                }
            };
            match self.place(inner) {
                Some((_, range)) if is_out(self.context.code, method, index) => written.push(range),
                _ => self.expression(inner, state),
            }
        }
        written.into_iter().for_each(|range| Self::write(range, state, true));
    }

    /// The value of a reference is an existing place. Unlike pointers, references cannot lead to places without a value.
    fn target(&mut self, target: Option<&Expr>, state: &mut State) {
        match target {
            Some(Expr::AddressOf(inner)) => self.expression(inner, state),
            Some(other) => self.expression(other, state),
            None => {}
        }
    }

    fn expression(&mut self, value: &Expr, state: &mut State) {
        if let Expr::AddressOf(inner) = value
            && let Some((_, range)) = self.place(inner)
        {
            // Pointers can lead to variables without a value, and code can write to them.
            Self::write(range, state, true);
            return;
        }
        if let Some((root, range)) = self.place(value) {
            self.read(root, range, state);
            return;
        }
        match value {
            Expr::Assign(op, target, value) => {
                let place = self.place(target);
                match &place {
                    Some((root, range)) if op.is_some() => self.read(*root, range.clone(), state),
                    Some(_) => {}
                    None => target.parts(&mut |part| self.expression(part, state)),
                }
                if *op == Some(BinaryOp::Coalesce) {
                    self.expression(value, &mut state.clone());
                    return;
                }
                match self.context.type_of(target) {
                    Type::Reference(_) => self.target(Some(value), state),
                    _ => self.expression(value, state),
                }
                if let Some((_, range)) = place {
                    Self::write(range, state, true);
                }
            }
            Expr::Binary(BinaryOp::AndAlso | BinaryOp::OrElse, ..) | Expr::Unary(UnaryOp::Not, _) => {
                let (mut yes, no) = self.condition(value, state.take());
                join(&mut yes, no);
                *state = yes;
            }
            Expr::Binary(BinaryOp::Coalesce, a, b) | Expr::NullConditional(a, b) => {
                self.expression(a, state);
                self.expression(b, &mut state.clone());
            }
            Expr::Conditional(condition, a, b) => {
                let (mut yes, mut no) = self.condition(condition, state.take());
                self.expression(a, &mut yes);
                self.expression(b, &mut no);
                join(&mut yes, no);
                *state = yes;
            }
            Expr::Call(target, method, arguments) | Expr::Property(target, method, arguments) => {
                self.target(target.as_deref(), state);
                self.arguments(method, arguments, state);
                if is_local_function(&method.name) {
                    for root in self.needs.get(local_name(&method.name)).cloned().unwrap_or_default() {
                        let range = self.roots[&root].0.clone();
                        self.read(root, range, state);
                    }
                }
            }
            Expr::Invoke(target, method, arguments) => {
                self.target(Some(target), state);
                self.arguments(method, arguments, state);
            }
            Expr::New(method, arguments, _) => {
                self.arguments(method, arguments, state);
                let count = arguments.len();
                let mut index = 0;
                value.parts(&mut |part| {
                    if index >= count {
                        self.expression(part, state);
                    }
                    index += 1;
                });
            }
            Expr::Lambda(lambda) => {
                // Another function has its own labels and ends.
                let labels = std::mem::take(&mut self.labels);
                let frames = std::mem::take(&mut self.frames);
                let results = std::mem::take(&mut self.results);
                let _ = self.function(&lambda.block, state.clone());
                (self.labels, self.frames, self.results) = (labels, frames, results);
            }
            Expr::Throw(inner) => {
                self.expression(inner, state);
                *state = None;
            }
            _ => value.parts(&mut |part| self.expression(part, state)),
        }
    }

    /// Follows a function until nothing changes, as code can jump back to labels.
    fn function(&mut self, block: &[Stmt], start: State) -> State {
        loop {
            let old = self.labels.clone();
            let mut state = start.clone();
            self.block(block, &mut state);
            if self.labels == old {
                self.end(&state);
                return state;
            }
        }
    }

    fn block(&mut self, block: &[Stmt], state: &mut State) {
        block.iter().for_each(|statement| self.statement(statement, state));
    }

    fn enter(&mut self, is_loop: bool, block: &[Stmt], state: &mut State) -> Frame {
        self.frames.push(Frame { is_loop, ..Frame::default() });
        self.block(block, state);
        self.frames.pop().unwrap_or_default()
    }

    fn statement(&mut self, statement: &Stmt, state: &mut State) {
        match statement {
            Stmt::Declare(variable, Some(value)) if matches!(self.context.variable_type(*variable), Type::Reference(_)) => {
                self.target(Some(value), state);
            }
            Stmt::Expr(value) | Stmt::Declare(_, Some(value)) | Stmt::YieldReturn(value) => self.expression(value, state),
            Stmt::Declare(variable, None) => {
                if let Some((range, _)) = self.roots.get(&Root::Variable(*variable)) {
                    Self::write(range.clone(), state, false);
                }
            }
            Stmt::If(condition, a, b) => {
                let (mut yes, mut no) = self.condition(condition, state.take());
                self.block(a, &mut yes);
                self.block(b, &mut no);
                join(&mut yes, no);
                *state = yes;
            }
            Stmt::While(condition, body) => {
                let (mut yes, mut no) = self.condition(condition, state.take());
                let frame = self.enter(true, body, &mut yes);
                join(&mut no, frame.breaks);
                *state = no;
            }
            Stmt::DoWhile(body, condition) => {
                let frame = self.enter(true, body, state);
                join(state, frame.continues);
                let (_, mut no) = self.condition(condition, state.take());
                join(&mut no, frame.breaks);
                *state = no;
            }
            Stmt::For(start, condition, steps, body) => {
                self.block(start, state);
                let (mut yes, mut no) = match condition {
                    Some(condition) => self.condition(condition, state.take()),
                    None => (state.take(), None),
                };
                let frame = self.enter(true, body, &mut yes);
                join(&mut yes, frame.continues);
                steps.iter().for_each(|step| self.expression(step, &mut yes));
                join(&mut no, frame.breaks);
                *state = no;
            }
            Stmt::Foreach(_, value, body) => {
                self.expression(value, state);
                let frame = self.enter(true, body, &mut state.clone());
                join(state, frame.breaks);
            }
            Stmt::Switch(value, parts) => {
                self.expression(value, state);
                self.frames.push(Frame::default());
                for (_, block) in parts {
                    self.block(block, &mut state.clone());
                }
                let frame = self.frames.pop().unwrap_or_default();
                if parts.iter().any(|(labels, _)| labels.contains(&None)) {
                    *state = None;
                }
                join(state, frame.breaks);
            }
            Stmt::Return(value) => {
                value.iter().for_each(|value| self.expression(value, state));
                self.end(state);
                *state = None;
            }
            Stmt::YieldBreak => *state = None,
            Stmt::Throw(value) => {
                value.iter().for_each(|value| self.expression(value, state));
                *state = None;
            }
            Stmt::Break => {
                let state = state.take();
                if let Some(frame) = self.frames.last_mut() {
                    join(&mut frame.breaks, state);
                }
            }
            Stmt::Continue => {
                let state = state.take();
                if let Some(frame) = self.frames.iter_mut().rev().find(|f| f.is_loop) {
                    join(&mut frame.continues, state);
                }
            }
            Stmt::Goto(label) => join(self.labels.entry(*label).or_default(), state.take()),
            Stmt::Label(label) => {
                let known = self.labels.entry(*label).or_default();
                join(known, state.take());
                *state = known.clone();
            }
            Stmt::Try(block, catches, finally) => {
                let start = state.clone();
                self.block(block, state);
                for catch in catches {
                    let mut own = start.clone();
                    catch.filter.iter().for_each(|filter| self.expression(filter, &mut own));
                    self.block(&catch.block, &mut own);
                    join(state, own);
                }
                if let Some(finally) = finally {
                    let mut own = start;
                    self.block(finally, &mut own);
                    match (state.as_mut(), own) {
                        (Some(state), Some(own)) => state.iter_mut().zip(own).for_each(|(a, b)| *a |= b),
                        _ => *state = None,
                    }
                }
            }
            Stmt::Using(_, value, body) | Stmt::Fixed(_, value, body) | Stmt::Lock(value, body) => {
                self.expression(value, state);
                self.block(body, state);
            }
            Stmt::LocalFunction(function) => {
                let labels = std::mem::take(&mut self.labels);
                let frames = std::mem::take(&mut self.frames);
                let results = std::mem::take(&mut self.results);
                let _ = self.function(&function.block, Some(vec![u64::MAX; self.count.div_ceil(64)]));
                (self.labels, self.frames, self.results) = (labels, frames, results);
            }
            Stmt::Comment(_) => {}
        }
    }
}

fn has_yield(block: &[Stmt]) -> bool {
    block.iter().any(|statement| {
        let mut result = matches!(statement, Stmt::YieldReturn(_) | Stmt::YieldBreak);
        statement.blocks(&mut |inner| result |= has_yield(inner));
        result
    })
}

/// The variables without a first value, and those which get one from `is`
fn add_declared(block: &[Stmt], action: &mut dyn FnMut(VarId)) {
    for statement in block {
        if let Stmt::Declare(variable, None) = statement {
            action(*variable);
        }
        statement.expressions(&mut |value| {
            value.visit(&mut |part| match part {
                Expr::Lambda(lambda) => add_declared(&lambda.block, action),
                Expr::Is(_, _, Some(variable)) => action(*variable),
                _ => {}
            });
        });
        statement.blocks(&mut |inner| add_declared(inner, action));
        if let Stmt::LocalFunction(function) = statement {
            add_declared(&function.block, action);
        }
    }
}

fn local_functions<'a>(block: &'a [Stmt], action: &mut dyn FnMut(&'a LocalFunction)) {
    for statement in block {
        statement.blocks(&mut |inner| local_functions(inner, action));
        if let Stmt::LocalFunction(function) = statement {
            action(function);
        }
    }
}

/// Turns `a is T b` into `(b = a as T) != null`, so that the variable can be declared before.
fn separate_patterns(code: &Code, block: &mut [Stmt], missing: &HashSet<Root>, found: &mut Vec<VarId>) {
    for statement in block {
        statement.expressions_mut(&mut |value| {
            value.transform(&mut |part| match part {
                Expr::Lambda(lambda) => separate_patterns(code, &mut Arc::make_mut(lambda).block, missing, found),
                Expr::Is(value, of, Some(variable)) if missing.contains(&Root::Variable(*variable)) && !code.is_value_type(of) => {
                    found.push(*variable);
                    let value = Expr::As(std::mem::replace(value, Box::new(Expr::NULL)), of.clone());
                    let assign = Expr::Assign(None, Box::new(Expr::Variable(*variable)), Box::new(value));
                    *part = Expr::Binary(BinaryOp::NotEqual, Box::new(assign), Box::new(Expr::NULL));
                }
                _ => {}
            });
        });
        statement.blocks_mut(&mut |inner| separate_patterns(code, inner, missing, found));
    }
}

fn change_functions(value: &mut Expr, action: &mut dyn FnMut(&mut Block, &Type, bool)) {
    value.transform(&mut |part| {
        if let Expr::Lambda(lambda) = part {
            let lambda = Arc::make_mut(lambda);
            action(&mut lambda.block, &lambda.delegate, lambda.is_async);
        }
    });
}

/// Calls a function with the code of all functions in a method, and their types.
fn functions(block: &mut Block, action: &mut dyn FnMut(&mut Block, &Type, bool, bool)) {
    for statement in block {
        statement.expressions_mut(&mut |value| {
            change_functions(value, &mut |block, of, is_async| {
                functions(block, action);
                action(block, of, is_async, true);
            });
        });
        statement.blocks_mut(&mut |inner| functions(inner, action));
        if let Stmt::LocalFunction(function) = statement {
            let function = Arc::make_mut(function);
            functions(&mut function.block, action);
            action(&mut function.block, &function.result, function.is_async, false);
        }
    }
}

fn first_value(context: &Context, of: &Type) -> Expr {
    let is_class = match of {
        Type::Array(_) | Type::Matrix(..) => true,
        Type::TypeParameter(_) | Type::MethodParameter(_) | Type::Pointer(_) | Type::FunctionPointer => false,
        other => !context.code.is_value_type(other),
    };
    if is_class { Expr::NULL } else { Expr::Default(of.clone()) }
}

fn give_values(context: &Context, block: &mut [Stmt], missing: &HashSet<Root>) {
    for statement in block {
        if let Stmt::Declare(variable, value @ None) = statement
            && missing.contains(&Root::Variable(*variable))
        {
            *value = Some(first_value(context, &context.variable_type(*variable)));
        }
        statement.expressions_mut(&mut |value| {
            change_functions(value, &mut |block, _, _| give_values(context, block, missing));
        });
        statement.blocks_mut(&mut |inner| give_values(context, inner, missing));
        if let Stmt::LocalFunction(function) = statement {
            give_values(context, &mut Arc::make_mut(function).block, missing);
        }
    }
}

/// `throw new NotImplementedException();`, or the nearest thing if the game does not contain the class.
fn not_known(code: &Code) -> Stmt {
    let id = code.find(None, "System", "NotImplementedException");
    let index = id.and_then(|id| code.get(id).methods.iter().position(|m| &*m.name == ".ctor" && m.parameters.is_empty()));
    let value = match (id, index) {
        (Some(id), Some(index)) => {
            let method = definition_ref(code, Type::Class(id), MethodId { owner: id, index: index as u32 }, Vec::new());
            Expr::New(Arc::new(method), Vec::new(), Vec::new())
        }
        _ => Expr::NULL,
    };
    Stmt::Throw(Some(value))
}

/// Adds the end of a function which has to return something.
fn add_end(context: &Context, block: &mut Block, result: &Type) {
    let last = block.iter().rposition(|s| !matches!(s, Stmt::Comment(_)));
    if let Some(last) = last
        && let Stmt::Expr(value @ (Expr::Call(..) | Expr::Invoke(..) | Expr::Property(..))) = &block[last]
        && context.type_of(value) == *result
    {
        // The compiler saw that the called method always throws.
        block[last] = Stmt::Return(Some(value.clone()));
        return;
    }
    block.push(not_known(context.code));
}

fn is_void(of: &Type) -> bool {
    *of == Type::VOID
}

fn ends(context: &Context, block: &[Stmt]) -> bool {
    Flow::new(context).function(block, Some(Vec::new())).is_some()
}

/// Adds missing values and results to the code of a method.
pub fn complete(context: &Context, method: &Method, result: &Type, has_values: bool, block: &mut Block) {
    // Functions inside the method first
    functions(block, &mut |block, of, is_async, is_lambda| {
        let result = if is_lambda { context.invoke_method(of).map(|m| m.result) } else { Some(of.clone()) };
        let Some(result) = result else { return };
        let result = if is_async { result.arguments().last().cloned().unwrap_or(Type::VOID) } else { result };
        if !is_void(&result) && !has_yield(block) && ends(context, block) {
            add_end(context, block, &result);
        }
    });
    if !is_void(result) && !has_yield(block) && ends(context, block) {
        add_end(context, block, result);
    }
    let mut flow = Flow::new(context);
    let mut declared = Vec::new();
    add_declared(block, &mut |variable| declared.push(variable));
    for variable in declared {
        let of = context.variable_type(variable);
        if !matches!(of, Type::Reference(_)) {
            flow.add(Root::Variable(variable), &of);
        }
    }
    for (index, parameter) in method.parameters.iter().enumerate() {
        if parameter.flags & (parameter_flags::OUT | parameter_flags::IN) == parameter_flags::OUT
            && let Type::Reference(inner) = &parameter.parameter_type
        {
            let root = Root::Variable(index as VarId);
            flow.add(root, inner);
            flow.results.push(root);
        }
    }
    let is_constructor = &*method.name == ".ctor" && !has_values && context.code.is_value_type(&context.owner);
    if is_constructor {
        flow.add(Root::This, &context.owner);
        flow.results.push(Root::This);
    }
    if flow.count == 0 {
        return;
    }
    // Local functions are called at places where the variables around them already have values.
    let start = Some(vec![0; flow.count.div_ceil(64)]);
    let mut needs = HashMap::new();
    local_functions(block, &mut |function| {
        flow.missing.clear();
        flow.labels.clear();
        let results = std::mem::take(&mut flow.results);
        let _ = flow.function(&function.block, start.clone());
        flow.results = results;
        let mut own = HashSet::new();
        add_declared(&function.block, &mut |variable| {
            own.insert(Root::Variable(variable));
        });
        let missing = flow.missing.iter().filter(|root| !own.contains(root) && **root != Root::This);
        needs.insert(function.name.clone(), missing.copied().collect::<Vec<_>>());
    });
    flow.missing.clear();
    flow.labels.clear();
    flow.needs = needs;
    // Variables lose their value at their declaration.
    let _ = flow.function(block, start);
    let missing = flow.missing;
    if missing.is_empty() {
        return;
    }
    let mut separated = Vec::new();
    separate_patterns(context.code, block, &missing, &mut separated);
    separated.sort_unstable();
    separated.dedup();
    separated.into_iter().rev().for_each(|variable| block.insert(0, Stmt::Declare(variable, None)));
    give_values(context, block, &missing);
    let assign = |target: Expr, of: &Type| Stmt::Expr(Expr::Assign(None, Box::new(target), Box::new(first_value(context, of))));
    for (index, parameter) in method.parameters.iter().enumerate().rev() {
        let variable = index as VarId;
        if let Type::Reference(inner) = &parameter.parameter_type
            && missing.contains(&Root::Variable(variable))
        {
            block.insert(0, assign(Expr::Variable(variable), inner));
        }
    }
    if missing.contains(&Root::This) {
        block.insert(0, assign(Expr::This, &context.owner));
    }
}
