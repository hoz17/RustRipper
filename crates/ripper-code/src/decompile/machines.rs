//! Methods with `yield` and `await` are turned into classes by the compiler. Here they become methods again.

use std::collections::HashMap;
use std::sync::Arc;

use super::flow::{Usage, assignment, count_usages, is_variable, variable_assignment};
use super::stack::{End, Graph, Handler, HandlerKind, Node, NodeId};
use super::types::{Context, convert_constant};
use crate::ast::*;
use crate::il::definition_ref;
use crate::model::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Machine {
    Iterator,
    Async,
}

/// How many jumps can be between the values of a joined `return` and itself
const MAX_JUMPS: usize = 16;
/// The state of a method which has ended
const FINISHED: i64 = -2;

/// A method which only creates and starts another object
pub struct Creation {
    pub kind: Machine,
    pub machine: Type,
    /// The first values of the fields
    pub values: HashMap<Arc<str>, Expr>,
}

fn is_state(name: &str) -> bool {
    matches!(name, "<>1__state" | "$PC" | "$state")
}

fn is_current(name: &str) -> bool {
    matches!(name, "<>2__current" | "$current")
}

/// Whether a type was made from a method with `yield` or `await`
fn machine_kind(code: &Code, of: &Type) -> Option<Machine> {
    let id = code.definition(of)?;
    let definition = code.get(id);
    if !definition.name.starts_with('<') || !definition.methods.iter().any(|m| m.name.ends_with("MoveNext")) {
        return None;
    }
    let has = |name: &str| definition.interfaces.iter().any(|i| code.name_of(i).is_some_and(|n| n.1 == name));
    if has("IAsyncStateMachine") {
        Some(Machine::Async)
    } else if has("IEnumerator") {
        Some(Machine::Iterator)
    } else {
        None
    }
}

fn bare_address(value: &Expr) -> &Expr {
    if let Expr::AddressOf(inner) = value { inner } else { value }
}

/// Finds out whether a method only creates a state machine.
pub fn find_creation(context: &Context, graph: &Graph) -> Option<Creation> {
    let code = context.code;
    let mut result: Option<Creation> = None;
    let mut values = HashMap::new();
    let mut is_started = false;
    // Whether a node has more than one way
    let mut has_choice = false;
    // The node which runs the first part of the method
    let mut start = None;
    let mut machine_variable = None;
    let is_reachable = graph.is_reachable();
    for (index, node) in graph.nodes.iter().enumerate().filter(|(i, _)| is_reachable[*i]) {
        if !matches!(node.end, End::Jump(_) | End::Return(_)) {
            has_choice = true;
        }
        let mut visit = |value: &Expr| {
            value.visit(&mut |part| match part {
                Expr::New(method, _, _) => {
                    if let Some(kind @ Machine::Iterator) = machine_kind(code, &method.owner) {
                        result = Some(Creation { kind, machine: method.owner.clone(), values: HashMap::new() });
                        is_started = true;
                    }
                }
                Expr::Assign(None, target, value) => {
                    if let Expr::Field(Some(object), field) = &**target
                        && machine_kind(code, &context.type_of(object)).is_some()
                    {
                        values.insert(field.name.clone(), (**value).clone());
                    }
                }
                // The compiler also uses a copy of the builder.
                Expr::Call(Some(_), method, arguments)
                    if &*method.name == "Start"
                        && let [Expr::AddressOf(machine)] = &arguments[..]
                        && let Expr::Variable(variable) = **machine
                        && let of = context.variable_type(variable)
                        && machine_kind(code, &of) == Some(Machine::Async) =>
                {
                    result = Some(Creation { kind: Machine::Async, machine: of, values: HashMap::new() });
                    is_started = true;
                    machine_variable = Some(variable);
                }
                // `Start` can be a part of the method itself.
                Expr::Call(Some(machine), method, arguments)
                    if arguments.is_empty()
                        && method.name.ends_with("MoveNext")
                        && let Expr::Variable(variable) = *bare_address(machine)
                        && let of = context.variable_type(variable)
                        && machine_kind(code, &of) == Some(Machine::Async) =>
                {
                    result = Some(Creation { kind: Machine::Async, machine: of, values: HashMap::new() });
                    is_started = true;
                    machine_variable = Some(variable);
                    start = Some(index);
                }
                Expr::Call(Some(builder), method, _) if &*method.name == "Start" => {
                    if let Expr::Field(Some(object), field) = &**builder
                        && field.name.contains("builder")
                        && let of = context.type_of(object)
                        && machine_kind(code, &of) == Some(Machine::Async)
                    {
                        result = Some(Creation { kind: Machine::Async, machine: of, values: HashMap::new() });
                        is_started = true;
                    }
                }
                _ => {}
            });
        };
        node.statements.iter().for_each(|s| s.expressions(&mut visit));
        if let Some(value) = node.end.expression() {
            visit(value);
        }
    }
    if !is_started {
        return None;
    }
    if has_choice {
        // The compiler can only have added the search for the task behind the start.
        let mut index = 0;
        for _ in 0..graph.nodes.len() {
            match graph.nodes[index].end {
                _ if Some(index) == start => break,
                End::Jump(next) => index = next,
                _ => return None,
            }
        }
    }
    // All fields can be set at once.
    for statement in graph.nodes.iter().flat_map(|n| &n.statements) {
        if let Some((variable, Expr::New(_, _, members))) = variable_assignment(statement)
            && Some(variable) == machine_variable
        {
            for member in members {
                if let Initializer::Member(name, value) = member {
                    values.entry(name.clone()).or_insert_with(|| value.clone());
                }
            }
        }
    }
    let mut result = result?;
    // Methods which return an `IEnumerable` have the parameters in special fields.
    result.values = values
        .into_iter()
        .map(|(name, value)| match name.strip_prefix("<>3__") {
            Some(name) => (name.into(), value),
            None => match name.strip_prefix("<$>") {
                Some(name) => (name.into(), value),
                None => (name, value),
            },
        })
        .collect();
    Some(result)
}

/// The name in the original code of a variable which became a field
pub fn original_name(field: &str) -> &str {
    match field.strip_prefix('<').and_then(|rest| rest.split_once('>')) {
        Some((name, _)) => name,
        None if field.starts_with("CS$") => "",
        None => field,
    }
}

fn is_wrapper(field: &str) -> bool {
    field.starts_with("<>7__wrap") || field.starts_with("<>s__") || field.starts_with("$locvar") || field.starts_with("<>u__")
}

/// Turns the fields of a state machine into variables.
pub struct Fields<'a> {
    machine: Option<TypeId>,
    values: &'a HashMap<Arc<str>, Expr>,
    variables: HashMap<Arc<str>, VarId>,
}

impl<'a> Fields<'a> {
    pub fn new(context: &Context, machine: &Type, values: &'a HashMap<Arc<str>, Expr>) -> Self {
        Self { machine: context.code.definition(machine), values, variables: HashMap::new() }
    }

    pub fn replace(&mut self, context: &mut Context, graph: &mut Graph) {
        let code = context.code;
        graph.expressions_mut(&mut |value| {
            value.transform(&mut |part| {
                let Expr::Field(Some(target), field) = part else { return };
                if **target != Expr::This
                    || code.definition(&field.owner) != self.machine
                    || is_state(&field.name)
                    || is_current(&field.name)
                {
                    return;
                }
                let name = &*field.name;
                if matches!(name, "<>4__this" | "$this" | "<>f__this") {
                    *part = Expr::This;
                    return;
                }
                if let Some(value @ Expr::Variable(_)) = self.values.get(name) {
                    *part = value.clone();
                    return;
                }
                if name.contains("builder") {
                    return;
                }
                let variable = *self.variables.entry(field.name.clone()).or_insert_with(|| {
                    let name = original_name(name).to_owned();
                    context.variables.push(Variable {
                        is_temporary: name.is_empty(),
                        name,
                        var_type: field.field_type.clone(),
                        reference: ReferenceKind::Ref,
                    });
                    context.variables.len() as VarId - 1
                });
                *part = Expr::Variable(variable);
            });
        });
        // These are only cleared so that the memory can be used again.
        let wrappers: Vec<VarId> = self.variables.iter().filter(|(name, _)| is_wrapper(name)).map(|(_, v)| *v).collect();
        for node in &mut graph.nodes {
            node.statements.retain(|s| match super::flow::variable_assignment(s) {
                Some((variable, Expr::Default(_) | Expr::Constant(Constant::Null))) => !wrappers.contains(&variable),
                _ => true,
            });
        }
        for variable in wrappers {
            context.variables[variable as usize].is_temporary = false;
        }
    }
}

fn state_field(value: &Expr) -> bool {
    matches!(value, Expr::Field(Some(target), field) if **target == Expr::This && is_state(&field.name))
}

/// The number which a statement writes to the state
fn state_change(statement: &Stmt) -> Option<i64> {
    match statement {
        Stmt::Expr(Expr::Assign(None, target, value)) if state_field(target) => value.as_int(),
        _ => None,
    }
}

/// The value of an expression if the state is known
fn evaluate(value: &Expr, state: i64, known: &HashMap<VarId, i64>) -> Option<i64> {
    evaluate_with(value, &|part| match part {
        _ if state_field(part) => Some(state),
        Expr::Variable(variable) => known.get(variable).copied(),
        _ => None,
    })
}

/// Whether a calculation is done with numbers of 32 bits without sign
fn is_uint(value: &Expr) -> bool {
    match value {
        Expr::Constant(Constant::U32(_)) | Expr::Cast(Type::Primitive(Primitive::U32), _) => true,
        Expr::Binary(BinaryOp::Add | BinaryOp::Subtract, a, b) => is_uint(a) && is_uint(b),
        _ => false,
    }
}

/// Calculates an expression if the values of its parts are known.
pub fn evaluate_with(value: &Expr, lookup: &dyn Fn(&Expr) -> Option<i64>) -> Option<i64> {
    match value {
        Expr::Constant(_) => value.as_int(),
        // `(uint)state < 2u` is false for the first state, which is -1.
        Expr::Cast(Type::Primitive(to), inner) => {
            let number = evaluate_with(inner, lookup)?;
            convert_constant(&Constant::I64(number), *to).and_then(|c| c.as_i64()).or(Some(number))
        }
        Expr::Cast(_, inner) => evaluate_with(inner, lookup),
        Expr::Unary(UnaryOp::Not, inner) => evaluate_with(inner, lookup).map(|v| i64::from(v == 0)),
        Expr::Binary(op, a, b) => {
            let a = evaluate_with(a, lookup)?;
            // The second value is not needed if the first one decides.
            match (op, a) {
                (BinaryOp::AndAlso, 0) => return Some(0),
                (BinaryOp::OrElse, 1) => return Some(1),
                _ => {}
            }
            let is_uint = is_uint(value);
            let wrap = |number: i64| if is_uint { i64::from(number as u32) } else { number };
            let b = evaluate_with(b, lookup)?;
            Some(match op {
                BinaryOp::Add => wrap(a.wrapping_add(b)),
                BinaryOp::Subtract => wrap(a.wrapping_sub(b)),
                BinaryOp::Equal => (a == b).into(),
                BinaryOp::NotEqual => (a != b).into(),
                BinaryOp::Less => (a < b).into(),
                BinaryOp::LessOrEqual => (a <= b).into(),
                BinaryOp::Greater => (a > b).into(),
                BinaryOp::GreaterOrEqual => (a >= b).into(),
                // Native code only returns the lowest bit of a `bool`: `return (result & 1) != 0;`
                BinaryOp::And => a & b,
                BinaryOp::Or => a | b,
                BinaryOp::Xor => a ^ b,
                BinaryOp::AndAlso | BinaryOp::OrElse => b,
                _ => return None,
            })
        }
        _ => lookup(value),
    }
}

/// The nodes through which the code goes from the start for a state, up to the first one which does something else
fn follow(graph: &Graph, state: i64) -> Vec<NodeId> {
    let mut known = HashMap::new();
    let mut path = vec![0];
    for _ in 0..graph.nodes.len() {
        let index = path[path.len() - 1];
        let node = &graph.nodes[index];
        for (position, statement) in node.statements.iter().enumerate() {
            match super::flow::variable_assignment(statement) {
                Some((variable, value)) => {
                    if let Some(number) = evaluate(value, state, &known) {
                        known.insert(variable, number);
                    }
                }
                None if state_change(statement).is_some() || position > 0 || index != 0 => return path,
                None => {}
            }
        }
        let next = match &node.end {
            End::Jump(next) => *next,
            End::Branch(condition, yes, no) => match evaluate(condition, state, &known) {
                Some(0) => *no,
                Some(_) => *yes,
                None => break,
            },
            End::Switch(value, cases, other) => match evaluate(value, state, &known) {
                Some(number) => cases.iter().find(|(label, _)| label.as_int() == Some(number)).map_or(*other, |c| c.1),
                None => break,
            },
            End::Try(body, _) => *body,
            _ => break,
        };
        if path.contains(&next) {
            break;
        }
        path.push(next);
    }
    path
}

/// Removes a `try` statement, but not what is in it.
fn unwrap_try(graph: &mut Graph, index: NodeId) {
    let End::Try(body, _) = graph.nodes[index].end else { return };
    let (inner, outer) = (graph.nodes[body].scope, graph.nodes[index].scope);
    graph.nodes[index].end = End::Jump(body);
    graph.nodes.iter_mut().filter(|n| n.scope == inner).for_each(|n| n.scope = outer);
    graph.scopes.iter_mut().filter(|s| **s == inner).for_each(|s| *s = outer);
}

/// Splits a node in front of a statement. Returns the new node with the rest.
fn split_node(graph: &mut Graph, index: NodeId, position: usize) -> NodeId {
    let new = graph.nodes.len();
    let node = &mut graph.nodes[index];
    let statements = node.statements.split_off(position);
    let end = std::mem::replace(&mut node.end, End::Jump(new));
    let (offset, scope) = (node.offset, node.scope);
    graph.nodes.push(Node { statements, end, offset, scope });
    new
}

/// The method which contains the code of a `finally` block
fn finally_method(statement: &Stmt) -> Option<&Arc<MethodRef>> {
    match statement {
        Stmt::Expr(Expr::Call(Some(target), method, _)) if **target == Expr::This => {
            (method.name.starts_with("<>m__Finally") || method.name.starts_with("<>__Finally")).then_some(method)
        }
        _ => None,
    }
}

/// Turns the code of `MoveNext` back into a method with `yield return`. The function gives the code of other methods of the class.
/// Puts nodes together which always run after each other.
fn join_chains(graph: &mut Graph) {
    let mut before = vec![0u32; graph.nodes.len()];
    before[0] = 1;
    graph.nodes.iter().for_each(|n| n.end.targets().into_iter().for_each(|t| before[t] += 1));
    for index in 0..graph.nodes.len() {
        while let End::Jump(next) = graph.nodes[index].end
            && next != index
            && before[next] == 1
            && graph.nodes[next].scope == graph.nodes[index].scope
        {
            let statements = std::mem::take(&mut graph.nodes[next].statements);
            // The other node cannot be reached anymore.
            let end = std::mem::replace(&mut graph.nodes[next].end, End::Return(None));
            before[next] = 0;
            graph.nodes[index].statements.extend(statements);
            graph.nodes[index].end = end;
        }
    }
}

/// The variables whose values are known at the start of a node because of the test in front of it
fn tested_values(graph: &Graph) -> HashMap<NodeId, (VarId, i64)> {
    let mut before = vec![0u32; graph.nodes.len()];
    before[0] = 1;
    graph.nodes.iter().for_each(|n| n.end.targets().into_iter().for_each(|t| before[t] += 1));
    let mut result = HashMap::new();
    for node in &graph.nodes {
        if let End::Branch(Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), a, b), yes, no) = &node.end
            && let (Expr::Variable(variable), Some(number)) = (&**a, b.as_int())
        {
            let place = if *op == BinaryOp::Equal { *yes } else { *no };
            if before[place] == 1 {
                result.insert(place, (*variable, number));
            }
        }
    }
    result
}

/// Gives each branch its own `return true;` or `return false;` again, which compilers join at the end:
/// `result = 1; goto end; … end: return result != 0;`
fn separate_results(graph: &mut Graph) {
    join_chains(graph);
    let is_state = |s: &Stmt| matches!(s, Stmt::Expr(Expr::Assign(None, target, _)) if state_field(target));
    let is_simple = |s: &Stmt| is_state(s) || variable_assignment(s).is_some_and(|(_, value)| super::stack::is_pure(value));
    let is_open = |value: &Expr| evaluate_with(value, &|_| None).is_none();
    // `if (count == 0) return count != 0;` is `return false;`, with the register that was already zero.
    let tested = tested_values(graph);
    // Each round goes back by one jump.
    for _ in 0..MAX_JUMPS {
        // The new state can be joined too.
        let is_open_state = |s: &Stmt| matches!(s, Stmt::Expr(Expr::Assign(None, _, value)) if is_state(s) && is_open(value));
        let is_joined = |n: &Node| {
            matches!(&n.end, End::Return(Some(value)) if is_open(value) || n.statements.iter().any(is_open_state))
                && n.statements.iter().all(is_simple)
        };
        let ends: HashMap<NodeId, Node> =
            graph.nodes.iter().enumerate().filter(|(_, n)| is_joined(n)).map(|(i, n)| (i, n.clone())).collect();
        let mut has_changed = false;
        for (index, node) in graph.nodes.iter_mut().enumerate() {
            if let End::Jump(next) = node.end
                && let Some(end) = ends.get(&next)
            {
                node.statements.extend(end.statements.iter().cloned());
                node.end = end.end.clone();
                has_changed = true;
            }
            let End::Return(Some(value)) = &mut node.end else { continue };
            let mut known: HashMap<VarId, i64> = tested.get(&index).copied().into_iter().collect();
            let number_of = |value: &Expr, known: &HashMap<VarId, i64>| {
                evaluate_with(value, &|part| if let Expr::Variable(v) = part { known.get(v).copied() } else { None })
            };
            for statement in &mut node.statements {
                if let Some((variable, value)) = variable_assignment(statement) {
                    match number_of(value, &known) {
                        Some(number) => _ = known.insert(variable, number),
                        None => _ = known.remove(&variable),
                    }
                } else if let Stmt::Expr(Expr::Assign(None, target, value)) = statement
                    && state_field(target)
                    && let Some(number) = number_of(value, &known)
                {
                    **value = Expr::int(number as i32);
                }
            }
            if let Some(number) = number_of(value, &known) {
                *value = Expr::int(number as i32);
            }
        }
        if !has_changed {
            break;
        }
    }
    decide_by_state(graph);
}

/// Some iterators return whether they were started with a certain state: `return state == 0;`
fn decide_by_state(graph: &mut Graph) {
    let variables = state_variables(&graph.nodes);
    let changes = graph.nodes.iter().flat_map(|n| &n.statements).filter_map(state_change);
    let mut states: Vec<i64> = changes.filter(|s| *s > 0).chain([0]).collect();
    states.sort_unstable();
    states.dedup();
    let known = |state: i64| move |part: &Expr| matches!(part, Expr::Variable(v) if variables.contains(v)).then_some(state);
    // The values which each `return` can have
    let mut results: HashMap<NodeId, Vec<i64>> = HashMap::new();
    for state in states {
        let known = known.clone()(state);
        let mut seen = vec![false; graph.nodes.len()];
        let mut open = vec![0];
        while let Some(index) = open.pop() {
            if std::mem::replace(&mut seen[index], true) {
                continue;
            }
            let node = &graph.nodes[index];
            match &node.end {
                End::Branch(condition, yes, no) => match evaluate_with(condition, &known) {
                    Some(value) => open.push(if value != 0 { *yes } else { *no }),
                    None => open.extend([*yes, *no]),
                },
                End::Switch(value, cases, other) => match evaluate_with(value, &known) {
                    Some(value) => open.push(cases.iter().find(|(label, _)| label.as_int() == Some(value)).map_or(*other, |c| c.1)),
                    None => open.extend(node.end.targets()),
                },
                End::Return(Some(value)) if value.as_int().is_none() => {
                    let assigned = |v: VarId| node.statements.iter().rev().filter_map(variable_assignment).find(|(o, _)| *o == v);
                    let result = evaluate_with(value, &|part| match part {
                        Expr::Variable(v) => match assigned(*v) {
                            Some((_, value)) => evaluate_with(value, &known),
                            None => known(part),
                        },
                        _ => None,
                    });
                    // Two different numbers mean that it is not known.
                    results.entry(index).or_default().extend(result.map_or(vec![0, 1], |r| vec![r]));
                }
                end => open.extend(end.targets()),
            }
        }
    }
    for (index, values) in results {
        if values.iter().all(|v| *v == values[0]) {
            graph.nodes[index].end = End::Return(Some(Expr::int(values[0] as i32)));
        }
    }
}

pub fn restore_iterator(graph: &mut Graph, context: &mut Context, read: &mut dyn FnMut(&mut Context, &MethodRef) -> Option<Graph>) -> bool {
    // Exceptions only stop the iterator.
    for index in 0..graph.nodes.len() {
        if let End::Try(_, handlers) = &graph.nodes[index].end
            && matches!(handlers.as_slice(), [Handler { kind: HandlerKind::Fault, .. }])
        {
            unwrap_try(graph, index);
        }
    }
    separate_results(graph);
    let first = follow(graph, 0);
    let mut resumes = Vec::new();
    for (index, node) in graph.nodes.iter().enumerate() {
        let End::Return(Some(value)) = &node.end else { continue };
        if value.as_int() != Some(1) {
            continue;
        }
        let Some(state) = node.statements.iter().rev().find_map(state_change) else { continue };
        if state > 0 {
            let path = follow(graph, state);
            resumes.push((index, path[path.len() - 1]));
        }
    }
    let count = resumes.len();
    for (index, target) in resumes {
        let node = &mut graph.nodes[index];
        node.end = End::Jump(target);
        let position = node.statements.iter().rposition(|s| {
            matches!(s, Stmt::Expr(Expr::Assign(None, target, _))
            if matches!(&**target, Expr::Field(Some(o), f) if **o == Expr::This && is_current(&f.name)))
        });
        let Some(position) = position else {
            return false;
        };
        if let Stmt::Expr(Expr::Assign(_, _, value)) = std::mem::replace(&mut node.statements[position], Stmt::YieldBreak) {
            node.statements[position] = Stmt::YieldReturn(*value);
        }
    }
    for pair in first.windows(2) {
        graph.nodes[pair[0]].end = End::Jump(pair[1]);
    }
    let is_reachable = graph.is_reachable();
    for (node, is_reachable) in graph.nodes.iter_mut().zip(is_reachable) {
        if let End::Return(Some(value)) = &node.end {
            // Anything else than a constant cannot be a part of an iterator.
            if !is_reachable {
                node.end = End::Return(None);
                continue;
            }
            if value.as_int() != Some(0) {
                if value.as_int() == Some(1) {
                    continue;
                }
                return false;
            }
            node.end = End::Return(None);
        }
    }
    restore_finally(graph, context, read);
    // What is left of the state is not needed.
    for node in &mut graph.nodes {
        node.statements
            .retain(|s| state_change(s).is_none() && !matches!(super::flow::variable_assignment(s), Some((_, v)) if state_field(v)));
    }
    let _ = count;
    let is_reachable = graph.is_reachable();
    !graph
        .nodes
        .iter()
        .zip(is_reachable)
        .any(|(n, r)| r && n.end.expression().is_some_and(|e| evaluate(e, 0, &HashMap::new()).is_none() && uses_state(e)))
}

/// Whether an expression reads the field with the state of the machine.
pub fn uses_state(value: &Expr) -> bool {
    let mut result = false;
    value.visit(&mut |part| result |= state_field(part));
    result
}

/// Puts `finally` blocks back which are in separate methods.
/// The place of the call which leaves the protected part
fn call_of(node: &Node, method: &str) -> Option<usize> {
    node.statements.iter().position(|s| finally_method(s).is_some_and(|m| &*m.name == method))
}

/// The nodes from the start of a protected part up to the calls of its method
fn protected_nodes(graph: &Graph, start: NodeId, method: &str) -> Vec<NodeId> {
    let mut members = vec![start];
    let mut place = 0;
    while let Some(&member) = members.get(place) {
        place += 1;
        if call_of(&graph.nodes[member], method).is_none() {
            for target in graph.nodes[member].end.targets() {
                if !members.contains(&target) {
                    members.push(target);
                }
            }
        }
    }
    members
}

/// Finds the statement which starts a protected part by changing the state.
/// The state is also set again after each `yield return` in this part, and compilers can use the same code for both.
fn find_protected(graph: &mut Graph, state: i64, method: &str) -> Option<(NodeId, usize)> {
    let is_reachable = graph.is_reachable();
    let is_pause = |node: &Node| {
        node.statements.iter().any(|s| matches!(s, Stmt::YieldReturn(_)))
            && node.statements.iter().rev().find_map(state_change).is_some_and(|s| s > 0)
    };
    let mut shared = None;
    for node in (0..graph.nodes.len()).filter(|&n| is_reachable[n]) {
        let Some(position) = graph.nodes[node].statements.iter().position(|s| state_change(s) == Some(state)) else { continue };
        let before: Vec<NodeId> =
            (0..graph.nodes.len()).filter(|&n| is_reachable[n] && graph.nodes[n].end.targets().contains(&node)).collect();
        if position > 0 || !before.iter().any(|&n| is_pause(&graph.nodes[n])) {
            return Some((node, position));
        }
        let members = protected_nodes(graph, node, method);
        let entries: Vec<NodeId> = before.into_iter().filter(|n| !members.contains(n)).collect();
        if shared.is_none() && !entries.is_empty() {
            shared = Some((node, entries));
        }
    }
    let (node, entries) = shared?;
    let rest = split_node(graph, node, 1);
    let start = graph.nodes.len();
    let copy = graph.nodes[node].clone();
    graph.nodes.push(Node { end: End::Jump(rest), ..copy });
    for entry in entries {
        graph.nodes[entry].end.targets_mut().into_iter().filter(|t| **t == node).for_each(|t| *t = start);
    }
    Some((start, 0))
}

fn restore_finally(graph: &mut Graph, context: &mut Context, read: &mut dyn FnMut(&mut Context, &MethodRef) -> Option<Graph>) {
    let mut methods: Vec<Arc<MethodRef>> = Vec::new();
    for node in &graph.nodes {
        for method in node.statements.iter().filter_map(finally_method) {
            if !methods.iter().any(|m| m.name == method.name) {
                methods.push(method.clone());
            }
        }
    }
    let number = |m: &MethodRef| m.name.trim_start_matches(|c: char| !c.is_ascii_digit()).parse::<i64>().unwrap_or(0);
    methods.sort_by_key(|m| number(m));
    for method in methods {
        let state = -2 - number(&method);
        let start = find_protected(graph, state, &method.name);
        let Some((index, position)) = start else { continue };
        let Some(code) = read(context, &method) else { continue };
        let outer = graph.nodes[index].scope;
        let body = split_node(graph, index, position);
        let scope = graph.scopes.len();
        graph.scopes.push(outer);
        let members = protected_nodes(graph, body, &method.name);
        for &member in &members {
            if let Some(end) = call_of(&graph.nodes[member], &method.name) {
                split_node(graph, member, end + 1);
                graph.nodes[member].statements.pop();
            }
        }
        for member in members {
            if graph.nodes[member].scope == outer {
                graph.nodes[member].scope = scope;
            }
        }
        // Inner statements were not found yet, so there are no other scopes to change.
        let handler_scope = graph.scopes.len();
        graph.scopes.push(outer);
        let first = graph.nodes.len();
        let scopes: Vec<usize> = code
            .scopes
            .iter()
            .enumerate()
            .map(|(i, &parent)| {
                if i == 0 {
                    handler_scope
                } else {
                    graph.scopes.push(parent);
                    graph.scopes.len() - 1
                }
            })
            .collect();
        for &new in scopes.iter().skip(1) {
            graph.scopes[new] = scopes[graph.scopes[new]];
        }
        for mut node in code.nodes {
            node.end.targets_mut().into_iter().for_each(|t| *t += first);
            node.scope = scopes[node.scope];
            if let End::Return(_) = node.end {
                node.end = End::EndFinally;
            }
            graph.nodes.push(node);
        }
        graph.nodes[index].end = End::Try(body, vec![Handler { start: first, kind: HandlerKind::Finally }]);
    }
}

/// The field of a builder with the object of a method which had to wait
const PROMISE: &str = "runnerPromise";

/// The field of a builder of a method without a task with the object of a method which had to wait
const RUNNER: &str = "runner";

/// `SetResult` of a builder can be a part of the method. It has two ways, and only one is needed.
fn choose_promises(graph: &mut Graph) {
    for node in &mut graph.nodes {
        if let End::Branch(Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), value, null), yes, no) = &node.end
            && let Expr::Field(Some(builder), field) = &**value
            && **null == Expr::NULL
        {
            let (if_null, if_not) = if *op == BinaryOp::Equal { (*yes, *no) } else { (*no, *yes) };
            // Without a task there is no result, the object is only given back.
            let is_runner = || matches!(&**builder, Expr::Field(Some(object), of) if **object == Expr::This && of.name.contains("builder"));
            if &*field.name == PROMISE {
                node.end = End::Jump(if_not);
            } else if &*field.name == RUNNER && is_runner() {
                node.end = End::Jump(if_null);
            }
        }
    }
}

/// Whether a handler only passes the exception to the builder, as the one around a whole asynchronous method does
fn is_passed_on(context: &Context, graph: &Graph, start: NodeId) -> bool {
    let calls = |node: &Node, name: &str| {
        node.statements
            .iter()
            .any(|s| matches!(s, Stmt::Expr(value) if builder_call(context, value).is_some_and(|(n, _)| n.contains(name))))
    };
    let mut has_result = true;
    let mut is_published = false;
    let mut open = vec![start];
    let mut seen = vec![start];
    let mut result = false;
    while let Some(index) = open.pop() {
        let node = &graph.nodes[index];
        if calls(node, "SetResult") || calls(node, "OnCompleted") {
            return false;
        }
        if calls(node, "SetException") {
            return true;
        }
        result |= uses_builder(node) || node.statements.iter().any(|s| state_change(s) == Some(FINISHED));
        node.statements.iter().for_each(|s| {
            s.expressions(&mut |value| {
                value.visit(&mut |part| match part {
                    Expr::Field(Some(_), field) if &*field.name == RUNNER => has_result = false,
                    Expr::Call(None, method, _) => is_published |= &*method.name == "PublishUnobservedTaskException",
                    _ => {}
                });
            });
        });
        if let Some(value) = node.end.expression() {
            value.visit(&mut |part| has_result &= !matches!(part, Expr::Field(Some(_), field) if &*field.name == RUNNER));
        }
        for target in node.end.targets() {
            if !seen.contains(&target) {
                seen.push(target);
                open.push(target);
            }
        }
    }
    // Without a result, the end of the method looks the same as the end after an exception.
    result && (has_result || is_published)
}

/// The name and the arguments of a method of the object which runs the task. Native code often uses a copy of it.
fn builder_call<'e>(context: &Context, value: &'e Expr) -> Option<(&'e str, &'e [Expr])> {
    match value {
        Expr::Call(Some(target), method, arguments) => match &**target {
            Expr::Field(Some(object), field) if **object == Expr::This && field.name.contains("builder") => Some((&method.name, arguments)),
            // The builder of `UniTask` passes the result to this object if the method had to wait.
            Expr::Field(Some(_), field) if &*field.name == PROMISE => Some((method.name.rsplit('.').next()?, arguments)),
            Expr::Variable(_) if context.code.name_of(&method.owner).is_some_and(|n| n.1.contains("MethodBuilder")) => {
                Some((&method.name, arguments))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Whether a type is the state machine of an asynchronous method
pub fn is_async(code: &Code, of: &Type) -> bool {
    matches!(machine_kind(code, of), Some(Machine::Async))
}

/// The variables with the state
fn state_variables(nodes: &[Node]) -> Vec<VarId> {
    let mut states = Vec::new();
    for node in nodes {
        for statement in &node.statements {
            if let Some((variable, value)) = super::flow::variable_assignment(statement)
                && state_field(value)
            {
                states.push(variable);
            }
        }
    }
    states
}

/// Removes the ways on which an asynchronous method goes on after a pause.
pub fn assume_first_state(nodes: &mut [Node]) {
    let states = state_variables(nodes);
    for node in nodes {
        let value = |value: &Expr| {
            evaluate_with(value, &|part| match part {
                Expr::Variable(variable) if states.contains(variable) => Some(-1),
                part => state_field(part).then_some(-1),
            })
        };
        let next = match &node.end {
            // The tests for the types of exceptions are constants here.
            End::Branch(Expr::Constant(_), ..) => None,
            End::Branch(condition, yes, no) => value(condition).map(|v| if v == 0 { *no } else { *yes }),
            End::Switch(number, cases, other) => {
                value(number).map(|v| cases.iter().find(|(label, _)| label.as_int() == Some(v)).map_or(*other, |c| c.1))
            }
            _ => None,
        };
        if let Some(next) = next {
            node.end = End::Jump(next);
        }
    }
}

/// Whether something is done with the object which runs the task. Only the code of the compiler does that.
fn uses_builder(node: &Node) -> bool {
    let mut result = false;
    let mut look = |value: &Expr| {
        value.visit(&mut |part| {
            result |= matches!(part, Expr::Field(Some(target), field) if **target == Expr::This && field.name.ends_with("__builder"));
        });
    };
    node.statements.iter().for_each(|s| s.expressions(&mut look));
    node.end.expression().into_iter().for_each(&mut look);
    result
}

/// `awaiter.task.source?.GetResult(awaiter.task.token) ?? awaiter.task.result` is `awaiter.GetResult()`.
/// Both ways can go on separately, and the second one is missing if the result is not used.
fn restore_inlined_results(context: &Context, graph: &mut Graph) {
    let mut sources = HashMap::new();
    for (variable, value) in graph.nodes.iter().flat_map(|n| &n.statements).filter_map(super::flow::variable_assignment) {
        if let Expr::Field(Some(task), source) = value
            && &*source.name == "source"
            && let Expr::Field(Some(awaiter), task) = &**task
            && &*task.name == "task"
            && let Expr::Variable(awaiter) = **awaiter
        {
            sources.insert(variable, awaiter);
        }
    }
    for index in 0..graph.nodes.len() {
        let End::Branch(Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), source, null), yes, no) = &graph.nodes[index].end else {
            continue;
        };
        let Expr::Variable(source) = **source else { continue };
        let Some(&awaiter) = sources.get(&source).filter(|_| **null == Expr::NULL) else { continue };
        let (next, call) = if *op == BinaryOp::Equal { (*yes, *no) } else { (*no, *yes) };
        let call = skip_jumps(graph, call);
        let is_result = |value: &Expr| {
            matches!(value, Expr::Call(Some(target), method, _)
                if is_variable(target, source) && method.name.rsplit('.').next() == Some("GetResult"))
        };
        let mut count = 0;
        let mut look = |value: &Expr| value.visit(&mut |part| count += usize::from(is_result(part)));
        graph.nodes[call].statements.iter().for_each(|s| s.expressions(&mut look));
        if count != 1 {
            continue;
        }
        let other = skip_jumps(graph, next);
        let mut is_same = matches!(graph.nodes[call].end, End::Jump(end) if skip_jumps(graph, end) == other);
        let mut look = |value: &Expr| {
            value.visit(&mut |part| {
                is_same |= matches!(part, Expr::Field(Some(task), result) if &*result.name == "result"
                    && matches!(&**task, Expr::Field(Some(object), _) if is_variable(object, awaiter)));
            });
        };
        graph.nodes[other].statements.iter().for_each(|s| s.expressions(&mut look));
        if !is_same {
            continue;
        }
        // Tasks without a result do not have another way, so that this check is found as a part of `GetResult`.
        let of = context.variable_type(awaiter);
        let Some(owner) = context.code.definition(&of).filter(|_| !of.arguments().is_empty()) else { continue };
        let methods = &context.code.get(owner).methods;
        let Some(place) = methods.iter().position(|m| &*m.name == "GetResult" && m.parameters.is_empty()) else { continue };
        let method = definition_ref(context.code, of, MethodId { owner, index: place as u32 }, Vec::new());
        let result = Expr::Call(Some(Box::new(Expr::Variable(awaiter))), Arc::new(method), Vec::new());
        graph.nodes[call].statements.iter_mut().for_each(|s| {
            s.expressions_mut(&mut |value| {
                value.transform(&mut |part| {
                    if is_result(part) {
                        *part = result.clone();
                    }
                });
            });
        });
        graph.nodes[index].end = End::Jump(call);
    }
}

/// The first node from a place which does something
fn skip_jumps(graph: &Graph, mut index: NodeId) -> NodeId {
    for _ in 0..graph.nodes.len() {
        match &graph.nodes[index] {
            Node { statements, end: End::Jump(next), .. } if statements.is_empty() => index = *next,
            _ => break,
        }
    }
    index
}

/// Removes the states of an asynchronous method, so that it goes on as if there was nothing to wait for.
pub fn restore_async(context: &Context, graph: &mut Graph) {
    // All nodes which run when the method goes on after a pause can no longer be reached if the state is always the first one.
    assume_first_state(&mut graph.nodes);
    // The statement around everything passes exceptions on.
    let outermost: Vec<NodeId> = (0..graph.nodes.len())
        .filter(|&index| match &graph.nodes[index].end {
            End::Try(_, handlers) => handlers.iter().any(|handler| is_passed_on(context, graph, handler.start)),
            _ => false,
        })
        .collect();
    let states = state_variables(&graph.nodes);
    for node in &mut graph.nodes {
        node.statements.retain(|s| {
            state_change(s).is_none()
                && !matches!(s, Stmt::Expr(Expr::Assign(None, target, _)) if state_field(target))
                && !super::flow::variable_assignment(s).is_some_and(|(v, _)| states.contains(&v))
        });
    }
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| {
            if state_field(part) || matches!(part, Expr::Variable(v) if states.contains(v)) {
                *part = Expr::int(-1);
            }
        });
    });
    choose_promises(graph);
    restore_inlined_results(context, graph);
    for index in outermost {
        unwrap_try(graph, index);
    }
}

/// Turns the result of the task into the result of the method.
pub fn restore_result(context: &Context, graph: &mut Graph) {
    for node in &mut graph.nodes {
        let position = node
            .statements
            .iter()
            .position(|s| matches!(s, Stmt::Expr(value) if builder_call(context, value).is_some_and(|(n, _)| n == "SetResult")));
        if let Some(position) = position {
            let result = match &node.statements[position] {
                Stmt::Expr(value) => builder_call(context, value).and_then(|(_, arguments)| arguments.first().cloned()),
                _ => None,
            };
            node.statements.truncate(position);
            node.end = End::Return(result);
        }
    }
}

/// Replaces waiting for the result of a task with `await`. Returns whether something was changed.
pub fn restore_awaits(context: &mut Context, graph: &mut Graph) -> bool {
    let mut has_changed = false;
    // The method pauses if the task is not finished yet.
    for index in 0..graph.nodes.len() {
        let End::Branch(condition, yes, no) = &graph.nodes[index].end else { continue };
        let context = &*context;
        let calls = |n: NodeId| {
            graph.nodes[n].statements.iter().any(|s| {
                matches!(s, Stmt::Expr(value)
                if builder_call(context, value).is_some_and(|(n, _)| n.contains("OnCompleted")))
            })
        };
        let waits = |mut n: NodeId| {
            for _ in 0..8 {
                match graph.nodes[n].end {
                    _ if calls(n) => return true,
                    End::Jump(next) => n = next,
                    _ => return false,
                }
            }
            false
        };
        let mut is_check = false;
        condition.visit(&mut |part| {
            is_check |= match part {
                Expr::Property(_, m, _) => &*m.name == "get_IsCompleted",
                // `IsCompleted` of tasks which have a source can be a part of the method.
                Expr::Call(Some(_), m, _) => m.name.rsplit('.').next() == Some("GetStatus"),
                _ => false,
            }
        });
        if !is_check {
            continue;
        }
        let next = if waits(*yes) {
            *no
        } else if waits(*no) {
            *yes
        } else {
            continue;
        };
        graph.nodes[index].end = End::Jump(next);
        has_changed = true;
    }
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| {
            let Expr::Call(Some(awaiter), method, _) = part else { return };
            if &*method.name != "GetResult" {
                return;
            }
            let Expr::Call(target, start, arguments) = &mut **awaiter else { return };
            if &*start.name != "GetAwaiter" {
                return;
            }
            if let Some(task) = target.take().or_else(|| arguments.drain(..).next().map(Box::new)) {
                *part = Expr::Await(task, method.result.clone());
                has_changed = true;
            }
        });
    });
    for index in 0..graph.nodes.len() {
        let mut position = 0;
        while position < graph.nodes[index].statements.len() {
            let found = match super::flow::variable_assignment(&graph.nodes[index].statements[position]) {
                Some((variable, Expr::Call(target, method, arguments))) if &*method.name == "GetAwaiter" => {
                    let task = target.as_ref().map(|t| (**t).clone()).or_else(|| arguments.first().cloned());
                    task.map(|task| (variable, task))
                }
                _ => None,
            };
            position += 1;
            let Some((awaiter, task)) = found else { continue };
            // The result is taken after the check in the same node.
            let node = &mut graph.nodes[index];
            let new = context.add_variable(context.type_of(&task));
            let mut is_found = false;
            let mut replace = |value: &mut Expr| {
                value.transform(&mut |part| {
                    let result = match part {
                        Expr::Call(Some(target), method, _)
                            if !is_found && &*method.name == "GetResult" && is_variable(target, awaiter) =>
                        {
                            method.result.clone()
                        }
                        _ => return,
                    };
                    is_found = true;
                    *part = Expr::Await(Box::new(Expr::Variable(new)), result);
                });
            };
            node.statements[position..].iter_mut().for_each(|s| s.expressions_mut(&mut replace));
            if let Some(value) = node.end.expression_mut() {
                replace(value);
            }
            if is_found {
                node.statements[position - 1] = assignment(Expr::Variable(new), task);
                has_changed = true;
            }
        }
    }
    has_changed | restore_separate_awaits(context, graph)
}

/// The object for which `GetAwaiter` is called
fn awaited(value: &Expr) -> Option<Expr> {
    match value {
        Expr::Call(target, method, arguments) if &*method.name == "GetAwaiter" => {
            target.as_ref().map(|t| (**t).clone()).or_else(|| arguments.first().cloned())
        }
        _ => None,
    }
}

/// Several ways can use the same code to take the result, or the compiler removed it because it does nothing.
/// The method always waits directly after `GetAwaiter`.
fn restore_separate_awaits(context: &mut Context, graph: &mut Graph) -> bool {
    let is_reachable = graph.is_reachable();
    let mut usages = vec![Usage::default(); context.variables.len()];
    // The type of the result and how often it is taken
    let mut results: HashMap<VarId, (Type, u32)> = HashMap::new();
    let mut starts: HashMap<VarId, u32> = HashMap::new();
    for (node, _) in graph.nodes.iter().zip(&is_reachable).filter(|(_, r)| **r) {
        let mut look = |value: &Expr| {
            count_usages(value, &mut usages);
            value.visit(&mut |part| {
                if let Expr::Call(Some(target), method, _) = part
                    && let Expr::Variable(awaiter) = **target
                    && &*method.name == "GetResult"
                {
                    results.entry(awaiter).or_insert_with(|| (method.result.clone(), 0)).1 += 1;
                }
            });
        };
        node.statements.iter().for_each(|s| s.expressions(&mut look));
        node.end.expression().into_iter().for_each(&mut look);
        for (variable, value) in node.statements.iter().filter_map(variable_assignment) {
            if awaited(value).is_some() {
                *starts.entry(variable).or_default() += 1;
            }
        }
    }
    let mut new_variables = HashMap::new();
    for (awaiter, count) in starts {
        let usage = usages[awaiter as usize];
        let (of, reads) = results.remove(&awaiter).unwrap_or((Type::VOID, 0));
        if usage.writes == count && usage.reads == reads && !usage.has_address {
            let result = (of != Type::VOID).then(|| context.add_variable(of));
            new_variables.insert(awaiter, result);
        }
    }
    let has_changed = !new_variables.is_empty();
    for (node, _) in graph.nodes.iter_mut().zip(&is_reachable).filter(|(_, r)| **r) {
        node.statements.retain_mut(|statement| {
            if let Some((awaiter, value)) = variable_assignment(statement)
                && let Some(result) = new_variables.get(&awaiter)
                && let Some(task) = awaited(value)
            {
                let of = result.map_or(Type::VOID, |r| context.variable_type(r));
                let value = Expr::Await(Box::new(task), of);
                *statement = match result {
                    Some(result) => assignment(Expr::Variable(*result), value),
                    None => Stmt::Expr(value),
                };
                return true;
            }
            // A result without a type
            !matches!(statement, Stmt::Expr(Expr::Call(Some(target), method, _))
                if &*method.name == "GetResult"
                    && matches!(**target, Expr::Variable(awaiter) if new_variables.get(&awaiter) == Some(&None)))
        });
        let mut replace = |value: &mut Expr| {
            value.transform(&mut |part| {
                if let Expr::Call(Some(target), method, _) = part
                    && &*method.name == "GetResult"
                    && let Expr::Variable(awaiter) = **target
                    && let Some(Some(result)) = new_variables.get(&awaiter)
                {
                    *part = Expr::Variable(*result);
                }
            });
        };
        node.statements.iter_mut().for_each(|s| s.expressions_mut(&mut replace));
        node.end.expression_mut().into_iter().for_each(&mut replace);
    }
    has_changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str) -> Expr {
        let field = FieldRef { owner: Type::OBJECT, name: name.into(), id: None, field_type: Type::OBJECT, is_static: false };
        Expr::Field(Some(Box::new(Expr::This)), Arc::new(field))
    }

    fn node(statements: Vec<(Expr, Expr)>, end: End) -> Node {
        let statements = statements.into_iter().map(|(target, value)| Stmt::Expr(Expr::Assign(None, Box::new(target), Box::new(value))));
        Node { statements: statements.collect(), end, offset: 0, scope: 0 }
    }

    fn is(op: BinaryOp, a: Expr, b: i32) -> Expr {
        Expr::Binary(op, Box::new(a), Box::new(Expr::int(b)))
    }

    #[test]
    fn tests_without_sign_are_false_for_the_first_state() {
        let uint = |value: Expr| Expr::Cast(Type::Primitive(Primitive::U32), Box::new(value));
        let number = |number: u32| Expr::Constant(Constant::U32(number));
        let first = |test: Expr| evaluate_with(&test, &|part| state_field(part).then_some(-1));
        let less = |a: Expr, b: Expr| Expr::Binary(BinaryOp::Less, Box::new(a), Box::new(b));
        assert_eq!(first(less(uint(field("<>1__state")), number(2))), Some(0));
        assert_eq!(first(less(field("<>1__state"), Expr::int(2))), Some(1));
        let next = Expr::Binary(BinaryOp::Add, Box::new(uint(field("<>1__state"))), Box::new(number(1)));
        assert_eq!(first(less(next, number(2))), Some(1));
    }

    #[test]
    fn joined_results_belong_to_their_branches() {
        let state = || field("<>1__state");
        let variable = Expr::Variable;
        // `state` is in the variable 0, the next state in 1 and the result in 2.
        let mut graph = Graph {
            nodes: vec![
                node(vec![(variable(0), state())], End::Branch(is(BinaryOp::Equal, variable(0), 0), 1, 2)),
                node(vec![(field("<>2__current"), Expr::NULL), (variable(1), Expr::int(7))], End::Jump(3)),
                node(Vec::new(), End::Branch(is(BinaryOp::Equal, variable(0), 7), 4, 5)),
                node(vec![(state(), variable(1)), (variable(2), Expr::int(1))], End::Jump(6)),
                node(vec![(state(), Expr::int(-1))], End::Return(Some(is(BinaryOp::Equal, variable(0), 0)))),
                node(vec![(variable(2), Expr::int(0))], End::Jump(6)),
                node(Vec::new(), End::Return(Some(is(BinaryOp::NotEqual, is(BinaryOp::And, variable(2), 1), 0)))),
            ],
            scopes: vec![0],
            notes: Vec::new(),
        };
        separate_results(&mut graph);
        let result = |node: usize| match &graph.nodes[node].end {
            End::Return(Some(value)) => value.as_int(),
            _ => None,
        };
        assert_eq!((result(1), result(4), result(5)), (Some(1), Some(0), Some(0)));
        assert_eq!(graph.nodes[1].statements.iter().rev().find_map(state_change), Some(7));
    }

    #[test]
    fn tested_variables_can_be_results() {
        let variable = Expr::Variable;
        let count = || Expr::Constant(Constant::I32(3));
        // `count` is in the variable 0. The register with it is also the result if it is zero.
        let mut graph = Graph {
            nodes: vec![
                node(vec![(variable(0), field("count"))], End::Branch(is(BinaryOp::NotEqual, variable(0), 0), 1, 2)),
                node(vec![(field("<>2__current"), count()), (variable(0), Expr::int(1))], End::Jump(3)),
                node(vec![(field("isShowing"), Expr::int(0))], End::Jump(3)),
                node(Vec::new(), End::Return(Some(is(BinaryOp::NotEqual, variable(0), 0)))),
            ],
            scopes: vec![0],
            notes: Vec::new(),
        };
        separate_results(&mut graph);
        let result = |node: usize| match &graph.nodes[node].end {
            End::Return(Some(value)) => value.as_int(),
            _ => None,
        };
        assert_eq!((result(1), result(2)), (Some(1), Some(0)));
    }
}
