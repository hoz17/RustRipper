//! `await` is not possible in the handlers of the virtual machine. The compiler keeps the exception in a field and puts the code of
//! `catch` and `finally` after the `try` statement. Here it is put back.

use std::collections::{HashMap, HashSet};

use super::flow::variable_assignment;
use super::machines::evaluate_with;
use super::stack::{End, Graph, Handler, HandlerKind, Node, NodeId};
use super::types::Context;
use crate::ast::*;
use crate::model::*;

pub fn restore_handlers(context: &Context, graph: &mut Graph) {
    let mut places = Vec::new();
    // Inner statements have to be restored before the outer ones.
    let mut order: Vec<NodeId> = (0..graph.nodes.len()).filter(|&n| matches!(graph.nodes[n].end, End::Try(..))).collect();
    let depth = |graph: &Graph, n: NodeId| {
        let mut scope = graph.nodes[n].scope;
        (0..graph.scopes.len())
            .take_while(|_| {
                scope != 0 && {
                    scope = graph.scopes[scope];
                    true
                }
            })
            .count()
    };
    order.sort_by_key(|&n| std::cmp::Reverse(depth(graph, n)));
    for index in order {
        if graph.is_reachable()[index] {
            restore(context, graph, index, &mut places);
        }
    }
    // Numbers which are only written are not needed any more.
    for place in places {
        let mut reads = 0;
        let mut count = |value: &Expr| {
            value.visit(&mut |part| {
                reads += i32::from(is_same(part, &place));
                if let Expr::Assign(None, target, _) = part {
                    reads -= i32::from(is_same(target, &place));
                }
            });
        };
        let is_reachable = graph.is_reachable();
        for (node, _) in graph.nodes.iter().zip(is_reachable).filter(|(_, r)| *r) {
            node.statements.iter().for_each(|s| s.expressions(&mut count));
            if let Some(value) = node.end.expression() {
                count(value);
            }
        }
        if reads == 0 {
            for node in &mut graph.nodes {
                node.statements.retain(|s| !is_write(s, &place));
            }
        }
    }
}

fn is_same(a: &Expr, b: &Expr) -> bool {
    match (a, b) {
        (Expr::Field(x, f), Expr::Field(y, g)) => f.name == g.name && x == y,
        (Expr::Variable(x), Expr::Variable(y)) => x == y,
        _ => false,
    }
}

/// The place and the value which a statement writes to a field or variable
fn write(statement: &Stmt) -> Option<(&Expr, &Expr)> {
    match statement {
        Stmt::Expr(Expr::Assign(None, target, value)) if matches!(**target, Expr::Field(..) | Expr::Variable(_)) => Some((target, value)),
        _ => None,
    }
}

fn is_write(statement: &Stmt, place: &Expr) -> bool {
    write(statement).is_some_and(|(target, value)| is_same(target, place) && value.as_int().is_some())
}

/// What the only node of a handler keeps for later
struct Kept {
    /// The place of the exception
    exception: Option<Expr>,
    /// The place and the number which shows that the handler has to be run
    number: Option<(Expr, i64)>,
    next: NodeId,
}

fn kept(graph: &Graph, start: NodeId, exception: VarId) -> Option<Kept> {
    let mut index = start;
    let mut copies = vec![exception];
    let mut result = Kept { exception: None, number: None, next: 0 };
    loop {
        let node = &graph.nodes[index];
        for statement in &node.statements {
            let (target, value) = write(statement)?;
            match value {
                Expr::Variable(v) if copies.contains(v) => {
                    if let Expr::Variable(copy) = target {
                        copies.push(*copy);
                    }
                    result.exception = Some(target.clone());
                }
                Expr::Cast(_, inner) if matches!(**inner, Expr::Variable(v) if copies.contains(&v)) => {
                    result.exception = Some(target.clone());
                }
                value => result.number = Some((target.clone(), value.as_int()?)),
            }
        }
        let End::Jump(next) = node.end else { return None };
        if graph.nodes[next].scope != node.scope {
            result.next = next;
            return Some(result);
        }
        if next == index {
            return None;
        }
        index = next;
    }
}

/// Follows the code after a `try` statement for a number in a place.
fn follow(graph: &Graph, start: NodeId, place: &Expr, number: i64) -> Option<NodeId> {
    let mut index = start;
    let mut known: HashMap<VarId, i64> = HashMap::new();
    let mut has_found = false;
    for _ in 0..50 {
        let node = &graph.nodes[index];
        for statement in &node.statements {
            let Some((target, value)) = write(statement) else { return has_found.then_some(index) };
            let lookup = |e: &Expr| match e {
                e if is_same(e, place) => Some(number),
                Expr::Variable(v) => known.get(v).copied(),
                _ => None,
            };
            let found = evaluate_with(value, &lookup);
            match (target, found) {
                (Expr::Variable(v), Some(found)) => {
                    known.insert(*v, found);
                }
                // The exception is not needed any more.
                (Expr::Field(..), _) if matches!(value, Expr::Constant(Constant::Null)) => {}
                _ => return has_found.then_some(index),
            }
        }
        let lookup = |e: &Expr| match e {
            e if is_same(e, place) => Some(number),
            Expr::Variable(v) => known.get(v).copied(),
            _ => None,
        };
        index = match &node.end {
            End::Jump(next) if graph.nodes[*next].scope == node.scope => *next,
            End::Branch(condition, yes, no) => match evaluate_with(condition, &lookup) {
                Some(value) => {
                    has_found = true;
                    if value != 0 { *yes } else { *no }
                }
                None => return has_found.then_some(index),
            },
            End::Switch(value, cases, other) => match evaluate_with(value, &lookup) {
                Some(value) => {
                    has_found = true;
                    cases.iter().find(|(label, _)| label.as_int() == Some(value)).map_or(*other, |c| c.1)
                }
                None => return has_found.then_some(index),
            },
            _ => return has_found.then_some(index),
        };
    }
    None
}

/// All nodes to which the code leads, without going through some of them
fn reachable(graph: &Graph, start: NodeId, without: &[NodeId]) -> HashSet<NodeId> {
    let mut result = HashSet::from([start]);
    let mut open = vec![start];
    while let Some(node) = open.pop() {
        for target in graph.nodes[node].end.targets() {
            if !without.contains(&target) && result.insert(target) {
                open.push(target);
            }
        }
    }
    result
}

/// Puts nodes into a new scope inside of another one.
fn move_nodes(graph: &mut Graph, nodes: &HashSet<NodeId>, outer: usize) -> usize {
    let new = graph.scopes.len();
    graph.scopes.push(outer);
    let mut inner = HashSet::new();
    for &node in nodes {
        // The scope directly in the outer one
        let mut scope = graph.nodes[node].scope;
        while scope != 0 && scope != outer && graph.scopes[scope] != outer {
            scope = graph.scopes[scope];
        }
        if scope == outer {
            graph.nodes[node].scope = new;
        } else if graph.scopes[scope] == outer {
            inner.insert(scope);
        }
    }
    for scope in inner.into_iter().filter(|&s| s != new) {
        graph.scopes[scope] = new;
    }
    new
}

/// Whether a node or the next one throws an exception again which was kept
fn throws_again(graph: &Graph, start: NodeId) -> bool {
    let mut index = start;
    for _ in 0..4 {
        let node = &graph.nodes[index];
        let mut found = false;
        let mut visit = |value: &Expr| {
            value.visit(&mut |part| {
                if let Expr::Call(Some(target), method, _) = part {
                    let is_captured = matches!(&**target, Expr::Call(_, capture, _) if &*capture.name == "Capture");
                    found |= &*method.name == "Throw" && is_captured;
                }
            });
        };
        node.statements.iter().for_each(|s| s.expressions(&mut visit));
        if found {
            return true;
        }
        match &node.end {
            End::Jump(next) => index = *next,
            // `if (exception == null) throw obj;`
            End::Branch(_, yes, no) => {
                let throws = |n: NodeId| matches!(graph.nodes[n].end, End::Throw(Some(_))) && graph.nodes[n].statements.is_empty();
                index = if throws(*yes) {
                    *no
                } else if throws(*no) {
                    *yes
                } else {
                    return false;
                };
            }
            _ => return false,
        }
    }
    false
}

/// The node which checks whether there was an exception, the statement where the check begins and where the code goes on without one
fn find_check(graph: &Graph, start: NodeId, place: &Expr) -> Option<(NodeId, usize, NodeId)> {
    let mut nodes: Vec<NodeId> = reachable(graph, start, &[]).into_iter().collect();
    nodes.sort_unstable();
    nodes.into_iter().find_map(|index| {
        let node = &graph.nodes[index];
        let End::Branch(condition, yes, no) = &node.end else { return None };
        let copy = node.statements.last().and_then(variable_assignment).filter(|(_, value)| is_same(value, place)).map(|(v, _)| v);
        let is_exception = |e: &Expr| is_same(e, place) || matches!(e, Expr::Variable(v) if Some(*v) == copy);
        let (there, next) = match condition {
            Expr::Binary(BinaryOp::NotEqual, a, b) if is_exception(a) && **b == Expr::NULL => (*yes, *no),
            Expr::Binary(BinaryOp::Equal, a, b) if is_exception(a) && **b == Expr::NULL => (*no, *yes),
            _ => return None,
        };
        throws_again(graph, there).then_some((index, node.statements.len() - usize::from(copy.is_some()), next))
    })
}

fn restore(context: &Context, graph: &mut Graph, index: NodeId, places: &mut Vec<Expr>) {
    let End::Try(body, handlers) = graph.nodes[index].end.clone() else { return };
    let outer = graph.nodes[index].scope;
    let inside = graph.nodes[body].scope;
    for (position, handler) in handlers.iter().enumerate() {
        let HandlerKind::Catch(of, exception) = &handler.kind else { continue };
        let Some(kept) = kept(graph, handler.start, *exception) else { continue };
        let is_object = *of == Type::OBJECT || context.code.is(of, "System", "Object");
        let check = kept.exception.as_ref().filter(|_| is_object && kept.number.is_none());
        if let Some((check, first, next)) = check.and_then(|place| find_check(graph, kept.next, place)) {
            // The code between the `try` statement and the check is the `finally` block.
            let end = graph.nodes.len();
            let node = &mut graph.nodes[check];
            node.statements.truncate(first);
            node.end = End::Jump(end);
            let offset = node.offset;
            graph.nodes.push(Node { statements: Vec::new(), end: End::EndFinally, offset, scope: outer });
            let members = reachable(graph, kept.next, &[]);
            move_nodes(graph, &members, outer);
            // The number shows where the code goes on.
            let is_inside: Vec<bool> = (0..end).map(|n| graph.is_within(graph.nodes[n].scope, inside)).collect();
            for exit in (0..end).filter(|&n| is_inside[n]) {
                if !graph.nodes[exit].end.targets().contains(&kept.next) {
                    continue;
                }
                let number = graph.nodes[exit]
                    .statements
                    .iter()
                    .rev()
                    .find_map(|s| write(s).and_then(|(place, value)| Some((place.clone(), value.as_int()?))));
                let mut target = next;
                if let Some((place, number)) = number
                    && let Some(found) = follow(graph, next, &place, number)
                {
                    target = found;
                    places.push(place);
                } else if let Some((place, found)) = first_number(graph, index, next) {
                    target = found;
                    places.push(place);
                }
                graph.nodes[exit].end.targets_mut().into_iter().filter(|t| **t == kept.next).for_each(|t| *t = target);
            }
            let mut handlers = handlers;
            handlers[position] = Handler { start: kept.next, kind: HandlerKind::Finally };
            graph.nodes[index].end = End::Try(body, handlers);
            return;
        }
        // The code of the handler is run if the number has a value.
        let Some((place, number)) = kept.number else { continue };
        let (Some(start), Some(rest)) = (follow(graph, kept.next, &place, number), follow(graph, kept.next, &place, 0)) else { continue };
        if start == rest {
            continue;
        }
        // Other handlers which do not set the number also go on after the statement.
        let mut scopes = vec![inside];
        for other in handlers.iter().filter(|other| other.start != handler.start) {
            let is_numbered = match &other.kind {
                HandlerKind::Catch(_, exception) | HandlerKind::Filter(_, exception) => {
                    self::kept(graph, other.start, *exception).is_some_and(|k| k.number.is_some())
                }
                _ => true,
            };
            if !is_numbered {
                scopes.push(graph.nodes[other.start].scope);
            }
        }
        let is_inside: Vec<bool> = graph.nodes.iter().map(|n| scopes.iter().any(|&scope| graph.is_within(n.scope, scope))).collect();
        for exit in (0..graph.nodes.len()).filter(|&n| is_inside[n]) {
            graph.nodes[exit].end.targets_mut().into_iter().filter(|t| **t == kept.next).for_each(|t| *t = rest);
        }
        let others = reachable(graph, rest, &[]);
        let members: HashSet<NodeId> = reachable(graph, start, &[rest]).into_iter().filter(|n| !others.contains(n)).collect();
        let first = &mut graph.nodes[handler.start];
        first.statements.clear();
        first.end = End::Jump(if members.contains(&start) { start } else { rest });
        let scope = first.scope;
        let new = move_nodes(graph, &members, outer);
        graph.nodes.iter_mut().filter(|n| n.scope == new).for_each(|n| n.scope = scope);
        graph.scopes.iter_mut().filter(|s| **s == new).for_each(|s| *s = scope);
        places.push(place);
        if let Some(place) = kept.exception {
            use_exception(graph, &members, &place, *exception);
        }
    }
}

/// The place of the number which has not been changed since it was set to 0 in front of the `try` statement, and where it leads
fn first_number(graph: &Graph, index: NodeId, next: NodeId) -> Option<(Expr, NodeId)> {
    let mut before = vec![index];
    before.extend((0..graph.nodes.len()).filter(|&n| graph.nodes[n].end.targets() == [index]));
    before.into_iter().find_map(|n| {
        let is_zero = |s: &&Stmt| write(s).is_some_and(|(_, v)| v.as_int() == Some(0));
        graph.nodes[n].statements.iter().rev().filter(is_zero).find_map(|s| {
            let (place, _) = write(s)?;
            Some((place.clone(), follow(graph, next, place, 0)?))
        })
    })
}

/// Replaces the place of the exception with the variable of the handler and restores `throw;`.
fn use_exception(graph: &mut Graph, members: &HashSet<NodeId>, place: &Expr, exception: VarId) {
    for &index in members {
        let node = &graph.nodes[index];
        let is_copy = |s: &Stmt| {
            variable_assignment(s).is_some_and(|(_, value)| match value {
                Expr::As(inner, _) | Expr::Cast(_, inner) => is_same(inner, place),
                value => is_same(value, place),
            })
        };
        if let Some(position) = node.statements.iter().position(is_copy)
            && matches!(node.end, End::Branch(..))
            && throws_again(graph, index)
        {
            let node = &mut graph.nodes[index];
            node.statements.truncate(position);
            node.end = End::Throw(None);
        }
    }
    for &index in members {
        let node = &mut graph.nodes[index];
        let mut replace = |value: &mut Expr| {
            value.transform(&mut |part| {
                if is_same(part, place) {
                    *part = Expr::Variable(exception);
                }
            });
        };
        node.statements.iter_mut().for_each(|s| s.expressions_mut(&mut replace));
        if let Some(value) = node.end.expression_mut() {
            replace(value);
        }
        node.statements.retain(|s| !matches!(s, Stmt::Expr(Expr::Assign(None, target, _)) if **target == Expr::Variable(exception)));
    }
}
