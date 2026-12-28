//! Makes the nodes of a method simpler: values which are used once are moved to where they are used, and conditions and choices
//! between two values become expressions.

use std::collections::{HashMap, HashSet};

use super::stack::{End, Graph, HandlerKind, Node, NodeId, is_pure, uses_variable};
use super::types::{Context, is_bool, lowest_bit, negate};
use crate::ast::*;
use crate::model::*;

/// How many items without a value a list of items can have in addition to as many as there are with one
const MAX_EMPTY_ITEMS: usize = 8;

/// How often variables are changed and read
#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub writes: u32,
    pub reads: u32,
    /// Something else can change the variable.
    pub has_address: bool,
}

pub fn is_variable(value: &Expr, variable: VarId) -> bool {
    *value == Expr::Variable(variable)
}

/// The variable and the value of `variable = value`
pub fn variable_assignment(statement: &Stmt) -> Option<(VarId, &Expr)> {
    match statement {
        Stmt::Expr(Expr::Assign(None, target, value)) => match **target {
            Expr::Variable(variable) => Some((variable, value)),
            _ => None,
        },
        _ => None,
    }
}

pub fn assignment(target: Expr, value: Expr) -> Stmt {
    Stmt::Expr(Expr::Assign(None, Box::new(target), Box::new(value)))
}

pub fn count_usages(value: &Expr, usages: &mut [Usage]) {
    match value {
        Expr::Variable(variable) => usages[*variable as usize].reads += 1,
        Expr::Assign(op, target, inner) => {
            if let Expr::Variable(variable) = **target {
                let usage = &mut usages[variable as usize];
                usage.writes += 1;
                usage.reads += u32::from(op.is_some());
            } else {
                count_usages(target, usages);
            }
            count_usages(inner, usages);
        }
        Expr::Increment(_, _, target) => {
            if let Expr::Variable(variable) = **target {
                usages[variable as usize].writes += 1;
            }
            count_usages(target, usages);
        }
        Expr::AddressOf(target) => {
            if let Expr::Variable(variable) = **target {
                usages[variable as usize].has_address = true;
            }
            count_usages(target, usages);
        }
        other => other.parts(&mut |part| count_usages(part, usages)),
    }
}

impl Graph {
    pub fn usages(&self, count: usize) -> Vec<Usage> {
        let mut usages = vec![Usage::default(); count];
        for node in &self.nodes {
            for statement in &node.statements {
                statement.expressions(&mut |value| count_usages(value, &mut usages));
            }
            if let Some(value) = node.end.expression() {
                count_usages(value, &mut usages);
            }
            if let End::Try(_, handlers) = &node.end {
                for handler in handlers {
                    if let HandlerKind::Catch(_, variable) | HandlerKind::Filter(_, variable) = handler.kind {
                        usages[variable as usize].writes += 1;
                    }
                }
            }
        }
        usages
    }

    pub fn expressions_mut(&mut self, action: &mut dyn FnMut(&mut Expr)) {
        for node in &mut self.nodes {
            for statement in &mut node.statements {
                statement.expressions_mut(&mut |value| action(value));
            }
            if let Some(value) = node.end.expression_mut() {
                action(value);
            }
        }
    }

    pub fn is_reachable(&self) -> Vec<bool> {
        let mut result = vec![false; self.nodes.len()];
        let mut open = vec![0];
        while let Some(index) = open.pop() {
            if !std::mem::replace(&mut result[index], true) {
                open.extend(self.nodes[index].end.targets());
            }
        }
        result
    }

    /// Clears nodes which cannot be reached, and counts the edges to all others. The start has one more.
    pub fn count_edges(&mut self) -> Vec<u32> {
        let is_reachable = self.is_reachable();
        let mut edges = vec![0; self.nodes.len()];
        edges[0] = 1;
        for (node, is_reachable) in self.nodes.iter_mut().zip(is_reachable) {
            if is_reachable {
                node.end.targets().into_iter().for_each(|t| edges[t] += 1);
            } else {
                node.statements.clear();
                node.end = End::Return(None);
            }
        }
        edges
    }

    /// Whether the first scope is in the second one or the same
    pub fn is_within(&self, mut scope: usize, around: usize) -> bool {
        while scope != around {
            if scope == 0 {
                return false;
            }
            scope = self.scopes[scope];
        }
        true
    }
}

/// What a value needs so that it can be moved
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Effect {
    /// Always the same
    None,
    /// Reads something which can change
    Reads,
    /// Changes something
    Writes,
}

fn effect(value: &Expr) -> Effect {
    if !is_pure(value) {
        return Effect::Writes;
    }
    let mut result = Effect::None;
    value.visit(&mut |part| {
        if matches!(part, Expr::Field(..) | Expr::Element(..) | Expr::Dereference(..) | Expr::Length(_)) {
            result = Effect::Reads;
        }
    });
    result
}

enum Place {
    /// The variable was not found yet. The effect is that of everything before.
    Before(Effect),
    Found(bool),
}

/// Whether a value can be calculated where a variable is used, instead of before the expression
fn can_move(into: &Expr, variable: VarId, value: &Expr) -> bool {
    let needed = effect(value);
    let mut variables = Vec::new();
    value.visit(&mut |part| {
        if let Expr::Variable(v) = part {
            variables.push(*v);
        }
    });
    matches!(search(into, variable, needed, &variables, Effect::None), Place::Found(true))
}

fn is_allowed(needed: Effect, before: Effect) -> bool {
    match needed {
        Effect::None => true,
        Effect::Reads => before != Effect::Writes,
        Effect::Writes => before == Effect::None,
    }
}

fn search(value: &Expr, variable: VarId, needed: Effect, variables: &[VarId], before: Effect) -> Place {
    if is_variable(value, variable) {
        return Place::Found(is_allowed(needed, before));
    }
    // Parts which are not always calculated
    let (first, rest): (&Expr, Vec<&Expr>) = match value {
        Expr::Binary(BinaryOp::AndAlso | BinaryOp::OrElse | BinaryOp::Coalesce, a, b) | Expr::NullConditional(a, b) => (a, vec![b]),
        Expr::Conditional(a, b, c) => (a, vec![b, c]),
        _ => {
            let mut state = Place::Before(before);
            let mut visit = |part: &Expr| {
                if let Place::Before(before) = state {
                    state = search(part, variable, needed, variables, before);
                }
            };
            match value {
                // The target is only read if it is a part of something else.
                Expr::Assign(op, target, inner) => {
                    match &**target {
                        Expr::Variable(v) if *v != variable => {}
                        Expr::Variable(_) => return Place::Found(op.is_some() && is_allowed(needed, before)),
                        other => other.parts(&mut visit),
                    }
                    visit(inner);
                }
                _ => value.parts(&mut visit),
            }
            let Place::Before(before) = state else { return state };
            let own = match value {
                Expr::Assign(_, target, _) | Expr::Increment(_, _, target) => match **target {
                    // Changing a variable only matters if the value uses it.
                    Expr::Variable(v) if !variables.contains(&v) => Effect::Reads,
                    Expr::Variable(_) => return Place::Before(Effect::Writes),
                    _ => Effect::Writes,
                },
                _ if !matches!(
                    value,
                    Expr::Call(..)
                        | Expr::Property(..)
                        | Expr::Invoke(..)
                        | Expr::New(..)
                        | Expr::NewArray(..)
                        | Expr::Await(..)
                        | Expr::Throw(_)
                        | Expr::StackAlloc(..)
                        | Expr::Unknown(..)
                        | Expr::Field(..)
                        | Expr::Element(..)
                        | Expr::Dereference(..)
                        | Expr::Length(_)
                ) =>
                {
                    Effect::None
                }
                Expr::Field(..) | Expr::Element(..) | Expr::Dereference(..) | Expr::Length(_) => Effect::Reads,
                _ => Effect::Writes,
            };
            return Place::Before(before.max(own));
        }
    };
    match search(first, variable, needed, variables, before) {
        Place::Before(mut before) => {
            for part in rest {
                match search(part, variable, needed, variables, before) {
                    Place::Before(after) => before = before.max(after),
                    // The value would only be calculated sometimes.
                    Place::Found(is_allowed) => return Place::Found(is_allowed && needed == Effect::None),
                }
            }
            Place::Before(before)
        }
        found => found,
    }
}

pub fn replace_variable(into: &mut Expr, variable: VarId, value: &Expr) {
    into.transform(&mut |part| {
        if is_variable(part, variable) {
            *part = value.clone();
        }
    });
}

/// `condition ? a : b`, or something shorter with the same meaning
pub fn conditional(context: &Context, condition: Expr, a: Expr, b: Expr) -> Expr {
    let join = |op, a: Expr, b: Expr| Expr::Binary(op, Box::new(a), Box::new(b));
    let number = |value: &Expr| match value {
        Expr::Constant(Constant::Bool(value)) => Some(*value),
        Expr::Constant(Constant::I32(value @ (0 | 1))) => Some(*value != 0),
        _ => None,
    };
    let is_bool_value = |value: &Expr| is_bool(&context.type_of(value));
    match (number(&a), number(&b)) {
        (Some(true), Some(false)) if is_bool_value(&a) || is_bool_value(&b) => return condition,
        (Some(false), Some(true)) if is_bool_value(&a) || is_bool_value(&b) => return negate(condition),
        (Some(true), None) if is_bool_value(&b) => return join(BinaryOp::OrElse, condition, b),
        (Some(false), None) if is_bool_value(&b) => return join(BinaryOp::AndAlso, negate(condition), b),
        (None, Some(true)) if is_bool_value(&a) => return join(BinaryOp::OrElse, negate(condition), a),
        (None, Some(false)) if is_bool_value(&a) => return join(BinaryOp::AndAlso, condition, a),
        _ => {}
    }
    if a == b && is_pure(&condition) {
        return a;
    }
    match null_check(context, &condition) {
        Some((value, true)) if *value == a => return join(BinaryOp::Coalesce, a, b),
        Some((value, false)) if *value == b => return join(BinaryOp::Coalesce, b, a),
        _ => {}
    }
    // `a != b ? x : y` is harder to read than `a == b ? y : x`, except for checks whether there is something.
    match condition {
        Expr::Unary(UnaryOp::Not, inner) => Expr::Conditional(inner, Box::new(b), Box::new(a)),
        condition => Expr::Conditional(Box::new(condition), Box::new(a), Box::new(b)),
    }
}

/// The object which is compared with nothing by a condition, and whether the condition is true if there is one. Unity has its own
/// comparison for its objects, which is something else.
pub fn null_check<'a>(context: &Context, condition: &'a Expr) -> Option<(&'a Expr, bool)> {
    let Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), a, b) = condition else { return None };
    if **b != Expr::NULL {
        return None;
    }
    let value = match &**a {
        Expr::Cast(Type::OBJECT, inner) => inner,
        other if context.is_unity_object(&context.type_of(other)) => return None,
        other => other,
    };
    Some((value, *op == BinaryOp::NotEqual))
}

/// Simplifies parts of an expression which became clearer after values were moved.
pub fn simplify_expression(context: &Context, value: &mut Expr) {
    let old = std::mem::replace(value, Expr::NULL);
    *value = match old {
        Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), a, b) => {
            if let (Expr::Constant(x), Expr::Constant(y)) = (&*a, &*b)
                && (x.as_i64().is_some() && y.as_i64().is_some() || x == &Constant::Null && y == &Constant::Null)
            {
                Expr::bool((x.as_i64() == y.as_i64()) == (op == BinaryOp::Equal))
            } else if let Expr::Binary(BinaryOp::And, number, mask) = &*a
                && (mask.as_int(), b.as_int()) == (Some(1), Some(0))
                && let Some(condition) = lowest_bit(number, &|part| is_bool(&context.type_of(part)))
            {
                if op == BinaryOp::NotEqual { condition } else { negate(condition) }
            } else if matches!(*a, Expr::Delegate(..) | Expr::New(..)) && *b == Expr::NULL {
                Expr::bool(op == BinaryOp::NotEqual)
            } else if b.as_int().is_some() && is_bool(&context.type_of(&a))
                || matches!((&*a, &*b), (Expr::As(..), Expr::Constant(Constant::Null)))
            {
                context.binary(op, false, *a, *b)
            } else {
                Expr::Binary(op, a, b)
            }
        }
        Expr::Binary(op @ (BinaryOp::Less | BinaryOp::LessOrEqual | BinaryOp::Greater | BinaryOp::GreaterOrEqual), a, b) => {
            match (&*a, &*b) {
                (Expr::Constant(x), Expr::Constant(y)) if x.as_i64().is_some() && y.as_i64().is_some() => {
                    let (x, y) = (x.as_i64(), y.as_i64());
                    Expr::bool(match op {
                        BinaryOp::Less => x < y,
                        BinaryOp::LessOrEqual => x <= y,
                        BinaryOp::Greater => x > y,
                        _ => x >= y,
                    })
                }
                _ => Expr::Binary(op, a, b),
            }
        }
        Expr::Binary(op @ (BinaryOp::AndAlso | BinaryOp::OrElse), a, b) => match (&*a, &*b) {
            (Expr::Constant(Constant::Bool(first)), _) => {
                if *first == (op == BinaryOp::AndAlso) {
                    *b
                } else {
                    Expr::bool(*first)
                }
            }
            // `null` has no type, so the first test is not needed.
            (Expr::Binary(compare, object, null), test)
                if op == BinaryOp::AndAlso && *compare == BinaryOp::NotEqual || op == BinaryOp::OrElse && *compare == BinaryOp::Equal =>
            {
                let test = match (op, test) {
                    (BinaryOp::OrElse, Expr::Unary(UnaryOp::Not, inner)) => inner,
                    (BinaryOp::AndAlso, test) => test,
                    _ => return *value = Expr::Binary(op, a, b),
                };
                let is_same = matches!(test, Expr::Is(tested, _, None) if tested == object && is_pure(object));
                if is_same && **null == Expr::NULL { *b } else { Expr::Binary(op, a, b) }
            }
            _ => Expr::Binary(op, a, b),
        },
        Expr::Unary(UnaryOp::Not, inner) => match *inner {
            Expr::Constant(Constant::Bool(_))
            | Expr::Unary(UnaryOp::Not, _)
            | Expr::Binary(BinaryOp::Equal | BinaryOp::NotEqual | BinaryOp::AndAlso | BinaryOp::OrElse, ..) => negate(*inner),
            // Whole numbers are always more or less than others, or the same.
            Expr::Binary(op @ (BinaryOp::Less | BinaryOp::LessOrEqual | BinaryOp::Greater | BinaryOp::GreaterOrEqual), a, b)
                if matches!(context.type_of(&a), Type::Primitive(p) if !matches!(p, Primitive::F32 | Primitive::F64))
                    && matches!(context.type_of(&b), Type::Primitive(p) if !matches!(p, Primitive::F32 | Primitive::F64)) =>
            {
                let op = match op {
                    BinaryOp::Less => BinaryOp::GreaterOrEqual,
                    BinaryOp::LessOrEqual => BinaryOp::Greater,
                    BinaryOp::Greater => BinaryOp::LessOrEqual,
                    _ => BinaryOp::Less,
                };
                Expr::Binary(op, a, b)
            }
            other => Expr::Unary(UnaryOp::Not, Box::new(other)),
        },
        Expr::Conditional(condition, a, b) => match *condition {
            // `x is T ? (T)x : null`
            Expr::Is(tested, of, None)
                if *b == Expr::NULL
                    && (tested == a || matches!(&*a, Expr::Cast(to, inner) if *to == of && *inner == tested))
                    && is_pure(&tested)
                    && context.is_reference_type(&of) =>
            {
                Expr::As(tested, of)
            }
            Expr::Constant(Constant::Bool(value)) => *if value { a } else { b },
            condition => conditional(context, condition, *a, *b),
        },
        Expr::Dereference(inner, of) => match *inner {
            Expr::AddressOf(inner) => *inner,
            other => Expr::Dereference(Box::new(other), of),
        },
        Expr::Cast(to, inner) if *inner == Expr::NULL && !context.code.is_value_type(&to) => {
            if to == Type::OBJECT {
                *inner
            } else {
                Expr::Cast(to, inner)
            }
        }
        Expr::Cast(to, inner) if to == context.type_of(&inner) => *inner,
        // `(Action)Delegate.Combine(a, b)` is `a + b`.
        Expr::Cast(to, inner) if is_delegate_change(context, &inner) => match *inner {
            Expr::Call(_, method, mut arguments) => {
                let op = if &*method.name == "Combine" { BinaryOp::Add } else { BinaryOp::Subtract };
                let b = arguments.pop().unwrap_or(Expr::NULL);
                let a = arguments.pop().unwrap_or(Expr::NULL);
                if context.type_of(&a) == to {
                    Expr::Binary(op, Box::new(a), Box::new(b))
                } else {
                    Expr::Cast(to, Box::new(Expr::Call(None, method, vec![a, b])))
                }
            }
            other => Expr::Cast(to, Box::new(other)),
        },
        Expr::Cast(Type::Primitive(to), inner) if matches!(&*inner, Expr::Constant(c) if c.as_i64().is_some()) => {
            context.convert(*inner, to, false)
        }
        Expr::Binary(op @ (BinaryOp::Add | BinaryOp::Subtract), a, b) => match (&*a, &*b) {
            (Expr::Constant(Constant::I32(x)), Expr::Constant(Constant::I32(y))) => {
                Expr::int(if op == BinaryOp::Add { x.wrapping_add(*y) } else { x.wrapping_sub(*y) })
            }
            _ => Expr::Binary(op, a, b),
        },
        other => other,
    };
}

fn is_delegate_change(context: &Context, value: &Expr) -> bool {
    matches!(value, Expr::Call(None, method, arguments)
        if matches!(&*method.name, "Combine" | "Remove") && arguments.len() == 2 && context.code.is(&method.owner, "System", "Delegate"))
}

pub struct Simplifier<'a, 'b> {
    pub context: &'b mut Context<'a>,
    pub graph: &'b mut Graph,
    pub usages: Vec<Usage>,
}

/// Fields in which the compiler keeps delegates, so that they are only created once
fn is_delegate_cache(field: &FieldRef) -> bool {
    // Arrays for spans are kept in fields which are named after their data.
    let is_array = field.name.is_ascii() && field.name.len() > 64 && field.name[60..].contains("_A");
    field.is_static
        && (is_array
            || field.name.starts_with("<>9__")
            || field.name.starts_with("<>f__am$cache")
            || field.name.starts_with("<>f__mg$cache"))
}

/// The delegates are created whenever they are needed, like in the original code.
pub fn remove_delegate_caches(graph: &mut Graph) {
    // The value of the field is kept in a variable for a moment.
    for node in &mut graph.nodes {
        let mut index = 0;
        while index < node.statements.len() {
            let copy = match variable_assignment(&node.statements[index]) {
                Some((variable, Expr::Field(None, field))) if is_delegate_cache(field) => variable,
                _ => {
                    index += 1;
                    continue;
                }
            };
            node.statements.remove(index);
            let mut clear = |value: &mut Expr| replace_variable(value, copy, &Expr::NULL);
            node.statements[index..].iter_mut().for_each(|s| s.expressions_mut(&mut clear));
            if let Some(value) = node.end.expression_mut() {
                clear(value);
            }
        }
    }
    for node in &mut graph.nodes {
        node.statements.retain(|statement| match statement {
            Stmt::Expr(Expr::Assign(None, target, value)) => {
                !(matches!(&**target, Expr::Field(None, field) if is_delegate_cache(field)) && matches!(**value, Expr::Variable(_)))
            }
            _ => true,
        });
    }
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| match part {
            Expr::Field(None, field) if is_delegate_cache(field) => *part = Expr::NULL,
            Expr::Assign(None, target, value) if matches!(**target, Expr::Constant(Constant::Null)) => {
                *part = std::mem::replace(value, Expr::NULL);
            }
            _ => {}
        });
    });
}

impl Simplifier<'_, '_> {
    pub fn run(&mut self) {
        for _ in 0..200 {
            self.usages = self.graph.usages(self.context.variables.len());
            let mut has_changed = self.propagate_constants();
            for index in 0..self.graph.nodes.len() {
                let mut node = std::mem::replace(
                    &mut self.graph.nodes[index],
                    Node { statements: Vec::new(), end: End::Return(None), offset: 0, scope: 0 },
                );
                has_changed |= self.simplify_node(&mut node);
                self.graph.nodes[index] = node;
            }
            has_changed |= self.simplify_edges();
            if !has_changed {
                break;
            }
        }
        self.separate_items();
        // Dead nodes
        self.graph.count_edges();
    }

    /// Sets the items of a new array one by one if code which comes later does that with the rest of them.
    fn separate_items(&mut self) {
        let mut later: HashMap<VarId, usize> = HashMap::new();
        for statement in self.graph.nodes.iter().flat_map(|n| &n.statements) {
            if let Stmt::Expr(Expr::Assign(None, target, _)) = statement
                && let Expr::Element(array, place) = &**target
                && let (Expr::Variable(variable), [place]) = (&**array, place.as_slice())
                && let Some(place) = place.as_int().and_then(|p| usize::try_from(p).ok())
            {
                later.entry(*variable).and_modify(|first| *first = place.min(*first)).or_insert(place);
            }
        }
        if later.is_empty() {
            return;
        }
        for node in &mut self.graph.nodes {
            for index in (0..node.statements.len()).rev() {
                let Some((variable, Expr::NewArray(element, sizes, Some(items)))) = variable_assignment(&node.statements[index]) else {
                    continue;
                };
                let empty = empty_item(self.context, element);
                let is_open = |first: &usize| *first < items.len() && items[*first..].iter().all(|i| *i == empty);
                if !later.get(&variable).is_some_and(is_open) {
                    continue;
                }
                let array = assignment(Expr::Variable(variable), Expr::NewArray(element.clone(), sizes.clone(), None));
                let known = items.iter().enumerate().filter(|(_, item)| **item != empty);
                let set = |(place, item): (usize, &Expr)| {
                    assignment(Expr::Element(Box::new(Expr::Variable(variable)), vec![Expr::int(place as i32)]), item.clone())
                };
                let separate: Vec<Stmt> = std::iter::once(array).chain(known.map(set)).collect();
                node.statements.splice(index..=index, separate);
            }
        }
    }

    fn is_temporary(&self, variable: VarId) -> bool {
        self.context.variables[variable as usize].is_temporary
    }

    /// Whether a variable only gets one value
    fn is_single(&self, variable: VarId) -> bool {
        let usage = self.usages[variable as usize];
        usage.writes == 1 && !usage.has_address
    }

    /// Uses values which never change instead of the variables which have them.
    fn propagate_constants(&mut self) -> bool {
        let mut values: HashMap<VarId, Expr> = HashMap::new();
        let variables = &self.context.variables;
        let is_temporary = |v: VarId| variables[v as usize].is_temporary;
        for node in &mut self.graph.nodes {
            node.statements.retain(|statement| {
                let Some((variable, value)) = variable_assignment(statement) else { return true };
                let usage = self.usages[variable as usize];
                // Methods which were taken apart have copies of the own object.
                let is_own = *value == Expr::This && !self.context.code.is_value_type(&self.context.owner);
                if !is_temporary(variable) && !is_own || usage.writes != 1 || usage.has_address {
                    return true;
                }
                let is_constant = match value {
                    Expr::Constant(_) | Expr::Enum(..) | Expr::This | Expr::TypeOf(_) => true,
                    // Parameters and other variables which are never changed
                    Expr::Variable(other) => {
                        let other_usage = self.usages[*other as usize];
                        *other != variable && other_usage.writes == 0 && !other_usage.has_address
                            || is_temporary(*other) && other_usage.writes == 1 && !other_usage.has_address && *other != variable
                    }
                    _ => false,
                };
                if is_constant {
                    values.insert(variable, value.clone());
                }
                !is_constant
            });
        }
        if values.is_empty() {
            return false;
        }
        // Values can be other variables of the list.
        let resolve = |mut value: Expr| {
            for _ in 0..100 {
                match &value {
                    Expr::Variable(variable) if values.contains_key(variable) => value = values[variable].clone(),
                    _ => break,
                }
            }
            value
        };
        let context = &self.context;
        self.graph.expressions_mut(&mut |value| {
            value.transform(&mut |part| {
                if let Expr::Variable(variable) = part
                    && values.contains_key(variable)
                {
                    let of = context.variable_type(*variable);
                    *part = context.coerce(resolve(part.clone()), &of);
                }
            });
        });
        self.usages = self.graph.usages(self.context.variables.len());
        true
    }

    fn simplify_node(&mut self, node: &mut Node) -> bool {
        let mut has_changed = false;
        let mut index = node.statements.len();
        while index > 0 {
            index -= 1;
            if index >= node.statements.len() {
                continue;
            }
            {
                let context = &self.context;
                let mut before = Vec::new();
                node.statements[index].expressions_mut(&mut |value| {
                    value.transform(&mut |part| {
                        simplify_expression(context, part);
                        self::sugar(context, part);
                    });
                    before.push(());
                });
            }
            self.fix_assignment(&mut node.statements[index]);
            if self.combine(&mut node.statements, index) {
                has_changed = true;
                // The new statement can be combined with the next one, too.
                index += 1;
                continue;
            }
            if self.move_value(node, index) {
                has_changed = true;
                continue;
            }
        }
        let context = &self.context;
        if let Some(value) = node.end.expression_mut() {
            value.transform(&mut |part| {
                simplify_expression(context, part);
                self::sugar(context, part);
            });
        }
        if let End::Branch(condition, a, b) = &mut node.end {
            if let Expr::Constant(Constant::Bool(value)) = condition {
                node.end = End::Jump(if *value { *a } else { *b });
                has_changed = true;
            } else if a == b {
                let condition = std::mem::replace(condition, Expr::NULL);
                node.end = End::Jump(*a);
                if !is_pure(&condition) {
                    node.statements.push(Stmt::Expr(condition));
                }
                has_changed = true;
            }
        }
        has_changed
    }

    /// Converts a value to the type of the variable, which can have been found out later.
    fn fix_assignment(&self, statement: &mut Stmt) {
        let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { return };
        let Expr::Variable(variable) = **target else { return };
        let to = self.context.variable_type(variable);
        if matches!(**value, Expr::Constant(_) | Expr::Conditional(..)) && self.context.type_of(value) != to {
            let old = std::mem::replace(&mut **value, Expr::NULL);
            **value = self.context.coerce(old, &to);
        }
    }

    /// Moves the value of a variable to the only place where it is used.
    fn move_value(&mut self, node: &mut Node, index: usize) -> bool {
        let Some((variable, value)) = variable_assignment(&node.statements[index]) else { return false };
        let usage = self.usages[variable as usize];
        if !self.is_single(variable) {
            return false;
        }
        let is_temporary = self.is_temporary(variable);
        // Fields of taken apart methods are cleared so that the memory can be used again.
        let is_cleared = matches!(value, Expr::Constant(Constant::Null) | Expr::Default(_));
        if usage.reads == 0 && (is_temporary || is_cleared) {
            let Stmt::Expr(Expr::Assign(_, _, value)) = node.statements.remove(index) else { return false };
            self.usages[variable as usize].writes = 0;
            if !is_pure(&value) {
                node.statements.insert(index, Stmt::Expr(*value));
            } else {
                let mut old = vec![Usage::default(); self.usages.len()];
                count_usages(&value, &mut old);
                self.usages.iter_mut().zip(old).for_each(|(u, o)| u.reads -= o.reads);
            }
            return true;
        }
        if usage.reads != 1 {
            return false;
        }
        let value = value.clone();
        if !is_temporary {
            // Conditions which are kept in a variable before they are used
            let is_receiver = match node.statements.get(index + 1) {
                Some(Stmt::Expr(next)) => is_copied_object(self.context, next, variable, &value),
                Some(_) => false,
                None => node.end.expression().is_some_and(|e| is_copied_object(self.context, e, variable, &value)),
            };
            let is_end = index + 1 == node.statements.len();
            let is_condition = matches!(node.end, End::Branch(..)) && is_bool(&self.context.variable_type(variable));
            if !is_receiver && (!is_end || !(is_condition || matches!(node.end, End::Switch(..) | End::Return(_)))) {
                return false;
            }
        }
        let mut place = index + 1;
        while let Some(statement) = node.statements.get_mut(place) {
            let mut is_used = false;
            statement.expressions(&mut |e| is_used |= uses_variable(e, variable));
            if is_used {
                let Stmt::Expr(into) = statement else { return false };
                if !can_move(into, variable, &value) {
                    return false;
                }
                replace_variable(into, variable, &value);
                node.statements.remove(index);
                self.usages[variable as usize] = Usage::default();
                return true;
            }
            // Statements which only calculate something else can stay before it.
            let can_skip =
                is_pure(&value) && variable_assignment(statement).is_some_and(|(other, v)| is_pure(v) && !uses_variable(&value, other));
            if !can_skip {
                return false;
            }
            place += 1;
        }
        let Some(into) = node.end.expression_mut().filter(|e| uses_variable(e, variable)) else { return false };
        if !can_move(into, variable, &value) {
            return false;
        }
        replace_variable(into, variable, &value);
        node.statements.remove(index);
        self.usages[variable as usize] = Usage::default();
        true
    }

    /// Combines a statement with the next one.
    fn combine(&mut self, statements: &mut Block, index: usize) -> bool {
        if let Some(changed) = compound(self.context, &statements[index]) {
            let mut difference = vec![Usage::default(); self.usages.len()];
            let Stmt::Expr(old) = std::mem::replace(&mut statements[index], Stmt::Expr(changed)) else { return false };
            count_usages(&old, &mut difference);
            self.usages.iter_mut().zip(&difference).for_each(|(u, o)| {
                u.reads -= o.reads;
                u.writes -= o.writes;
            });
            if let Stmt::Expr(new) = &statements[index] {
                count_usages(new, &mut self.usages);
            }
            return true;
        }
        let Some((variable, value)) = variable_assignment(&statements[index]) else { return false };
        // The next statement writes another value.
        if let Some((next, new)) = statements.get(index + 1).and_then(variable_assignment)
            && next == variable
            && is_pure(value)
            && !uses_variable(new, variable)
        {
            let mut old = vec![Usage::default(); self.usages.len()];
            count_usages(value, &mut old);
            self.usages.iter_mut().zip(old).for_each(|(u, o)| u.reads -= o.reads);
            self.usages[variable as usize].writes -= 1;
            statements.remove(index);
            return true;
        }
        if !self.is_temporary(variable) || !self.is_single(variable) || index + 1 >= statements.len() {
            return false;
        }
        let reads = self.usages[variable as usize].reads;
        // `t = x; x = t + 1;` is `t = x++;`
        if let Stmt::Expr(Expr::Assign(None, target, next)) = &statements[index + 1]
            && is_same_place(self.context, target, value)
            && let Some(is_minus) = step(next, variable)
            && reads >= 2
        {
            let increment = Expr::Increment(false, is_minus, target.clone());
            statements[index] = assignment(Expr::Variable(variable), increment);
            statements.remove(index + 1);
            self.usages = self.usages_after(variable, -1);
            return true;
        }
        // `t = value; x = t;` is `t = x = value;`
        if let Stmt::Expr(Expr::Assign(None, target, next)) = &statements[index + 1]
            && is_variable(next, variable)
            && reads == 2
            && !uses_variable(target, variable)
            && !matches!(**target, Expr::Variable(v) if uses_variable(value, v) && !matches!(value, Expr::Binary(..)))
            && !matches!(value, Expr::New(..) | Expr::NewArray(..) | Expr::Delegate(..))
            && self.is_used_after(statements, index + 2, variable)
            && is_pure(target)
        {
            let nested = Expr::Assign(None, target.clone(), Box::new(value.clone()));
            let nested = compound(self.context, &Stmt::Expr(nested.clone())).unwrap_or(nested);
            statements[index] = assignment(Expr::Variable(variable), nested);
            statements.remove(index + 1);
            self.usages = self.usages_after(variable, -1);
            return true;
        }
        self.initialize(statements, index, variable)
    }

    fn is_used_after(&self, statements: &Block, from: usize, variable: VarId) -> bool {
        match statements.get(from) {
            None => true,
            Some(statement) => {
                let mut result = false;
                statement.expressions(&mut |e| result |= uses_variable(e, variable));
                result
            }
        }
    }

    fn usages_after(&self, variable: VarId, reads: i32) -> Vec<Usage> {
        let mut usages = self.usages.clone();
        let usage = &mut usages[variable as usize];
        usage.reads = usage.reads.saturating_add_signed(reads);
        usages
    }

    /// Adds the next statement to a new object or array if it sets a part of it.
    fn initialize(&mut self, statements: &mut Block, index: usize, variable: VarId) -> bool {
        let reads = self.usages[variable as usize].reads;
        if reads < 2 {
            return false;
        }
        let is_object = |e: &Expr| is_variable(e, variable);
        let Stmt::Expr(next) = &statements[index + 1] else { return false };
        let is_enumerable = |context: &Context, of: &Type| {
            context.code.definition(of).is_some_and(|id| {
                let interfaces = |id| {
                    context.code.get(id).interfaces.iter().any(|i| context.code.name_of(i).is_some_and(|n| n.1.starts_with("IEnumerable")))
                };
                let mut current = Some(id);
                for _ in 0..20 {
                    let Some(id) = current else { return false };
                    if interfaces(id) {
                        return true;
                    }
                    current = context.code.get(id).parent.as_ref().and_then(|p| context.code.definition(p));
                }
                false
            })
        };
        let Some((_, value)) = variable_assignment(&statements[index]) else { return false };
        let initializer = match (value, next) {
            (Expr::New(method, ..), _) if super::closures::is_closure(self.context.code, &method.owner) => None,
            (Expr::New(method, _, others), _) => {
                let has_elements = others.iter().any(|i| matches!(i, Initializer::Element(_)));
                let has_members = others.iter().any(|i| !matches!(i, Initializer::Element(_)));
                match next {
                    Expr::Assign(None, target, new) if !uses_variable(new, variable) && !has_elements => match &**target {
                        Expr::Field(Some(object), field) if is_object(object) => {
                            Some(Initializer::Member(field.name.clone(), (**new).clone()))
                        }
                        Expr::Property(Some(object), setter, arguments) if is_object(object) => {
                            if arguments.is_empty() {
                                let name = setter.name.split_once('_').map_or(&*setter.name, |(_, name)| name);
                                Some(Initializer::Member(name.into(), (**new).clone()))
                            } else if !arguments.iter().any(|a| uses_variable(a, variable)) {
                                Some(Initializer::Index(arguments.clone(), (**new).clone()))
                            } else {
                                None
                            }
                        }
                        _ => None,
                    },
                    Expr::Call(Some(object), add, arguments)
                        if is_object(object)
                            && &*add.name == "Add"
                            && !has_members
                            && !arguments.is_empty()
                            && add.result == Type::VOID
                            && !arguments.iter().any(|a| uses_variable(a, variable))
                            && is_enumerable(self.context, &method.owner) =>
                    {
                        Some(Initializer::Element(arguments.clone()))
                    }
                    _ => None,
                }
            }
            (Expr::NewArray(element, sizes, items), Expr::Assign(None, target, new)) => {
                let Expr::Element(array, place) = &**target else { return false };
                let ([size], [place]) = (sizes.as_slice(), place.as_slice()) else { return false };
                let (Some(size), Some(place)) = (size.as_int(), place.as_int()) else { return false };
                if !is_object(array) || uses_variable(new, variable) {
                    return false;
                }
                let sets_item = |s: &&Stmt| {
                    matches!(s, Stmt::Expr(Expr::Assign(None, target, _))
                        if matches!(&**target, Expr::Element(array, place) if is_object(array) && matches!(&place[..], [p] if p.as_int().is_some())))
                };
                let following = statements[index + 1..].iter().filter(sets_item).count();
                let empty = empty_item(self.context, element);
                let Some(items) = with_item(items.as_deref().unwrap_or_default(), size, place, new, &empty, following) else {
                    return false;
                };
                let array = Expr::NewArray(element.clone(), sizes.clone(), Some(items));
                statements[index] = assignment(Expr::Variable(variable), array);
                statements.remove(index + 1);
                self.usages = self.usages_after(variable, -1);
                return true;
            }
            _ => None,
        };
        let Some(initializer) = initializer else { return false };
        // Each member can only be set once.
        if let (Initializer::Member(name, _), Expr::New(_, _, others)) = (&initializer, value)
            && others.iter().any(|i| matches!(i, Initializer::Member(other, _) if other == name))
        {
            return false;
        }
        let Stmt::Expr(Expr::Assign(_, _, value)) = &mut statements[index] else { return false };
        let Expr::New(_, _, initializers) = &mut **value else { return false };
        initializers.push(initializer);
        statements.remove(index + 1);
        self.usages = self.usages_after(variable, -1);
        true
    }

    /// Joins nodes. Returns whether something was changed.
    fn simplify_edges(&mut self) -> bool {
        let mut has_changed = false;
        let mut edges = self.graph.count_edges();
        // Nodes which only jump somewhere else
        let count = self.graph.nodes.len();
        for index in 0..count {
            let scope = self.graph.nodes[index].scope;
            let is_try = matches!(self.graph.nodes[index].end, End::Try(..));
            let mut targets = self.graph.nodes[index].end.targets();
            for target in &mut targets {
                let mut seen = HashSet::new();
                while let End::Jump(next) = self.graph.nodes[*target].end
                    && self.graph.nodes[*target].statements.is_empty()
                    && next != *target
                    && seen.insert(*target)
                {
                    let (from, to) = (self.graph.nodes[*target].scope, self.graph.nodes[next].scope);
                    // The start of a protected part has to stay in it.
                    if is_try && from != to || !is_try && !self.graph.is_within(scope, to) {
                        break;
                    }
                    *target = next;
                }
            }
            let mut index_of = 0;
            for target in self.graph.nodes[index].end.targets_mut() {
                has_changed |= *target != targets[index_of];
                *target = targets[index_of];
                index_of += 1;
            }
        }
        if has_changed {
            edges = self.graph.count_edges();
        }
        for index in 0..count {
            loop {
                let is_changed = edges[index] > 0
                    && (self.join(index, &mut edges) || self.join_condition(index, &mut edges) || self.choose(index, &mut edges));
                if !is_changed {
                    break;
                }
                has_changed = true;
            }
        }
        has_changed
    }

    /// Adds the next node to a node if it cannot be reached from anywhere else.
    fn join(&mut self, index: NodeId, edges: &mut [u32]) -> bool {
        let nodes = &mut self.graph.nodes;
        let End::Jump(next) = nodes[index].end else { return false };
        if next == index || next == 0 || edges[next] != 1 || nodes[next].scope != nodes[index].scope {
            return false;
        }
        let empty = Node { statements: Vec::new(), end: End::Return(None), offset: nodes[next].offset, scope: nodes[next].scope };
        let next_node = std::mem::replace(&mut nodes[next], empty);
        edges[next] = 0;
        nodes[index].statements.extend(next_node.statements);
        nodes[index].end = next_node.end;
        true
    }

    /// Joins two conditions which lead to the same node.
    fn join_condition(&mut self, index: NodeId, edges: &mut [u32]) -> bool {
        let nodes = &self.graph.nodes;
        let End::Branch(_, yes, no) = nodes[index].end else { return false };
        let is_simple =
            |n: NodeId| n != index && n != 0 && edges[n] == 1 && nodes[n].statements.is_empty() && nodes[n].scope == nodes[index].scope;
        let join = |op, a: Expr, b: Expr| Expr::Binary(op, Box::new(a), Box::new(b));
        let condition = nodes[index].end.expression().cloned().unwrap_or(Expr::NULL);
        let (inner, end) = if is_simple(no)
            && let End::Branch(other, a, b) = &nodes[no].end
            && (*a == yes || *b == yes)
        {
            let (other, b) = if *a == yes { (other.clone(), *b) } else { (negate(other.clone()), *a) };
            (no, End::Branch(join(BinaryOp::OrElse, condition, other), yes, b))
        } else if is_simple(yes)
            && let End::Branch(other, a, b) = &nodes[yes].end
            && (*a == no || *b == no)
        {
            let (other, a) = if *b == no { (other.clone(), *a) } else { (negate(other.clone()), *b) };
            (yes, End::Branch(join(BinaryOp::AndAlso, condition, other), a, no))
        } else if is_simple(yes)
            && is_simple(no)
            && let (End::Branch(first, a, b), End::Branch(second, c, d)) = (&nodes[yes].end, &nodes[no].end)
            && a == c
            && b == d
        {
            edges[no] = 0;
            edges[*a] -= 1;
            edges[*b] -= 1;
            (yes, End::Branch(conditional(self.context, condition, first.clone(), second.clone()), *a, *b))
        } else {
            return false;
        };
        let shared = if inner == no { yes } else { no };
        if edges[shared] > 0 {
            edges[shared] -= 1;
        }
        edges[inner] = 0;
        self.graph.nodes[index].end = end;
        self.graph.nodes[inner].end = End::Return(None);
        true
    }

    /// Turns two nodes which give a variable different values into an expression.
    fn choose(&mut self, index: NodeId, edges: &mut [u32]) -> bool {
        let End::Branch(_, yes, no) = self.graph.nodes[index].end else { return false };
        let scope = self.graph.nodes[index].scope;
        let single = |n: NodeId| -> Option<(&Block, NodeId)> {
            let node = &self.graph.nodes[n];
            match node.end {
                End::Jump(next) if n != index && n != 0 && edges[n] == 1 && node.scope == scope => Some((&node.statements, next)),
                _ => None,
            }
        };
        let condition = self.graph.nodes[index].end.expression().cloned().unwrap_or(Expr::NULL);
        let is_unused_in_condition = |statement: &Stmt| variable_assignment(statement).is_some_and(|(v, _)| !uses_variable(&condition, v));
        if let (Some((a, first)), Some((b, second))) = (single(yes), single(no))
            && first == second
        {
            // Values which are the same on both sides
            if let (Some(x), Some(y)) = (a.first(), b.first())
                && x == y
                && variable_assignment(x).is_some_and(|(v, e)| self.is_temporary(v) && effect(e) == Effect::None)
                && is_unused_in_condition(x)
            {
                let statement = x.clone();
                self.graph.nodes[yes].statements.remove(0);
                self.graph.nodes[no].statements.remove(0);
                self.graph.nodes[index].statements.push(statement);
                return true;
            }
            let ([x], [y]) = (a.as_slice(), b.as_slice()) else { return false };
            let (Some((variable, x)), Some((other, y))) = (variable_assignment(x), variable_assignment(y)) else { return false };
            if variable != other || !self.is_temporary(variable) {
                return false;
            }
            let of = self.context.variable_type(variable);
            let (x, y) = (self.context.coerce(x.clone(), &of), self.context.coerce(y.clone(), &of));
            let value = conditional(self.context, condition, x, y);
            self.finish_choice(index, variable, value, first);
            edges[yes] = 0;
            edges[no] = 0;
            edges[first] -= 1;
            return true;
        }
        // The variable already has the value for one of both sides.
        for (side, other, is_yes) in [(yes, no, true), (no, yes, false)] {
            let Some((statements, next)) = single(side) else { continue };
            if next != other || !self.is_mergeable(index, other) {
                continue;
            }
            let [only] = statements.as_slice() else { continue };
            let Some((variable, value)) = variable_assignment(only) else { continue };
            let Some(last) = self.graph.nodes[index].statements.last() else { continue };
            let Some((before, old)) = variable_assignment(last) else { continue };
            if before != variable || !self.is_temporary(variable) || uses_variable(&condition, variable) || uses_variable(value, variable) {
                continue;
            }
            if effect(old) == Effect::Writes || effect(old) == Effect::Reads && !is_pure(&condition) {
                continue;
            }
            let of = self.context.variable_type(variable);
            let (value, old) = (self.context.coerce(value.clone(), &of), self.context.coerce(old.clone(), &of));
            let value =
                if is_yes { conditional(self.context, condition, value, old) } else { conditional(self.context, condition, old, value) };
            self.graph.nodes[index].statements.pop();
            self.finish_choice(index, variable, value, next);
            edges[side] = 0;
            edges[next] -= 1;
            return true;
        }
        false
    }

    fn is_mergeable(&self, index: NodeId, next: NodeId) -> bool {
        self.graph.is_within(self.graph.nodes[index].scope, self.graph.nodes[next].scope)
    }

    fn finish_choice(&mut self, index: NodeId, variable: VarId, value: Expr, next: NodeId) {
        let node = &mut self.graph.nodes[index];
        node.statements.push(assignment(Expr::Variable(variable), value));
        node.end = End::Jump(next);
    }
}

/// Whether both expressions mean the same variable, field, property or element, and it can be calculated once instead of twice
pub fn is_same_place(context: &Context, target: &Expr, value: &Expr) -> bool {
    match (target, value) {
        (Expr::Property(a, setter, x), Expr::Property(b, getter, y)) => {
            let name = |m: &MethodRef| m.name.split_once('_').map_or(m.name.to_string(), |(_, n)| n.to_owned());
            let is_simple = a.iter().map(|a| &**a).chain(x).all(is_pure);
            is_simple && a == b && x == y && name(setter) == name(getter)
        }
        (Expr::Variable(_) | Expr::Field(..) | Expr::Element(..) | Expr::Dereference(..), _) => {
            let _ = context;
            target == value && is_pure(target)
        }
        _ => false,
    }
}

/// Whether a value is one more or less than a variable
fn step(value: &Expr, variable: VarId) -> Option<bool> {
    let value = match value {
        Expr::Cast(Type::Primitive(_), inner) => inner,
        other => other,
    };
    let Expr::Binary(op @ (BinaryOp::Add | BinaryOp::Subtract), a, b) = value else { return None };
    let is_one = b.as_int() == Some(1) || matches!(**b, Expr::Constant(Constant::F32(1.0) | Constant::F64(1.0)));
    (is_variable(a, variable) && is_one).then_some(*op == BinaryOp::Subtract)
}

/// `x = x + y` as `x += y`
pub fn compound(context: &Context, statement: &Stmt) -> Option<Expr> {
    let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { return None };
    let to = context.type_of(target);
    let value = match &**value {
        // The result is made as small as the target anyway.
        Expr::Cast(cast, inner) if *cast == to => inner,
        _ => value,
    };
    let Expr::Binary(op, a, b) = &**value else { return None };
    let is_possible = !matches!(op, BinaryOp::AndAlso | BinaryOp::OrElse) && !super::types::is_comparison(*op);
    let a = match &**a {
        Expr::Cast(_, inner) if context.code.enum_type(&to).is_some() => inner,
        _ => a,
    };
    if !is_possible || !is_same_place(context, target, a) {
        return None;
    }
    use BinaryOp::*;
    if context.code.enum_type(&to).is_some() && !matches!(op, Add | Subtract | And | Or | Xor) {
        return None;
    }
    // Only variables, fields and elements of delegates and events can be used here.
    if matches!(op, BinaryOp::Coalesce) {
        return None;
    }
    let is_number = matches!(to, Type::Primitive(p) if !matches!(p, Primitive::Bool | Primitive::String | Primitive::Object));
    if is_number && b.as_int() == Some(1) && matches!(op, BinaryOp::Add | BinaryOp::Subtract) {
        return Some(Expr::Increment(false, *op == BinaryOp::Subtract, target.clone()));
    }
    Some(Expr::Assign(Some(*op), target.clone(), b.clone()))
}

/// What the items of a new array are
fn empty_item(context: &Context, element: &Type) -> Expr {
    let empty = context.coerce(Expr::NULL, element);
    if empty == Expr::NULL { empty } else { context.coerce(Expr::int(0), element) }
}

/// The items of a new array after one more is set, if they are still calculated in the same order. There is always one for each place,
/// because the number of items is the only thing which tells the size of the array.
fn with_item(items: &[Expr], size: i64, place: i64, value: &Expr, empty: &Expr, following: usize) -> Option<Vec<Expr>> {
    let (size, place) = (usize::try_from(size).ok()?, usize::try_from(place).ok()?);
    if place >= size || items.iter().skip(place).any(|i| i != empty) {
        return None;
    }
    // Compilers leave values out which are zero. An array which is mostly empty was not made with a list of its items.
    let known = items.iter().filter(|i| *i != empty).count() + following;
    if size > 2 * known + MAX_EMPTY_ITEMS {
        return None;
    }
    let mut items = items.to_vec();
    items.resize(size, empty.clone());
    items[place] = value.clone();
    Some(items)
}

/// Shorter forms of expressions
fn sugar(context: &Context, value: &mut Expr) {
    match value {
        // `string.Concat(new[] { a, b, c })`
        Expr::Call(None, method, arguments) if &*method.name == "Concat" && method.owner == Type::STRING && arguments.len() == 1 => {
            let Expr::NewArray(_, _, Some(items)) = &mut arguments[0] else { return };
            if items.is_empty() || items.len() > 200 {
                return;
            }
            let mut parts = std::mem::take(items).into_iter();
            let mut result = parts.next().unwrap_or(Expr::NULL);
            let is_text = |e: &Expr| context.type_of(e) == Type::STRING;
            let rest: Vec<Expr> = parts.collect();
            if !is_text(&result) && !rest.first().is_some_and(is_text) {
                result = Expr::Binary(BinaryOp::Add, Box::new(Expr::Constant(Constant::String(String::new()))), Box::new(result));
            }
            for part in rest {
                result = Expr::Binary(BinaryOp::Add, Box::new(result), Box::new(part));
            }
            *value = result;
        }
        // `a != null ? a.b : null`
        Expr::Conditional(condition, a, b) => {
            let Some((object, is_there)) = null_check(context, condition) else { return };
            let (full, empty) = if is_there { (&**a, &**b) } else { (&**b, &**a) };
            if *empty != Expr::NULL && !matches!(empty, Expr::Default(of) if context.code.is(of, "System", "Nullable`1")) {
                return;
            }
            let full = match full {
                Expr::Cast(of, inner) if context.code.is(of, "System", "Nullable`1") => inner,
                other => other,
            };
            if !matches!(object, Expr::Variable(_)) {
                return;
            }
            if let Some(rest) = null_conditional(object, full) {
                *value = Expr::NullConditional(Box::new(object.clone()), Box::new(rest));
            }
        }
        _ => {}
    }
}

/// Whether a variable only exists because the compiler needs a place for a structure whose member is used.
fn is_copied_object(context: &Context, into: &Expr, variable: VarId, value: &Expr) -> bool {
    if matches!(value, Expr::Call(_, method, _) if &*method.name == "GetAwaiter") {
        return false;
    }
    if !matches!(value, Expr::Call(..) | Expr::Property(..)) || !context.code.is_value_type(&context.variable_type(variable)) {
        return false;
    }
    let mut result = false;
    into.visit(&mut |part| {
        if let Expr::Call(Some(target), ..) | Expr::Property(Some(target), ..) | Expr::Field(Some(target), _) = part {
            result |= is_variable(target, variable);
        }
    });
    let mut is_changed = false;
    into.visit(&mut |part| {
        if let Expr::Assign(_, target, _) | Expr::Increment(_, _, target) = part {
            is_changed |= uses_variable(target, variable);
        }
    });
    result && !is_changed
}

/// Splits `object.a.b` into the object and the rest, if the object is not used anywhere else.
pub fn null_conditional(object: &Expr, value: &Expr) -> Option<Expr> {
    let mut result = value.clone();
    let mut place = &mut result;
    loop {
        let is_found = match &*place {
            Expr::Field(Some(target), _) | Expr::Property(Some(target), ..) | Expr::Call(Some(target), ..) => **target == *object,
            Expr::Invoke(target, ..) | Expr::Element(target, _) => **target == *object,
            _ => return None,
        };
        let (Expr::Field(Some(target), _)
        | Expr::Property(Some(target), ..)
        | Expr::Call(Some(target), ..)
        | Expr::Invoke(target, ..)
        | Expr::Element(target, _)) = place
        else {
            return None;
        };
        if is_found {
            **target = Expr::Receiver;
            break;
        }
        place = target;
    }
    let mut count = 0;
    result.visit(&mut |part| count += u32::from(part == object));
    (count == 0).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrays_keep_their_size() {
        let empty = Expr::int(0);
        let add = |items: &[Expr], size: i64, place: i64, following: usize| with_item(items, size, place, &Expr::int(7), &empty, following);
        // The last item is set later.
        let first = add(&[], 3, 0, 1).unwrap();
        assert_eq!(first, [Expr::int(7), Expr::int(0), Expr::int(0)]);
        assert_eq!(add(&first, 3, 1, 1).unwrap(), [Expr::int(7), Expr::int(7), Expr::int(0)]);
        // Another order or a place which does not exist
        assert_eq!(add(&add(&[], 3, 1, 1).unwrap(), 3, 0, 1), None);
        assert_eq!(add(&[], 3, 3, 1), None);
        assert_eq!(add(&[], 3, -1, 1), None);
        // `sums = new int[1000]; sums[0] = 7;`
        assert_eq!(add(&[], 1000, 0, 1), None);
    }
}
