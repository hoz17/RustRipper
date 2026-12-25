//! Removes what is only there because of the registers: values which are never used, and copies of variables.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::ast::*;
use crate::decompile::flow::variable_assignment;
use crate::decompile::stack::{End, Graph, Handler, HandlerKind, is_pure};
use crate::decompile::types::Context;
use crate::model::Type;

type Bits = Vec<u64>;

fn get(bits: &Bits, index: VarId) -> bool {
    bits[index as usize / 64] >> (index % 64) & 1 != 0
}

fn put(bits: &mut Bits, index: VarId, value: bool) {
    let mask = 1 << (index % 64);
    if value {
        bits[index as usize / 64] |= mask;
    } else {
        bits[index as usize / 64] &= !mask;
    }
}

/// The variables which an expression reads
fn read(value: &Expr, action: &mut dyn FnMut(VarId)) {
    match value {
        Expr::Variable(variable) => action(*variable),
        Expr::Assign(None, target, inner) if matches!(**target, Expr::Variable(_)) => read(inner, action),
        other => other.parts(&mut |part| read(part, action)),
    }
}

/// The parameters are the only variables which are not from this method, or which have values from the start.
pub fn clean(context: &mut Context, graph: &mut Graph, parameters: Range<VarId>) {
    use_this(context, graph);
    remove_unused(context, graph);
    join_copies(context, graph, &parameters);
    remove_unused(context, graph);
    join_ends(graph);
    renumber(context, graph, parameters.end);
}

/// Moves values which variables get on all ways to a node to its start.
pub fn join_ends(graph: &mut Graph) {
    let is_reachable = graph.is_reachable();
    let mut before: Vec<Vec<usize>> = vec![Vec::new(); graph.nodes.len()];
    for (index, node) in graph.nodes.iter().enumerate().filter(|(n, _)| is_reachable[*n]) {
        node.end.targets().into_iter().for_each(|t| before[t].push(index));
    }
    for index in 0..graph.nodes.len() {
        if before[index].len() < 2 {
            continue;
        }
        let scope = graph.nodes[index].scope;
        let is_end = |n: usize| graph.nodes[n].scope == scope && matches!(graph.nodes[n].end, crate::decompile::stack::End::Jump(_));
        // Nodes without statements are skipped.
        let last_of = |mut node: usize| {
            while graph.nodes[node].statements.is_empty()
                && let [only] = before[node][..]
                && is_end(only)
                && is_end(node)
                && only != index
            {
                node = only;
            }
            node
        };
        let before: Vec<usize> = before[index].iter().map(|n| last_of(*n)).collect();
        if !before.iter().all(|n| is_end(*n) && *n != index) {
            continue;
        }
        while let Some(last) = graph.nodes[before[0]].statements.last().cloned() {
            let is_value = variable_assignment(&last).is_some_and(|(_, value)| is_pure(value));
            if !is_value || !before.iter().all(|n| graph.nodes[*n].statements.last() == Some(&last)) {
                break;
            }
            for &node in &before {
                graph.nodes[node].statements.pop();
            }
            graph.nodes[index].statements.insert(0, last);
        }
    }
}

/// Uses `this` instead of variables which are always the same.
pub fn use_this(context: &Context, graph: &mut Graph) {
    let usages = graph.usages(context.variables.len());
    let mut count: HashMap<VarId, u32> = HashMap::new();
    for (variable, value) in graph.nodes.iter().flat_map(|n| &n.statements).filter_map(variable_assignment) {
        if *value == Expr::This {
            *count.entry(variable).or_default() += 1;
        }
    }
    // Nothing copies a whole state machine.
    let is_machine = crate::decompile::machines::is_async(context.code, &context.owner);
    let is_copy = |variable: VarId| !is_machine && context.code.is_value_type(&context.variables[variable as usize].var_type);
    let is_same = |variable: VarId, count: u32| {
        let usage = &usages[variable as usize];
        usage.writes == count && !usage.has_address && !is_copy(variable)
    };
    count.retain(|variable, count| is_same(*variable, *count));
    if count.is_empty() {
        return;
    }
    for node in &mut graph.nodes {
        node.statements.retain(|s| variable_assignment(s).is_none_or(|(v, _)| !count.contains_key(&v)));
    }
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| {
            if matches!(part, Expr::Variable(variable) if count.contains_key(variable)) {
                *part = Expr::This;
            }
        });
    });
}

/// Whether nothing is missing without an expression whose value is not used. Constructors of structures only set fields here.
pub fn is_removable(context: &Context, value: &Expr) -> bool {
    match value {
        Expr::New(method, arguments, members) if context.code.is_value_type(&method.owner) => {
            arguments.iter().all(|a| is_removable(context, a))
                && members.iter().all(|m| matches!(m, Initializer::Member(_, value) if is_removable(context, value)))
        }
        value => is_pure(value),
    }
}

/// Removes assignments to variables which nothing with an effect needs.
pub fn remove_unused(context: &Context, graph: &mut Graph) {
    let is_reachable = graph.is_reachable();
    remove_unused_in(context, graph, &is_reachable);
}

/// The same with the nodes that count. Handlers cannot be reached before the `try` statements are added.
pub fn remove_unused_in(context: &Context, graph: &mut Graph, is_reachable: &[bool]) {
    let count = context.variables.len();
    let mut sources: HashMap<VarId, Vec<VarId>> = HashMap::new();
    let mut open: Vec<VarId> = Vec::new();
    for (node, _) in graph.nodes.iter().zip(is_reachable).filter(|(_, r)| **r) {
        for statement in &node.statements {
            match variable_assignment(statement) {
                Some((variable, value)) => {
                    let mut needed = Vec::new();
                    read(value, &mut |v| needed.push(v));
                    if is_removable(context, value) {
                        sources.entry(variable).or_default().extend(needed);
                    } else {
                        open.extend(needed);
                    }
                }
                None => statement.expressions(&mut |e| read(e, &mut |v| open.push(v))),
            }
        }
        if let Some(value) = node.end.expression() {
            read(value, &mut |v| open.push(v));
        }
    }
    let mut is_used = vec![false; count];
    while let Some(variable) = open.pop() {
        if !std::mem::replace(&mut is_used[variable as usize], true)
            && let Some(more) = sources.get(&variable)
        {
            open.extend(more);
        }
    }
    for node in &mut graph.nodes {
        node.statements = std::mem::take(&mut node.statements)
            .into_iter()
            .filter_map(|statement| match variable_assignment(&statement) {
                Some((variable, _)) if !is_used[variable as usize] => {
                    let Stmt::Expr(Expr::Assign(_, _, value)) = statement else { return None };
                    (!is_removable(context, &value)).then(|| Stmt::Expr(*value))
                }
                Some((variable, value)) if *value == Expr::Variable(variable) => None,
                _ => Some(statement),
            })
            .collect();
    }
}

/// The variables of the handlers, which get their values from the program itself
fn exceptions(graph: &Graph) -> HashSet<VarId> {
    let handlers = graph.nodes.iter().filter_map(|n| if let End::Try(_, handlers) = &n.end { Some(handlers) } else { None });
    let variable = |h: &Handler| match h.kind {
        HandlerKind::Catch(_, variable) | HandlerKind::Filter(_, variable) => Some(variable),
        _ => None,
    };
    handlers.flatten().filter_map(variable).collect()
}

/// The variables which are needed after each node, and those which the handlers around each scope need
fn find_live(context: &Context, graph: &Graph, count: usize) -> (Vec<Bits>, Vec<Bits>) {
    let words = count.div_ceil(64);
    // The first nodes of the handlers for each scope
    let mut handlers: Vec<Vec<usize>> = vec![Vec::new(); graph.scopes.len()];
    for node in &graph.nodes {
        if let End::Try(body, list) = &node.end {
            handlers[graph.nodes[*body].scope].extend(list.iter().map(|h| h.start));
        }
    }
    let mut protected = vec![vec![0; words]; graph.scopes.len()];
    let mut starts: Vec<Bits> = vec![vec![0; words]; graph.nodes.len()];
    let mut ends = starts.clone();
    let mut has_changed = true;
    while has_changed {
        has_changed = false;
        for scope in 0..graph.scopes.len() {
            let mut around = Some(scope);
            while let Some(current) = around {
                for &start in &handlers[current] {
                    protected[scope].iter_mut().zip(&starts[start]).for_each(|(a, b): (&mut u64, &u64)| *a |= b);
                }
                around = (current != 0).then(|| graph.scopes[current]);
            }
        }
        for index in (0..graph.nodes.len()).rev() {
            let node = &graph.nodes[index];
            let mut live = vec![0; words];
            // The handlers only follow something in the body.
            let targets = if let End::Try(body, _) = &node.end { vec![*body] } else { node.end.targets() };
            for target in targets {
                live.iter_mut().zip(&starts[target]).for_each(|(a, b)| *a |= b);
            }
            ends[index] = live.clone();
            walk(context, node, &mut live, &protected[node.scope], &mut |_, _| {});
            if live != starts[index] {
                starts[index] = live;
                has_changed = true;
            }
        }
    }
    (ends, protected)
}

/// Whether an expression has a value in any case, so that no handler is entered
fn is_safe(context: &Context, value: &Expr) -> bool {
    let is_safe = |value: &Expr| is_safe(context, value);
    match value {
        Expr::Variable(_) | Expr::Constant(_) | Expr::Default(_) | Expr::This | Expr::Enum(..) => true,
        Expr::Field(Some(inner), _) => context.code.is_value_type(&context.type_of(inner)) && is_safe(inner),
        Expr::Unary(_, inner) => is_safe(inner),
        Expr::Cast(Type::Primitive(_), inner) => matches!(context.type_of(inner), Type::Primitive(_)) && is_safe(inner),
        Expr::Binary(op, a, b) => !matches!(op, BinaryOp::Divide | BinaryOp::Remainder) && is_safe(a) && is_safe(b),
        Expr::Conditional(a, b, c) => is_safe(a) && is_safe(b) && is_safe(c),
        Expr::Assign(None, target, value) => is_safe(target) && is_safe(value),
        _ => false,
    }
}

/// Goes through the statements of a node from the end. The function gets each changed variable and what is needed after it.
fn walk(context: &Context, node: &crate::decompile::stack::Node, live: &mut Bits, protected: &Bits, action: &mut dyn FnMut(&Stmt, &Bits)) {
    let is_protected = protected.iter().any(|w| *w != 0);
    let protect = |live: &mut Bits| live.iter_mut().zip(protected).for_each(|(a, b)| *a |= b);
    if let Some(value) = node.end.expression() {
        if is_protected && !is_safe(context, value) {
            protect(live);
        }
        read(value, &mut |v| put(live, v, true));
    }
    for statement in node.statements.iter().rev() {
        let is_safe = !is_protected || matches!(statement, Stmt::Expr(value) if is_safe(context, value));
        // The value is assigned after everything which can go wrong.
        action(statement, live);
        if let Some((variable, _)) = variable_assignment(statement) {
            put(live, variable, false);
        }
        if !is_safe {
            protect(live);
        }
        statement.expressions(&mut |e| read(e, &mut |v| put(live, v, true)));
    }
}

/// Uses one variable for both sides of `a = b`, if they are never needed at the same time with different values.
fn join_copies(context: &mut Context, graph: &mut Graph, parameters: &Range<VarId>) {
    let count = context.variables.len();
    let mut copies = Vec::new();
    for node in &graph.nodes {
        for statement in &node.statements {
            if let Some((a, Expr::Variable(b))) = variable_assignment(statement)
                && a != *b
            {
                copies.push((a, *b));
            }
        }
    }
    if copies.is_empty() {
        return;
    }
    let fixed = exceptions(graph);
    copies.retain(|(a, b)| !fixed.contains(a) && !fixed.contains(b));
    let interesting: HashSet<VarId> = copies.iter().flat_map(|(a, b)| [*a, *b]).collect();
    let (ends, protected) = find_live(context, graph, count);
    let start_end = ends[0].clone();
    let mut conflicts: HashMap<VarId, HashSet<VarId>> = HashMap::new();
    let list: Vec<VarId> = {
        let mut list: Vec<VarId> = interesting.iter().copied().collect();
        list.sort_unstable();
        list
    };
    for (node, end) in graph.nodes.iter().zip(ends) {
        let mut live = end;
        walk(context, node, &mut live, &protected[node.scope], &mut |statement, live| {
            let Some((changed, value)) = variable_assignment(statement) else { return };
            if !interesting.contains(&changed) {
                return;
            }
            for &other in &list {
                if other != changed && get(live, other) && *value != Expr::Variable(other) {
                    conflicts.entry(changed).or_default().insert(other);
                    conflicts.entry(other).or_default().insert(changed);
                }
            }
        });
    }
    // Parameters have their values from the start.
    let start = {
        let mut live = start_end;
        walk(context, &graph.nodes[0], &mut live, &protected[0], &mut |_, _| {});
        live
    };
    for &a in list.iter().filter(|v| parameters.contains(v) && get(&start, **v)) {
        for &b in list.iter().filter(|v| **v != a && get(&start, **v)) {
            conflicts.entry(a).or_default().insert(b);
            conflicts.entry(b).or_default().insert(a);
        }
    }
    let mut parent: HashMap<VarId, VarId> = HashMap::new();
    fn root(parent: &HashMap<VarId, VarId>, mut variable: VarId) -> VarId {
        while let Some(&next) = parent.get(&variable) {
            variable = next;
        }
        variable
    }
    for (a, b) in copies {
        let (a, b) = (root(&parent, a), root(&parent, b));
        if a == b || conflicts.get(&a).is_some_and(|c| c.contains(&b)) {
            continue;
        }
        if context.variables[a as usize].var_type != context.variables[b as usize].var_type {
            continue;
        }
        // Parameters stay what they are.
        let (keep, gone) = if parameters.contains(&b) || !parameters.contains(&a) && b < a { (b, a) } else { (a, b) };
        if parameters.contains(&gone) {
            continue;
        }
        parent.insert(gone, keep);
        let moved = conflicts.remove(&gone).unwrap_or_default();
        for &other in &moved {
            if let Some(list) = conflicts.get_mut(&other) {
                list.remove(&gone);
                list.insert(keep);
            }
        }
        conflicts.entry(keep).or_default().extend(moved);
    }
    if parent.is_empty() {
        return;
    }
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| {
            if let Expr::Variable(variable) = part {
                *variable = root(&parent, *variable);
            }
        });
    });
}

/// Removes the variables which are not used any more.
fn renumber(context: &mut Context, graph: &mut Graph, fixed: VarId) {
    let mut used: Vec<bool> = (0..context.variables.len() as VarId).map(|v| v < fixed).collect();
    graph.expressions_mut(&mut |value| {
        value.visit(&mut |part| {
            if let Expr::Variable(variable) = part {
                used[*variable as usize] = true;
            }
        });
    });
    exceptions(graph).into_iter().for_each(|v| used[v as usize] = true);
    let mut number = vec![0; used.len()];
    let mut next = 0;
    for (index, is_used) in used.iter().enumerate() {
        number[index] = next;
        next += VarId::from(*is_used);
    }
    let mut index = 0;
    context.variables.retain(|_| {
        index += 1;
        used[index - 1]
    });
    for node in &mut graph.nodes {
        let End::Try(_, handlers) = &mut node.end else { continue };
        for handler in handlers {
            if let HandlerKind::Catch(_, variable) | HandlerKind::Filter(_, variable) = &mut handler.kind {
                *variable = number[*variable as usize];
            }
        }
    }
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| {
            if let Expr::Variable(variable) = part {
                *variable = number[*variable as usize];
            }
        });
    });
}
