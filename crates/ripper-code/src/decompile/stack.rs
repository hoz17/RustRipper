//! Turns instructions into statements, by following which values are on the stack.

use std::collections::HashMap;
use std::sync::Arc;

use ripper_io::{Result, bail};

use super::types::{Context, negate};
use crate::ast::*;
use crate::il::{IlBody, Op, RegionKind};
use crate::model::*;

pub type NodeId = usize;

/// Statements which are always run together, and what happens after them
#[derive(Clone, Debug)]
pub struct Node {
    pub statements: Block,
    pub end: End,
    pub offset: u32,
    /// The part of a `try` statement to which it belongs, as a number in [`Graph::scopes`]
    pub scope: usize,
}

/// The nodes of a method. The first one is the start.
#[derive(Clone, Debug)]
pub struct Graph {
    pub nodes: Vec<Node>,
    /// The scope around each scope. The first one is the whole method.
    pub scopes: Vec<usize>,
    /// What is missing in the code
    pub notes: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum End {
    Jump(NodeId),
    /// The condition and where it leads if it is true or false
    Branch(Expr, NodeId, NodeId),
    /// The value, the cases and where everything else leads
    Switch(Expr, Vec<(Expr, NodeId)>, NodeId),
    Return(Option<Expr>),
    Throw(Option<Expr>),
    /// The code which is protected and its handlers
    Try(NodeId, Vec<Handler>),
    EndFinally,
    EndFilter(Expr),
}

#[derive(Clone, Debug)]
pub struct Handler {
    pub start: NodeId,
    pub kind: HandlerKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HandlerKind {
    Catch(Type, VarId),
    /// The first node of the filter and the exception
    Filter(NodeId, VarId),
    Finally,
    Fault,
}

impl End {
    pub fn targets(&self) -> Vec<NodeId> {
        match self {
            End::Jump(t) => vec![*t],
            End::Branch(_, a, b) => vec![*a, *b],
            End::Switch(_, cases, other) => cases.iter().map(|c| c.1).chain([*other]).collect(),
            End::Try(body, handlers) => {
                let mut result = vec![*body];
                for handler in handlers {
                    if let HandlerKind::Filter(filter, _) = handler.kind {
                        result.push(filter);
                    }
                    result.push(handler.start);
                }
                result
            }
            _ => Vec::new(),
        }
    }

    pub fn targets_mut(&mut self) -> Vec<&mut NodeId> {
        match self {
            End::Jump(t) => vec![t],
            End::Branch(_, a, b) => vec![a, b],
            End::Switch(_, cases, other) => cases.iter_mut().map(|c| &mut c.1).chain([other]).collect(),
            End::Try(body, handlers) => {
                let mut result = vec![body];
                for handler in handlers {
                    if let HandlerKind::Filter(filter, _) = &mut handler.kind {
                        result.push(filter);
                    }
                    result.push(&mut handler.start);
                }
                result
            }
            _ => Vec::new(),
        }
    }

    pub fn expression_mut(&mut self) -> Option<&mut Expr> {
        match self {
            End::Branch(value, ..)
            | End::Switch(value, ..)
            | End::Return(Some(value))
            | End::Throw(Some(value))
            | End::EndFilter(value) => Some(value),
            _ => None,
        }
    }

    pub fn expression(&self) -> Option<&Expr> {
        match self {
            End::Branch(value, ..)
            | End::Switch(value, ..)
            | End::Return(Some(value))
            | End::Throw(Some(value))
            | End::EndFilter(value) => Some(value),
            _ => None,
        }
    }
}

/// Gives the data of fields with the first values of arrays.
pub type FieldData<'a> = &'a dyn Fn(&FieldRef) -> Option<Vec<u8>>;

struct Builder<'a, 'b> {
    context: &'b mut Context<'a>,
    body: &'b IlBody,
    data: FieldData<'b>,
    /// The type of the results of the method
    result: Type,
    has_this: bool,
    /// The variables of the parameters and of the local variables
    first_argument: VarId,
    first_local: VarId,
    /// The first instruction of each node
    starts: Vec<usize>,
    node_of: HashMap<usize, NodeId>,
    /// The values which are on the stack at the start of a node. Most of them are variables.
    entries: Vec<Option<Vec<Expr>>>,
    stack: Vec<Expr>,
    statements: Block,
    /// Whether simple addresses stay as they are on the stack instead of going into variables
    has_fixed_addresses: bool,
}

/// Where the variables of a method begin
pub struct Layout {
    pub has_this: bool,
    pub first_argument: VarId,
    pub first_local: VarId,
    pub result: Type,
}

/// Splits the code of a method into nodes. The first one is the start.
pub fn build(context: &mut Context, body: &IlBody, layout: Layout, data: FieldData) -> Result<Graph> {
    let count = body.instructions.len();
    if count == 0 {
        bail!("the method has no code");
    }
    let mut is_start = vec![false; count + 1];
    is_start[0] = true;
    for (index, instruction) in body.instructions.iter().enumerate() {
        for &target in instruction.op.targets() {
            is_start[target] = true;
        }
        if !instruction.op.targets().is_empty() || !instruction.op.falls_through() {
            is_start[index + 1] = true;
        }
    }
    for region in &body.regions {
        for place in [region.body.start, region.body.end, region.handler.start, region.handler.end] {
            is_start[place] = true;
        }
        if let RegionKind::Filter(start) = region.kind {
            is_start[start] = true;
        }
    }
    let starts: Vec<usize> = (0..count).filter(|&i| is_start[i]).collect();
    let node_of = starts.iter().enumerate().map(|(node, &start)| (start, node)).collect();
    let entries = vec![None; starts.len()];
    let count = context.variables.len();
    let mut builder = Builder {
        context,
        body,
        data,
        result: layout.result,
        has_this: layout.has_this,
        first_argument: layout.first_argument,
        first_local: layout.first_local,
        starts,
        node_of,
        entries,
        stack: Vec::new(),
        statements: Vec::new(),
        has_fixed_addresses: true,
    };
    let (nodes, scopes) = match builder.run() {
        Ok(result) => result,
        // Some code chooses between several addresses.
        Err(_) => {
            builder.context.variables.truncate(count);
            builder.entries.iter_mut().for_each(|e| *e = None);
            builder.stack.clear();
            builder.statements.clear();
            builder.has_fixed_addresses = false;
            builder.run()?
        }
    };
    Ok(Graph { nodes, scopes, notes: Vec::new() })
}

/// Runs one instruction with the given values. Returns the result, if there is one, and adds the statements to the others.
pub fn run_single(context: &mut Context, data: FieldData, statements: &mut Block, op: &Op, values: Vec<Expr>) -> Result<Option<Expr>> {
    let body = IlBody::default();
    let mut builder = Builder {
        context,
        body: &body,
        data,
        result: Type::VOID,
        has_this: false,
        first_argument: 0,
        first_local: 0,
        starts: Vec::new(),
        node_of: HashMap::new(),
        entries: Vec::new(),
        stack: values,
        statements: std::mem::take(statements),
        has_fixed_addresses: true,
    };
    let result = builder.run_instruction(op, 0);
    *statements = std::mem::take(&mut builder.statements);
    result?;
    Ok(builder.stack.pop())
}

/// Whether an expression has the same value after other code was run, if its variables do not change.
fn is_stable(value: &Expr) -> bool {
    match value {
        Expr::Constant(_) | Expr::Enum(..) | Expr::Default(_) | Expr::This | Expr::Variable(_) | Expr::TypeOf(_) | Expr::SizeOf(_) => true,
        Expr::Unary(_, inner) | Expr::Cast(_, inner) | Expr::As(inner, _) | Expr::Is(inner, _, None) => is_stable(inner),
        Expr::Binary(op, a, b) if !matches!(op, BinaryOp::Divide | BinaryOp::Remainder) => is_stable(a) && is_stable(b),
        Expr::AddressOf(inner) => match &**inner {
            Expr::Variable(_) | Expr::This => true,
            Expr::Field(Some(target), _) => is_stable(target),
            Expr::Field(None, _) => true,
            _ => false,
        },
        Expr::Delegate(_, target, _) => target.as_ref().is_none_or(|t| is_stable(t)),
        _ => false,
    }
}

/// Whether an expression only reads something
pub fn is_pure(value: &Expr) -> bool {
    let mut result = true;
    value.visit(&mut |part| {
        result &= !matches!(
            part,
            Expr::Call(..)
                | Expr::Property(..)
                | Expr::Invoke(..)
                | Expr::New(..)
                | Expr::NewArray(..)
                | Expr::Assign(..)
                | Expr::Increment(..)
                | Expr::Await(..)
                | Expr::Throw(_)
                | Expr::StackAlloc(..)
                | Expr::Unknown(..)
        );
    });
    result
}

pub fn uses_variable(value: &Expr, variable: VarId) -> bool {
    let mut result = false;
    value.visit(&mut |part| result |= *part == Expr::Variable(variable));
    result
}

/// Whether a method is a part of a property or event
fn accessor(code: &Code, method: &MethodRef) -> Option<Accessor> {
    let name = method.name.rsplit_once('.').map_or(&*method.name, |(_, name)| name);
    if let Some(id) = method.id
        && code.get(id.owner).methods[id.index as usize].flags & method_flags::SPECIAL_NAME == 0
    {
        return None;
    }
    if !method.arguments.is_empty() {
        return None;
    }
    match name.split_once('_')?.0 {
        "get" if method.result != Type::VOID => Some(Accessor::Get),
        "set" if method.result == Type::VOID && !method.parameters.is_empty() => Some(Accessor::Set),
        "add" if method.parameters.len() == 1 => Some(Accessor::Add),
        "remove" if method.parameters.len() == 1 => Some(Accessor::Remove),
        _ => None,
    }
}

fn access_value(kind: Accessor, target: Option<Box<Expr>>, method: &Arc<MethodRef>, mut arguments: Vec<Expr>) -> Expr {
    if kind == Accessor::Get {
        return Expr::Property(target, method.clone(), arguments);
    }
    let value = arguments.pop().unwrap_or(Expr::NULL);
    let op = match kind {
        Accessor::Add => Some(BinaryOp::Add),
        Accessor::Remove => Some(BinaryOp::Subtract),
        _ => None,
    };
    Expr::Assign(op, Box::new(Expr::Property(target, method.clone(), arguments)), Box::new(value))
}

/// The use of a method, which can also be a part of a property or event
pub fn call_value(code: &Code, target: Option<Box<Expr>>, method: &Arc<MethodRef>, arguments: Vec<Expr>) -> Expr {
    match accessor(code, method) {
        Some(kind) => access_value(kind, target, method, arguments),
        None => Expr::Call(target, method.clone(), arguments),
    }
}

impl Builder<'_, '_> {
    fn run(&mut self) -> Result<(Vec<Node>, Vec<usize>)> {
        let count = self.starts.len();
        let mut nodes: Vec<Option<Node>> = vec![None; count];
        self.entries[0] = Some(Vec::new());
        // Nodes are visited in the order of the code, so that the values on the stack are mostly known before they are needed.
        let mut open = std::collections::BTreeSet::from([0]);
        // The exceptions are on the stack when their handlers start.
        let mut exceptions = HashMap::new();
        for (index, region) in self.body.regions.iter().enumerate() {
            let start = self.node_of[&region.handler.start];
            match &region.kind {
                RegionKind::Catch(of) => {
                    let variable = self.new_variable(of.clone());
                    self.entries[start] = Some(vec![Expr::Variable(variable)]);
                    exceptions.insert(index, variable);
                }
                RegionKind::Filter(filter) => {
                    let variable = self.new_variable(self.context.system_type("Exception"));
                    self.entries[start] = Some(vec![Expr::Variable(variable)]);
                    let filter = self.node_of[filter];
                    self.entries[filter] = Some(vec![Expr::Variable(variable)]);
                    exceptions.insert(index, variable);
                }
                _ => self.entries[start] = Some(Vec::new()),
            }
        }
        while let Some(index) = open.pop_first() {
            if nodes[index].is_some() {
                continue;
            }
            let node = self.run_node(index)?;
            open.extend(node.end.targets());
            nodes[index] = Some(node);
            // Handlers are reached if the code which they protect is reached.
            for region in &self.body.regions {
                if region.body.contains(&self.starts[index]) {
                    open.insert(self.node_of[&region.handler.start]);
                    if let RegionKind::Filter(filter) = region.kind {
                        open.insert(self.node_of[&filter]);
                    }
                }
            }
        }
        // Code which is never reached
        let mut result: Vec<Node> = nodes
            .into_iter()
            .enumerate()
            .map(|(i, node)| {
                let offset = self.body.instructions[self.starts[i]].offset;
                node.unwrap_or(Node { statements: Vec::new(), end: End::Return(None), offset, scope: 0 })
            })
            .collect();
        let scopes = self.add_regions(&mut result, &exceptions);
        Ok((result, scopes))
    }

    /// Adds a node before each protected part, from which the handlers can be reached.
    fn add_regions(&mut self, nodes: &mut Vec<Node>, exceptions: &HashMap<usize, VarId>) -> Vec<usize> {
        // Regions with the same protected part belong together. Inner ones come first in the list.
        let mut groups: Vec<(std::ops::Range<usize>, Vec<usize>)> = Vec::new();
        for (index, region) in self.body.regions.iter().enumerate() {
            match groups.iter_mut().find(|(body, _)| *body == region.body) {
                Some((_, members)) => members.push(index),
                None => groups.push((region.body.clone(), vec![index])),
            }
        }
        // Larger parts are around smaller ones, so they have to be in front of them.
        groups.sort_by_key(|(body, members)| (body.len(), members[0]));
        let scopes = self.add_scopes(nodes, &groups);
        let mut starts = self.starts.clone();
        for (body, members) in groups {
            let start = self.node_of[&body.start];
            // The first node of the part can already be the node of an inner region.
            let mut target = start;
            while let Some(outer) = (self.starts.len()..nodes.len()).find(|&n| matches!(nodes[n].end, End::Try(t, _) if t == target)) {
                target = outer;
            }
            let handlers = members
                .iter()
                .map(|&m| {
                    let region = &self.body.regions[m];
                    let kind = match &region.kind {
                        RegionKind::Catch(of) => HandlerKind::Catch(of.clone(), exceptions[&m]),
                        RegionKind::Filter(filter) => HandlerKind::Filter(self.node_of[filter], exceptions[&m]),
                        RegionKind::Finally => HandlerKind::Finally,
                        RegionKind::Fault => HandlerKind::Fault,
                    };
                    Handler { start: self.node_of[&region.handler.start], kind }
                })
                .collect();
            let number = nodes.len();
            // The statement itself is in the scope around the protected part.
            let is_part =
                |r: &std::ops::Range<usize>| r.contains(&body.start) && (r.len() > body.len() || *r != body && r.len() == body.len());
            let around = self.scope_ranges(&scopes.1).filter(|(r, _)| is_part(r)).min_by_key(|(r, _)| r.len()).map_or(0, |(_, s)| s);
            nodes.push(Node { statements: Vec::new(), end: End::Try(target, handlers), offset: nodes[start].offset, scope: around });
            starts.push(body.start);
            // Jumps from outside lead to the new node.
            for index in 0..number {
                let is_inside = body.contains(&starts[index]);
                if is_inside && index >= self.starts.len() && starts[index] == body.start {
                    continue;
                }
                if !is_inside {
                    nodes[index].end.targets_mut().into_iter().filter(|t| **t == target).for_each(|t| *t = number);
                }
            }
        }
        // The method can begin with a protected part.
        let first = (self.starts.len()..nodes.len()).rfind(|&n| starts[n] == 0);
        if let Some(first) = first {
            let start = nodes[first].clone();
            // The start has to stay the first node.
            nodes.push(nodes[0].clone());
            let moved = nodes.len() - 1;
            nodes[0] = start;
            for (index, node) in nodes.iter_mut().enumerate() {
                for target in node.end.targets_mut() {
                    if *target == 0 {
                        *target = moved;
                    } else if *target == first && index != 0 {
                        *target = 0;
                    }
                }
            }
        }
        scopes.0
    }

    /// Finds the innermost part of a `try` statement for each node. Returns the scopes around the scopes and the parts of the code.
    fn add_scopes(&self, nodes: &mut [Node], groups: &[(std::ops::Range<usize>, Vec<usize>)]) -> (Vec<usize>, Vec<std::ops::Range<usize>>) {
        let mut ranges = Vec::new();
        for (body, members) in groups {
            ranges.push(body.clone());
            for &member in members {
                let region = &self.body.regions[member];
                if let RegionKind::Filter(filter) = region.kind {
                    ranges.push(filter..region.handler.start);
                }
                ranges.push(region.handler.clone());
            }
        }
        let innermost = |place: usize, than: usize| {
            let around = ranges.iter().enumerate().filter(|(_, r)| r.contains(&place) && r.len() > than);
            around.min_by_key(|(_, r)| r.len()).map_or(0, |(i, _)| i + 1)
        };
        for (node, &start) in nodes.iter_mut().zip(&self.starts) {
            node.scope = innermost(start, 0);
        }
        let parents = std::iter::once(0).chain(ranges.iter().map(|r| innermost(r.start, r.len()))).collect();
        (parents, ranges)
    }

    fn scope_ranges<'r>(&self, ranges: &'r [std::ops::Range<usize>]) -> impl Iterator<Item = (&'r std::ops::Range<usize>, usize)> {
        ranges.iter().enumerate().map(|(i, r)| (r, i + 1))
    }

    fn new_variable(&mut self, var_type: Type) -> VarId {
        self.context.add_variable(var_type)
    }

    fn argument(&self, number: u16) -> Expr {
        match number.checked_sub(u16::from(self.has_this)) {
            Some(number) => Expr::Variable(self.first_argument + VarId::from(number)),
            None => Expr::This,
        }
    }

    fn local(&self, number: u16) -> VarId {
        self.first_local + VarId::from(number)
    }

    fn pop(&mut self) -> Result<Expr> {
        match self.stack.pop() {
            Some(value) => Ok(value),
            None => bail!("a value is missing on the stack"),
        }
    }

    fn pop_many(&mut self, count: usize) -> Result<Vec<Expr>> {
        if self.stack.len() < count {
            bail!("a value is missing on the stack");
        }
        Ok(self.stack.split_off(self.stack.len() - count))
    }

    /// Moves values from the stack into variables if a statement could change them.
    fn protect(&mut self, changed: &[VarId]) {
        for index in 0..self.stack.len() {
            let is_safe = is_stable(&self.stack[index]) && !changed.iter().any(|&v| uses_variable(&self.stack[index], v));
            if !is_safe {
                let value = std::mem::replace(&mut self.stack[index], Expr::NULL);
                let variable = self.new_variable(self.context.type_of(&value));
                self.statements.push(Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(variable)), Box::new(value))));
                self.stack[index] = Expr::Variable(variable);
            }
        }
    }

    fn add_statement(&mut self, value: Expr) {
        let mut changed = Vec::new();
        if !self.stack.is_empty() {
            value.visit(&mut |part| changed.extend(self.changed_variable(part)));
        }
        self.protect(&changed);
        self.statements.push(Stmt::Expr(value));
    }

    /// The variable which an expression can change
    fn changed_variable(&self, value: &Expr) -> Option<VarId> {
        let mut target = match value {
            Expr::Assign(_, target, _) | Expr::AddressOf(target) | Expr::Call(Some(target), ..) => &**target,
            _ => return None,
        };
        while let Expr::Field(Some(inner), _) = target
            && self.context.code.is_value_type(&self.context.type_of(inner))
        {
            target = inner;
        }
        match target {
            Expr::Variable(variable) => Some(*variable),
            _ => None,
        }
    }

    fn assign(&mut self, target: Expr, value: Expr) {
        let to = self.context.type_of(&target);
        let value = match &to {
            Type::Reference(of) => self.reference(value, of),
            _ => self.context.coerce(value, &to),
        };
        self.add_statement(Expr::Assign(None, Box::new(target), Box::new(value)));
    }

    /// The value to which an address leads
    fn dereference(&self, address: Expr, of: &Type) -> Expr {
        match address {
            Expr::AddressOf(inner) => {
                // A part of a value or several values can be read at once.
                let from = self.context.type_of(&inner);
                let size = |t: &Type| match t {
                    Type::Primitive(p) => super::types::size_of(*p),
                    other => self.context.code.enum_type(other).and_then(super::types::size_of),
                };
                let is_struct =
                    size(&from).is_some() || self.context.code.is_value_type(&from) && self.context.code.definition(&from).is_some();
                if size(of).is_some() && size(of) != size(&from) && is_struct {
                    let pointer = Type::Pointer(Arc::new(of.clone()));
                    return Expr::Dereference(Box::new(Expr::Cast(pointer, Box::new(Expr::AddressOf(inner)))), of.clone());
                }
                *inner
            }
            Expr::This => Expr::This,
            other => {
                let address = self.context.type_of(&other);
                let actual = match &address {
                    Type::Reference(inner) | Type::Pointer(inner) if **inner != Type::VOID => (**inner).clone(),
                    _ => of.clone(),
                };
                if matches!(address, Type::Reference(_)) {
                    return Expr::Dereference(Box::new(other), actual);
                }
                // The size in the instruction matters for pointers to something else.
                let size = |t: &Type| if let Type::Primitive(p) = t { super::types::size_of(*p) } else { None };
                let is_known = matches!(&address, Type::Pointer(inner) if **inner != Type::VOID);
                if is_known && (*of == Type::OBJECT || *of == actual || size(of).is_some() && size(of) == size(&actual)) {
                    return Expr::Dereference(Box::new(other), actual);
                }
                let pointer = Expr::Cast(Type::Pointer(Arc::new(of.clone())), Box::new(other));
                Expr::Dereference(Box::new(pointer), of.clone())
            }
        }
    }

    /// The object of a field or method of a type
    fn object(&self, value: Expr, owner: &Type) -> Expr {
        let is_struct = self.context.code.is_value_type(owner);
        match value {
            Expr::AddressOf(inner) => *inner,
            // The type of the pointer can be another one.
            other
                if is_struct
                    && match self.context.type_of(&other) {
                        Type::Pointer(inner) => *inner != *owner,
                        Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr) => !matches!(owner, Type::Primitive(_)),
                        _ => false,
                    } =>
            {
                let pointer = Expr::Cast(Type::Pointer(Arc::new(owner.clone())), Box::new(other));
                Expr::Dereference(Box::new(pointer), owner.clone())
            }
            other => match self.context.type_of(&other) {
                Type::Reference(inner) | Type::Pointer(inner) => Expr::Dereference(Box::new(other), (*inner).clone()),
                _ => other,
            },
        }
    }

    /// Puts the values on the stack into the variables with which the next nodes start.
    fn leave_stack(&mut self, targets: &[NodeId]) -> Result<()> {
        if self.stack.is_empty() {
            for &target in targets {
                self.entries[target].get_or_insert_default();
            }
            return Ok(());
        }
        let known = targets.iter().find_map(|&t| self.entries[t].clone());
        // Addresses cannot be kept in variables.
        let can_be_fixed = self.has_fixed_addresses;
        let is_fixed = |value: &Expr| match value {
            _ if !can_be_fixed => false,
            Expr::This => true,
            Expr::AddressOf(inner) => match &**inner {
                Expr::Variable(_) | Expr::Field(None, _) => true,
                Expr::Field(Some(target), _) => **target == Expr::This,
                _ => false,
            },
            _ => false,
        };
        let entry: Vec<Expr> = match known {
            Some(entry) if entry.len() == self.stack.len() => entry,
            Some(_) => bail!("the stack is not the same for all jumps"),
            None => {
                let mut entry = Vec::new();
                for index in 0..self.stack.len() {
                    let value = self.stack[index].clone();
                    entry.push(if is_fixed(&value) { value } else { Expr::Variable(self.new_variable(self.context.type_of(&value))) });
                }
                entry
            }
        };
        let mut values = Vec::new();
        let mut variables: Vec<VarId> = Vec::new();
        for (value, place) in std::mem::take(&mut self.stack).into_iter().zip(&entry) {
            match place {
                Expr::Variable(variable) => {
                    values.push(value);
                    variables.push(*variable);
                }
                place if *place == value => {}
                _ => bail!("the stack has different addresses"),
            }
        }
        // A variable can be needed for another one.
        let is_mixed = values.iter().enumerate().any(|(i, value)| variables[..i].iter().any(|&v| uses_variable(value, v)));
        let values: Vec<Expr> = if is_mixed {
            values
                .into_iter()
                .map(|value| {
                    let copy = self.new_variable(self.context.type_of(&value));
                    self.statements.push(Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(copy)), Box::new(value))));
                    Expr::Variable(copy)
                })
                .collect()
        } else {
            values
        };
        for (&variable, value) in variables.iter().zip(values) {
            if value == Expr::Variable(variable) {
                continue;
            }
            // Constants say little about the type.
            let (old, new) = (self.context.variable_type(variable), self.context.type_of(&value));
            let is_weak = |t: &Type| *t == Type::OBJECT || *t == Type::Primitive(Primitive::I32);
            let is_null = matches!(value, Expr::Constant(Constant::Null));
            // Values of different classes have the class from which both are derived.
            let common = if is_null || is_weak(&old) { None } else { self.context.common_type(&old, &new) };
            if let Some(common) = common {
                self.context.variables[variable as usize].var_type = common;
            } else if old != new && is_weak(&old) && !is_null {
                self.context.variables[variable as usize].var_type = new;
            }
            self.statements.push(Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(variable)), Box::new(value))));
        }
        for &target in targets {
            let Some(other) = self.entries[target].clone() else {
                self.entries[target] = Some(entry.clone());
                continue;
            };
            if other.len() != entry.len() {
                bail!("the stack is not the same for all jumps");
            }
            // Another jump to this node came first and uses other variables.
            for (from, to) in entry.iter().zip(&other).filter(|(from, to)| from != to) {
                let (Expr::Variable(_), Expr::Variable(_)) = (from, to) else { bail!("the stack has different addresses") };
                self.statements.push(Stmt::Expr(Expr::Assign(None, Box::new(to.clone()), Box::new(from.clone()))));
            }
        }
        Ok(())
    }

    fn run_node(&mut self, index: NodeId) -> Result<Node> {
        let start = self.starts[index];
        let end = self.starts.get(index + 1).copied().unwrap_or(self.body.instructions.len());
        self.stack = self.entries[index].clone().unwrap_or_default();
        self.statements = Vec::new();
        let offset = self.body.instructions[start].offset;
        for number in start..end {
            let instruction = &self.body.instructions[number];
            if let Some(end) = self.run_instruction(&instruction.op, number + 1)? {
                return Ok(Node { statements: std::mem::take(&mut self.statements), end, offset, scope: 0 });
            }
        }
        let Some(&next) = self.node_of.get(&end) else {
            return Ok(Node { statements: std::mem::take(&mut self.statements), end: End::Return(None), offset, scope: 0 });
        };
        self.leave_stack(&[next])?;
        Ok(Node { statements: std::mem::take(&mut self.statements), end: End::Jump(next), offset, scope: 0 })
    }

    fn branch(&mut self, condition: Expr, target: usize, next: usize) -> Result<Option<End>> {
        let (target, next) = (self.node_of[&target], *self.node_of.get(&next).unwrap_or(&0));
        if target == next {
            if !is_pure(&condition) {
                self.add_statement(condition);
            }
            self.leave_stack(&[next])?;
            return Ok(Some(End::Jump(next)));
        }
        let mut condition = condition;
        if !self.stack.is_empty() && !is_stable(&condition) {
            // The condition is calculated after the values on the stack, but before they are stored.
            self.protect(&[]);
            let variable = self.new_variable(Type::Primitive(Primitive::Bool));
            self.statements.push(Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(variable)), Box::new(condition))));
            condition = Expr::Variable(variable);
        }
        self.leave_stack(&[target, next])?;
        Ok(Some(End::Branch(condition, target, next)))
    }

    /// Runs an instruction. Returns something if the node ends with it.
    fn run_instruction(&mut self, op: &Op, next: usize) -> Result<Option<End>> {
        match op {
            Op::Nop => {}
            Op::Constant(constant) => self.stack.push(Expr::Constant(constant.clone())),
            Op::LoadArgument(number) => {
                let value = self.argument(*number);
                self.stack.push(value);
            }
            Op::LoadArgumentAddress(number) => {
                let value = self.argument(*number);
                self.stack.push(Expr::AddressOf(Box::new(value)));
            }
            Op::StoreArgument(number) => {
                let value = self.pop()?;
                let target = self.argument(*number);
                self.assign(target, value);
            }
            Op::LoadLocal(number) => self.stack.push(Expr::Variable(self.local(*number))),
            Op::LoadLocalAddress(number) => self.stack.push(Expr::AddressOf(Box::new(Expr::Variable(self.local(*number))))),
            Op::StoreLocal(number) => {
                let value = self.pop()?;
                self.assign(Expr::Variable(self.local(*number)), value);
            }
            Op::Duplicate => {
                let value = self.pop()?;
                if is_stable(&value) {
                    self.stack.extend([value.clone(), value]);
                } else {
                    let variable = self.new_variable(self.context.type_of(&value));
                    self.add_statement(Expr::Assign(None, Box::new(Expr::Variable(variable)), Box::new(value)));
                    self.stack.extend([Expr::Variable(variable), Expr::Variable(variable)]);
                }
            }
            Op::Pop => {
                let value = self.pop()?;
                if !is_pure(&value) {
                    self.add_statement(value);
                }
            }
            Op::Call(method, is_virtual, constrained) => self.call(method, *is_virtual, constrained.as_ref())?,
            Op::CallIndirect(signature) => {
                let _pointer = self.pop()?;
                let mut arguments = self.pop_many(signature.parameters.len() + usize::from(signature.has_this))?;
                arguments.iter_mut().for_each(|a| *a = std::mem::replace(a, Expr::NULL));
                let value = Expr::Unknown("a call through a pointer".into(), signature.result.clone(), arguments);
                if signature.result == Type::VOID { self.add_statement(value) } else { self.stack.push(value) }
            }
            Op::NewObject(method) => self.new_object(method)?,
            Op::LoadField(field) => {
                let target = if field.is_static { None } else { Some(self.pop()?) };
                let target = target.map(|t| Box::new(self.object(t, &field.owner)));
                self.stack.push(field_or_buffer(target, field));
            }
            Op::LoadFieldAddress(field) => {
                let target = if field.is_static { None } else { Some(self.pop()?) };
                let target = target.map(|t| Box::new(self.object(t, &field.owner)));
                self.stack.push(Expr::AddressOf(Box::new(field_or_buffer(target, field))));
            }
            Op::StoreField(field) => {
                let value = self.pop()?;
                let target = if field.is_static { None } else { Some(self.pop()?) };
                let target = target.map(|t| Box::new(self.object(t, &field.owner)));
                self.assign(field_or_buffer(target, field), value);
            }
            Op::LoadFunction(method, is_virtual) => {
                let target = if *is_virtual { Some(Box::new(self.pop()?)) } else { None };
                self.stack.push(Expr::Delegate(Type::FunctionPointer, target, method.clone()));
            }
            Op::LoadIndirect(of) => {
                let address = self.pop()?;
                let value = self.dereference(address, of);
                self.stack.push(value);
            }
            Op::StoreIndirect(of) => {
                let value = self.pop()?;
                let address = self.pop()?;
                let target = self.dereference(address, of);
                self.assign(target, value);
            }
            Op::InitObject(of) => {
                let address = self.pop()?;
                let target = self.dereference(address, of);
                self.add_statement(Expr::Assign(None, Box::new(target), Box::new(Expr::Default(of.clone()))));
            }
            Op::NewArray(of) => {
                let size = self.pop()?;
                self.stack.push(Expr::NewArray(of.clone(), vec![size], None));
            }
            Op::LoadLength => {
                let array = self.pop()?;
                self.stack.push(Expr::Length(Box::new(array)));
            }
            Op::LoadElement(_) => {
                let index = self.pop()?;
                let array = self.pop()?;
                self.stack.push(Expr::Element(Box::new(array), vec![self.context.index(index)]));
            }
            Op::LoadElementAddress(_) => {
                let index = self.pop()?;
                let array = self.pop()?;
                self.stack.push(Expr::AddressOf(Box::new(Expr::Element(Box::new(array), vec![self.context.index(index)]))));
            }
            Op::StoreElement(_) => {
                let value = self.pop()?;
                let index = self.pop()?;
                let array = self.pop()?;
                self.assign(Expr::Element(Box::new(array), vec![self.context.index(index)]), value);
            }
            Op::Binary(op, is_unsigned) => {
                let b = self.pop()?;
                let a = self.pop()?;
                let value = self.context.binary(*op, *is_unsigned, a, b);
                self.stack.push(value);
            }
            Op::Unary(op) => {
                let value = self.pop()?;
                let value = match (op, &value) {
                    (UnaryOp::Not, _) => negate(self.context.condition(value)),
                    (UnaryOp::Negate, _) => self.context.negative(value),
                    _ => Expr::Unary(*op, Box::new(value)),
                };
                self.stack.push(value);
            }
            Op::Compare(comparison) => {
                let b = self.pop()?;
                let a = self.pop()?;
                let value = self.context.binary(comparison.op, comparison.is_unsigned, a, b);
                self.stack.push(value);
            }
            Op::Convert(to, is_unsigned) => {
                let value = self.pop()?;
                let value = self.context.convert(value, *to, *is_unsigned);
                self.stack.push(value);
            }
            Op::Cast(of) => {
                let value = self.pop()?;
                let is_same = self.context.type_of(&value) == *of;
                self.stack.push(if is_same { value } else { Expr::Cast(of.clone(), Box::new(value)) });
            }
            Op::IsInstance(of) => {
                let value = self.pop()?;
                self.stack.push(Expr::As(Box::new(value), of.clone()));
            }
            Op::Box(of) => {
                let value = self.pop()?;
                let value = self.context.coerce(value, of);
                self.stack.push(value);
            }
            Op::Unbox(of) => {
                let value = self.unbox(of)?;
                self.stack.push(Expr::AddressOf(Box::new(value)));
            }
            Op::UnboxAny(of) => {
                let value = self.unbox(of)?;
                self.stack.push(value);
            }
            Op::TypeToken(of) => self.stack.push(Expr::TypeOf(of.clone())),
            Op::FieldToken(field) => self.stack.push(Expr::Field(None, field.clone())),
            Op::MethodToken(method) => self.stack.push(Expr::Delegate(Type::FunctionPointer, None, method.clone())),
            Op::SizeOf(of) => self.stack.push(Expr::SizeOf(of.clone())),
            Op::StackAlloc => {
                let size = self.pop()?;
                self.stack.push(Expr::StackAlloc(Type::Primitive(Primitive::U8), Box::new(size)));
            }
            Op::Branch(target) => {
                let target = self.node_of[target];
                self.leave_stack(&[target])?;
                return Ok(Some(End::Jump(target)));
            }
            Op::Leave(target) => {
                self.stack.clear();
                let target = self.node_of[target];
                self.leave_stack(&[target])?;
                return Ok(Some(End::Jump(target)));
            }
            Op::BranchTrue(target) | Op::BranchFalse(target) => {
                let value = self.pop()?;
                let condition = self.context.condition(value);
                let condition = if matches!(op, Op::BranchTrue(_)) { condition } else { negate(condition) };
                return self.branch(condition, *target, next);
            }
            Op::BranchCompare(comparison, target) => {
                let b = self.pop()?;
                let a = self.pop()?;
                let condition = self.context.binary(comparison.op, comparison.is_unsigned, a, b);
                return self.branch(condition, *target, next);
            }
            Op::Switch(targets) => {
                let value = self.pop()?;
                if !self.stack.is_empty() {
                    self.protect(&[]);
                }
                let mut targets: Vec<NodeId> = targets.iter().map(|t| self.node_of[t]).collect();
                let other = self.node_of[&next];
                targets.push(other);
                self.leave_stack(&targets)?;
                targets.pop();
                let cases = targets.into_iter().enumerate().filter(|(_, t)| *t != other).map(|(i, t)| (Expr::int(i as i32), t)).collect();
                return Ok(Some(End::Switch(value, cases, other)));
            }
            Op::Return => {
                let result = self.result.clone();
                if result == Type::VOID {
                    return Ok(Some(End::Return(None)));
                }
                let value = self.pop()?;
                let value = self.context.coerce(value, &result);
                return Ok(Some(End::Return(Some(value))));
            }
            Op::Throw => {
                let value = self.pop()?;
                return Ok(Some(End::Throw(Some(value))));
            }
            Op::Rethrow => return Ok(Some(End::Throw(None))),
            Op::EndFinally => return Ok(Some(End::EndFinally)),
            Op::EndFilter => {
                let value = self.pop()?;
                return Ok(Some(End::EndFilter(self.context.condition(value))));
            }
            Op::CopyBlock | Op::InitBlock => {
                let arguments = self.pop_many(3)?;
                let name = if matches!(op, Op::CopyBlock) { "a copy of memory" } else { "a change of memory" };
                self.add_statement(Expr::Unknown(name.into(), Type::VOID, arguments));
            }
            Op::Unknown(reason, count, of) => {
                let arguments = self.pop_many(usize::from(*count))?;
                let value = Expr::Unknown(reason.clone(), of.clone(), arguments);
                if *of == Type::VOID { self.add_statement(value) } else { self.stack.push(value) }
            }
        }
        Ok(None)
    }

    fn unbox(&mut self, of: &Type) -> Result<Expr> {
        let value = self.pop()?;
        // `x is T` was checked before.
        let value = match value {
            Expr::As(inner, checked) if checked == *of => *inner,
            other => other,
        };
        Ok(if self.context.type_of(&value) == *of { value } else { Expr::Cast(of.clone(), Box::new(value)) })
    }

    /// The arguments of a call, converted to the types of the parameters
    fn arguments(&mut self, method: &MethodRef) -> Result<Vec<Expr>> {
        let values = self.pop_many(method.parameters.len())?;
        let convert = |(value, to): (Expr, &Type)| match to {
            Type::Reference(of) => self.reference(value, of),
            _ => self.context.coerce(value, to),
        };
        Ok(values.into_iter().zip(&method.parameters).map(convert).collect())
    }

    /// An address as it is needed for a reference
    fn reference(&self, value: Expr, of: &Type) -> Expr {
        let to = Type::Pointer(Arc::new(of.clone()));
        match (self.context.type_of(&value), &value) {
            (_, Expr::AddressOf(_)) | (Type::Reference(_), _) => value,
            (Type::Pointer(_) | Type::Primitive(_), _) => {
                let pointer = match self.context.coerce(value, &to) {
                    Expr::NULL => Expr::Cast(to, Box::new(Expr::NULL)),
                    other => other,
                };
                Expr::AddressOf(Box::new(Expr::Dereference(Box::new(pointer), of.clone())))
            }
            _ => value,
        }
    }

    fn push_result(&mut self, value: Expr, result: &Type) {
        if *result == Type::VOID { self.add_statement(value) } else { self.stack.push(value) }
    }

    fn call(&mut self, method: &Arc<MethodRef>, is_virtual: bool, constrained: Option<&Type>) -> Result<()> {
        let mut arguments = self.arguments(method)?;
        let target = if method.is_static { None } else { Some(self.pop()?) };
        let Some(target) = target else {
            return self.call_static(method, arguments);
        };
        if &*method.name == ".ctor" && !matches!(target, Expr::This | Expr::Base) {
            // A structure is created at an address.
            let target = self.dereference(target, &method.owner);
            self.add_statement(Expr::Assign(None, Box::new(target), Box::new(Expr::New(method.clone(), arguments, Vec::new()))));
            return Ok(());
        }
        let code = self.context.code;
        // Methods of arrays with several dimensions
        if matches!(method.owner, Type::Matrix(..)) {
            let target = Box::new(target);
            match &*method.name {
                "Get" => self.stack.push(Expr::Element(target, arguments)),
                "Address" => self.stack.push(Expr::AddressOf(Box::new(Expr::Element(target, arguments)))),
                "Set" => {
                    let value = arguments.pop().unwrap_or(Expr::NULL);
                    self.assign(Expr::Element(target, arguments), value);
                }
                _ => bail!("the method {} of arrays is not known", method.name),
            }
            return Ok(());
        }
        let is_base = !is_virtual
            && target == Expr::This
            && *method.owner.definition() != *self.context.owner.definition()
            && !code.is_value_type(&self.context.owner)
            && method.id.is_none_or(|id| {
                code.get(id.owner).methods[id.index as usize].flags & method_flags::VIRTUAL != 0 || &*method.name == ".ctor"
            });
        let target = match constrained {
            _ if is_base => Expr::Base,
            Some(_) => match target {
                Expr::AddressOf(inner) => *inner,
                other => self.dereference(other, constrained.unwrap_or(&Type::OBJECT)),
            },
            None => self.object(target, &method.owner),
        };
        let name = &*method.name;
        if name == "Invoke" && code.inherits(&method.owner, "System", "MulticastDelegate") {
            self.push_result(Expr::Invoke(Box::new(target), method.clone(), arguments), &method.result);
            return Ok(());
        }
        if let Some(kind) = accessor(self.context.code, method) {
            let target = Some(Box::new(target));
            return self.access(kind, target, method, arguments);
        }
        self.push_result(Expr::Call(Some(Box::new(target)), method.clone(), arguments), &method.result);
        Ok(())
    }

    fn access(&mut self, kind: Accessor, target: Option<Box<Expr>>, method: &Arc<MethodRef>, arguments: Vec<Expr>) -> Result<()> {
        let value = access_value(kind, target, method, arguments);
        if kind == Accessor::Get {
            self.stack.push(value);
        } else {
            self.add_statement(value);
        }
        Ok(())
    }

    fn call_static(&mut self, method: &Arc<MethodRef>, mut arguments: Vec<Expr>) -> Result<()> {
        let code = self.context.code;
        let owner = code.name_of(&method.owner).unwrap_or_default();
        let result = &method.result;
        match (owner, &*method.name) {
            (("System", "Type"), "GetTypeFromHandle") if matches!(arguments.as_slice(), [Expr::TypeOf(_)]) => {
                self.stack.push(arguments.pop().unwrap_or(Expr::NULL));
                return Ok(());
            }
            (("System.Runtime.CompilerServices", "RuntimeHelpers"), "InitializeArray") if arguments.len() == 2 => {
                if let (Expr::Variable(variable), Expr::Field(_, field)) = (&arguments[0], &arguments[1])
                    && self.fill_array(*variable, field)
                {
                    return Ok(());
                }
            }
            (("System", "String"), "Concat") if (2..=4).contains(&arguments.len()) => {
                let mut parts = arguments.into_iter();
                let mut value = parts.next().unwrap_or(Expr::NULL);
                for part in parts {
                    // Without a text at the start, C# would add numbers.
                    let is_text = |e: &Expr| self.context.type_of(e) == Type::STRING;
                    if !is_text(&value) && !is_text(&part) {
                        value = Expr::Binary(BinaryOp::Add, Box::new(Expr::Constant(Constant::String(String::new()))), Box::new(value));
                    }
                    value = Expr::Binary(BinaryOp::Add, Box::new(value), Box::new(part));
                }
                self.stack.push(value);
                return Ok(());
            }
            _ => {}
        }
        if method.name.starts_with("op_") {
            // References are only used to save copies here.
            let mut arguments = arguments
                .into_iter()
                .map(|argument| match argument {
                    Expr::AddressOf(inner) => *inner,
                    other => match self.context.type_of(&other) {
                        Type::Reference(of) => Expr::Dereference(Box::new(other), (*of).clone()),
                        _ => other,
                    },
                })
                .collect::<Vec<_>>();
            let binary = super::types::OPERATORS.iter().find(|(name, _)| *name == &*method.name).map(|(_, op)| *op);
            if let (Some(op), 2) = (binary, arguments.len()) {
                let b = Box::new(arguments.pop().unwrap_or(Expr::NULL));
                let a = Box::new(arguments.pop().unwrap_or(Expr::NULL));
                self.stack.push(Expr::Binary(op, a, b));
                return Ok(());
            }
            let unary = match &*method.name {
                "op_UnaryNegation" => Some(UnaryOp::Negate),
                "op_OnesComplement" => Some(UnaryOp::Complement),
                "op_LogicalNot" => Some(UnaryOp::Not),
                _ => None,
            };
            if let (Some(op), 1) = (unary, arguments.len()) {
                self.stack.push(Expr::Unary(op, Box::new(arguments.remove(0))));
                return Ok(());
            }
            if &*method.name == "op_UnaryPlus" && arguments.len() == 1 {
                self.stack.push(arguments.remove(0));
                return Ok(());
            }
            if matches!(&*method.name, "op_Explicit" | "op_Implicit") && arguments.len() == 1 {
                self.stack.push(Expr::Cast(result.clone(), Box::new(arguments.remove(0))));
                return Ok(());
            }
            if let ("op_Increment" | "op_Decrement", 1) = (&*method.name, arguments.len()) {
                let op = if &*method.name == "op_Increment" { BinaryOp::Add } else { BinaryOp::Subtract };
                let one = Expr::Cast(result.clone(), Box::new(Expr::int(1)));
                self.stack.push(Expr::Binary(op, Box::new(arguments.remove(0)), Box::new(one)));
                return Ok(());
            }
            self.push_result(Expr::Call(None, method.clone(), arguments), result);
            return Ok(());
        }
        if let Some(kind) = accessor(self.context.code, method) {
            return self.access(kind, None, method, arguments);
        }
        self.push_result(Expr::Call(None, method.clone(), arguments), result);
        Ok(())
    }

    fn new_object(&mut self, method: &Arc<MethodRef>) -> Result<()> {
        let mut arguments = self.arguments(method)?;
        if let Type::Matrix(element, _) = &method.owner {
            self.stack.push(Expr::NewArray((**element).clone(), arguments, None));
            return Ok(());
        }
        if let [_, Expr::Delegate(Type::FunctionPointer, ..)] = arguments.as_slice()
            && let Some(Expr::Delegate(_, _, function)) = arguments.pop()
        {
            let target = arguments.pop().filter(|_| !function.is_static).map(|target| {
                // The object of a structure is boxed.
                let is_base = target == Expr::This
                    && *function.owner.definition() != *self.context.owner.definition()
                    && function
                        .id
                        .is_some_and(|id| self.context.code.get(id.owner).methods[id.index as usize].flags & method_flags::VIRTUAL != 0);
                Box::new(if is_base { Expr::Base } else { target })
            });
            self.stack.push(Expr::Delegate(method.owner.clone(), target, function));
            return Ok(());
        }
        // `ReadOnlySpan<byte> x = new byte[] { … }` uses the data in the file.
        if let [Expr::AddressOf(data), size] = arguments.as_slice()
            && let (Expr::Field(None, field), Type::Generic(span)) = (&**data, &method.owner)
            && self.context.code.name_of(&field.owner).is_some_and(|n| n.1 == "<PrivateImplementationDetails>")
            && let Some(items) = self.read_items(field, &span.1[0], size.as_int().unwrap_or(0))
        {
            let array = Expr::NewArray(span.1[0].clone(), vec![size.clone()], Some(items));
            self.stack.push(Expr::Cast(method.owner.clone(), Box::new(array)));
            return Ok(());
        }
        // `int?` and other values with nothing are created implicitly.
        if self.context.code.is(&method.owner, "System", "Nullable`1") && arguments.len() == 1 {
            self.stack.push(Expr::Cast(method.owner.clone(), Box::new(arguments.remove(0))));
            return Ok(());
        }
        self.stack.push(Expr::New(method.clone(), arguments, Vec::new()));
        Ok(())
    }

    /// Adds the values from the data of a field to a new array.
    fn fill_array(&mut self, variable: VarId, field: &FieldRef) -> bool {
        let is_array = |s: &Stmt| {
            matches!(s, Stmt::Expr(Expr::Assign(None, target, value))
            if **target == Expr::Variable(variable) && matches!(**value, Expr::NewArray(_, _, None)))
        };
        let Some(place) = self.statements.iter().rposition(is_array) else { return false };
        let Stmt::Expr(Expr::Assign(_, _, value)) = &mut self.statements[place] else { return false };
        let Expr::NewArray(element, sizes, None) = &mut **value else { return false };
        // The items of several dimensions would have to be nested.
        let ([size], element) = (sizes.as_slice(), element.clone()) else { return false };
        let count = size.as_int().unwrap_or(0);
        let Some(values) = self.read_items(field, &element, count) else { return false };
        if let Stmt::Expr(Expr::Assign(_, _, value)) = &mut self.statements[place]
            && let Expr::NewArray(_, _, items) = &mut **value
        {
            *items = Some(values);
        }
        true
    }

    /// Reads values from the data of a field.
    fn read_items(&self, field: &FieldRef, element: &Type, count: i64) -> Option<Vec<Expr>> {
        let data = (self.data)(field)?;
        let enumeration = self.context.code.enum_type(element);
        let primitive = match (enumeration, element) {
            (Some(primitive), _) => primitive,
            (None, Type::Primitive(primitive)) => *primitive,
            _ => return None,
        };
        let mut reader = ripper_io::Reader::little(&data);
        (0..count)
            .map(|_| {
                let constant = crate::dotnet::read_constant(&mut reader, primitive).ok()?;
                Some(match enumeration {
                    Some(_) => Expr::Enum(element.clone(), constant.as_i64().unwrap_or(0)),
                    None => Expr::Constant(constant),
                })
            })
            .collect()
    }
}

/// A field, or the first element of a buffer with a fixed size
fn field_or_buffer(target: Option<Box<Expr>>, field: &Arc<FieldRef>) -> Expr {
    match target {
        Some(target) if &*field.name == "FixedElementField" => Expr::Element(target, vec![Expr::int(0)]),
        target => Expr::Field(target, field.clone()),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Accessor {
    Get,
    Set,
    Add,
    Remove,
}
