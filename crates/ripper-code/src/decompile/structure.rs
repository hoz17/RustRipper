//! Turns the nodes of a method into nested statements.

use std::collections::{HashMap, HashSet};

use super::stack::{End, Graph, HandlerKind, NodeId, is_pure, uses_variable};
use super::types::negate;
use crate::ast::*;

const NONE: usize = usize::MAX;

struct Loop {
    /// The nodes from which the start can be reached again without leaving the loop
    members: HashSet<NodeId>,
    /// Where the code goes on after the loop
    exit: Option<NodeId>,
    /// The only node which jumps back, if it is a part of the head of the statement
    latch: Option<(NodeId, Latch)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Latch {
    /// `do { … } while (…)`
    Condition,
    /// The last part of `for`
    Step,
}

/// Where the statements at the end of a block and special jumps lead
#[derive(Clone, Copy, Default)]
struct Place {
    next: Option<NodeId>,
    break_to: Option<NodeId>,
    continue_to: Option<NodeId>,
}

struct Structurer<'a> {
    graph: &'a mut Graph,
    /// The position of each node in an order in which nodes come after those which lead to them
    order: Vec<usize>,
    /// The nodes which are written after a node, or in it
    children: Vec<Vec<NodeId>>,
    /// How many different nodes lead forward to each node
    sources: Vec<u32>,
    loops: Vec<Option<Loop>>,
    /// The labels to which something jumps
    labels: HashSet<u32>,
    /// Where `continue` leads in the loops around the place
    latches: Vec<NodeId>,
    depth: usize,
}

/// Marks the labels at the end of a loop, which are not those in front of its first statement.
const LOOP_END: u32 = 1 << 31;

/// Creates the statements of a method. Returns nothing if the code is nested too deeply.
pub fn structure(graph: &mut Graph) -> Option<Block> {
    join_finally_ends(graph);
    let count = graph.nodes.len();
    let (order, sorted) = sort(graph);
    let mut predecessors = vec![Vec::new(); count];
    for &index in &sorted {
        let mut targets = graph.nodes[index].end.targets();
        targets.sort_unstable();
        targets.dedup();
        for target in targets {
            predecessors[target].push(index);
        }
    }
    let dominators = dominators(&order, &sorted, &predecessors);
    let dominates = |a: NodeId, mut b: NodeId| {
        while b != NONE && order[b] > order[a] {
            b = dominators[b];
        }
        a == b
    };
    let mut loops: Vec<Option<Loop>> = (0..count).map(|_| None).collect();
    let mut sources = vec![0; count];
    for &index in &sorted {
        let (back, forward): (Vec<NodeId>, Vec<NodeId>) =
            predecessors[index].iter().partition(|&&p| order[p] >= order[index] && dominates(index, p));
        sources[index] = forward.len() as u32;
        if back.is_empty() {
            continue;
        }
        let mut members = HashSet::from([index]);
        let mut open = back.clone();
        while let Some(node) = open.pop() {
            if members.insert(node) {
                open.extend(&predecessors[node]);
                // Handlers belong to the loop if the code which they protect does.
                if let End::Try(..) = graph.nodes[node].end {
                    open.extend(graph.nodes[node].end.targets().into_iter().filter(|&t| dominates(index, t)));
                }
            }
        }
        members.retain(|&m| dominates(index, m));
        loops[index] = Some(Loop { members, exit: None, latch: (back.len() == 1).then_some((back[0], Latch::Condition)) });
    }
    // Everything after a `try` statement is placed after it, also if only one part of it leads there.
    let mut parents = dominators.clone();
    for &index in &sorted {
        let mut parent = parents[index];
        while parent != NONE && !graph.is_within(graph.nodes[index].scope, graph.nodes[parent].scope) {
            parent = dominators[parent];
        }
        parents[index] = parent;
    }
    let mut children = vec![Vec::new(); count];
    for &index in &sorted {
        if parents[index] != NONE {
            children[parents[index]].push(index);
        }
    }
    let mut structurer = Structurer { graph, order, children, sources, loops, labels: HashSet::new(), latches: Vec::new(), depth: 0 };
    for &index in &sorted {
        structurer.find_exit(index, &sorted);
    }
    let mut block = Vec::new();
    let is_complete = structurer.tree(0, Place::default(), &mut block);
    if !is_complete {
        return None;
    }
    remove_labels(&mut block, &structurer.labels);
    remove_last_return(&mut block);
    Some(block)
}

/// Every `finally` block gets a single end.
fn join_finally_ends(graph: &mut Graph) {
    for scope in 0..graph.scopes.len() {
        let ends: Vec<NodeId> =
            (0..graph.nodes.len()).filter(|&n| graph.nodes[n].scope == scope && matches!(graph.nodes[n].end, End::EndFinally)).collect();
        if ends.len() < 2 {
            continue;
        }
        let end = graph.nodes.len();
        let offset = graph.nodes[ends[ends.len() - 1]].offset;
        graph.nodes.push(super::stack::Node { statements: Vec::new(), end: End::EndFinally, offset, scope });
        ends.into_iter().for_each(|n| graph.nodes[n].end = End::Jump(end));
    }
}

/// Sorts the nodes so that all of them come after those which lead to them, except in loops.
fn sort(graph: &Graph) -> (Vec<usize>, Vec<NodeId>) {
    let count = graph.nodes.len();
    let mut is_visited = vec![false; count];
    let mut result = Vec::new();
    // The targets which come later in the code are visited first, so that they are placed behind the others.
    let targets = |index: NodeId| {
        let mut targets = graph.nodes[index].end.targets();
        targets.sort_by_key(|&t| std::cmp::Reverse(graph.nodes[t].offset));
        targets
    };
    let mut open = vec![(0, targets(0), 0)];
    is_visited[0] = true;
    while let Some((index, list, position)) = open.last_mut() {
        if let Some(&target) = list.get(*position) {
            *position += 1;
            if !std::mem::replace(&mut is_visited[target], true) {
                let list = targets(target);
                open.push((target, list, 0));
            }
        } else {
            result.push(*index);
            open.pop();
        }
    }
    result.reverse();
    let mut order = vec![usize::MAX; count];
    result.iter().enumerate().for_each(|(position, &node)| order[node] = position);
    (order, result)
}

fn dominators(order: &[usize], sorted: &[NodeId], predecessors: &[Vec<NodeId>]) -> Vec<NodeId> {
    let mut result = vec![NONE; order.len()];
    result[0] = 0;
    loop {
        let mut has_changed = false;
        for &index in &sorted[1..] {
            let mut new = NONE;
            for &predecessor in &predecessors[index] {
                if result[predecessor] == NONE {
                    continue;
                }
                new = if new == NONE {
                    predecessor
                } else {
                    let (mut a, mut b) = (new, predecessor);
                    while a != b {
                        while order[a] > order[b] {
                            a = result[a];
                        }
                        while order[b] > order[a] {
                            b = result[b];
                        }
                    }
                    a
                };
            }
            if new != result[index] {
                result[index] = new;
                has_changed = true;
            }
        }
        if !has_changed {
            break;
        }
    }
    result[0] = NONE;
    result
}

impl Structurer<'_> {
    fn label(&self, node: NodeId) -> u32 {
        // Several nodes can have the same place in the code.
        (self.graph.nodes[node].offset | (node as u32) << 20) & !LOOP_END
    }

    /// All nodes which are placed below a node
    fn below(&self, node: NodeId) -> Vec<NodeId> {
        let mut result = vec![node];
        let mut position = 0;
        while position < result.len() {
            result.extend(&self.children[result[position]]);
            position += 1;
        }
        result
    }

    /// Finds out where the code goes on after a loop.
    fn find_exit(&mut self, start: NodeId, sorted: &[NodeId]) {
        let Some(this) = &self.loops[start] else { return };
        let nodes = &self.graph.nodes;
        let is_simple = |n: NodeId| nodes[n].scope == nodes[start].scope;
        let mut exits: Vec<NodeId> = Vec::new();
        for &index in sorted {
            if !this.members.contains(&index)
                && nodes.iter().enumerate().any(|(n, node)| this.members.contains(&n) && node.end.targets().contains(&index))
            {
                exits.push(index);
            }
        }
        let out_of = |n: NodeId| match nodes[n].end {
            End::Branch(_, a, b) if this.members.contains(&a) != this.members.contains(&b) => {
                Some(if this.members.contains(&a) { b } else { a })
            }
            _ => None,
        };
        // `do … while` has the condition at the end, `while` at the start.
        let mut latch = this.latch.filter(|(n, _)| is_simple(*n) && *n != start);
        let latch_exit = latch.and_then(|(n, _)| if nodes[n].end.targets().contains(&start) { out_of(n) } else { None });
        let head_exit = if nodes[start].statements.is_empty() { out_of(start) } else { None };
        let exit = head_exit
            .or(latch_exit)
            .or_else(|| out_of(start))
            // The part which is the last one in the code
            .or_else(|| exits.iter().copied().filter(|&e| !matches!(nodes[e].end, End::Throw(_))).max_by_key(|&e| nodes[e].offset))
            .filter(|&e| self.graph.is_within(nodes[start].scope, nodes[e].scope));
        if let Some((node, kind)) = &mut latch {
            let is_step = match nodes[*node].end {
                End::Jump(_) => {
                    let statements = &nodes[*node].statements;
                    self.sources[*node] > 1
                        && (1..=3).contains(&statements.len())
                        && head_exit.is_some()
                        && statements.iter().all(|s| changed_variable(s).is_some())
                        && statements.iter().any(|s| {
                            nodes[start].end.expression().is_some_and(|c| changed_variable(s).is_some_and(|v| uses_variable(c, v)))
                        })
                }
                _ => false,
            };
            if is_step {
                *kind = Latch::Step;
            } else if latch_exit.is_none() || head_exit.is_some() || latch_exit != exit || !nodes[*node].statements.is_empty() {
                latch = None;
            }
        }
        let is_child = exit.is_some_and(|e| self.below(start).contains(&e));
        // Everything which can only be reached after the loop is placed after it.
        if let Some(exit) = exit.filter(|_| is_child)
            && let Some(old) = self.children.iter().position(|c| c.contains(&exit))
            && old != start
        {
            self.children[old].retain(|&c| c != exit);
            self.children[start].push(exit);
        }
        if let Some(this) = &mut self.loops[start] {
            this.exit = exit;
            this.latch = latch;
        }
    }

    fn jump(&mut self, target: NodeId, place: Place, block: &mut Block) {
        if place.next == Some(target) {
            return;
        }
        let node = &self.graph.nodes[target];
        let is_return = node.statements.is_empty()
            && match &node.end {
                End::Return(None) => true,
                End::Return(Some(value)) => is_pure(value),
                _ => false,
            };
        block.push(if place.break_to == Some(target) {
            Stmt::Break
        } else if place.continue_to == Some(target) {
            Stmt::Continue
        } else if let (true, End::Return(value)) = (is_return, &node.end) {
            Stmt::Return(value.clone())
        } else {
            let label = self.label(target) | if self.latches.contains(&target) { LOOP_END } else { 0 };
            self.labels.insert(label);
            Stmt::Goto(label)
        });
    }

    /// Writes a node and everything that is placed below it. Returns false if there are too many levels.
    fn tree(&mut self, index: NodeId, place: Place, block: &mut Block) -> bool {
        self.depth += 1;
        if self.depth > 400 {
            return false;
        }
        let result = match self.loops[index].take() {
            Some(this) => self.write_loop(index, this, place, block),
            None => {
                let children = self.children[index].clone();
                self.write(index, &children, place, block)
            }
        };
        self.depth -= 1;
        result
    }

    fn write_loop(&mut self, index: NodeId, this: Loop, place: Place, block: &mut Block) -> bool {
        // The exit and everything after it
        let mut after: Vec<NodeId> = Vec::new();
        if let Some(exit) = this.exit {
            let mut reachable = HashSet::from([exit]);
            let mut open = vec![exit];
            while let Some(node) = open.pop() {
                open.extend(self.graph.nodes[node].end.targets().into_iter().filter(|&t| t != index && reachable.insert(t)));
            }
            after = self.children[index].iter().copied().filter(|c| reachable.contains(c) && !this.members.contains(c)).collect();
        }
        let latch = this.latch.map(|(n, _)| n);
        let inner: Vec<NodeId> = self.children[index].iter().copied().filter(|c| !after.contains(c)).collect();
        after.sort_by_key(|&c| self.order[c]);
        let break_to = this.exit.filter(|e| after.contains(e) || place.next == Some(*e)).or(this.exit);
        let continue_to = latch.unwrap_or(index);
        let mut body = Vec::new();
        let inner_place = Place { next: Some(continue_to), break_to, continue_to: Some(continue_to) };
        if let Some(latch) = latch {
            // The latch is written in the head of the statement.
            for list in &mut self.children {
                list.retain(|&c| c != latch);
            }
        }
        let inner = inner.into_iter().filter(|&c| Some(c) != latch).collect::<Vec<_>>();
        self.latches.push(continue_to);
        let is_complete = self.write(index, &inner, inner_place, &mut body);
        self.latches.pop();
        if !is_complete {
            return false;
        }
        body.push(Stmt::Label(self.label(continue_to) | LOOP_END));
        block.push(match this.latch {
            Some((latch, Latch::Condition)) => {
                let node = &self.graph.nodes[latch];
                let End::Branch(condition, yes, _) = &node.end else { return false };
                let condition = if *yes == index { condition.clone() } else { negate(condition.clone()) };
                Stmt::DoWhile(body, condition)
            }
            Some((latch, Latch::Step)) => {
                let steps = self.graph.nodes[latch].statements.iter();
                let steps = steps.filter_map(|s| if let Stmt::Expr(value) = s { Some(value.clone()) } else { None }).collect();
                Stmt::For(Vec::new(), None, steps, body)
            }
            None => Stmt::While(Expr::bool(true), body),
        });
        self.write_after(&after, this.exit, place, block)
    }

    /// Writes the nodes which come after a statement.
    fn write_after(&mut self, nodes: &[NodeId], first: Option<NodeId>, place: Place, block: &mut Block) -> bool {
        if nodes.is_empty() {
            // The statement leads directly to something else.
            if let Some(first) = first {
                self.jump(first, place, block);
            }
            return true;
        }
        if let Some(first) = first.filter(|&f| nodes[0] != f) {
            self.jump(first, Place { next: None, ..place }, block);
        }
        for (position, &node) in nodes.iter().enumerate() {
            let next = nodes.get(position + 1).copied().or(place.next);
            block.push(Stmt::Label(self.label(node)));
            if !self.tree(node, Place { next, ..place }, block) {
                return false;
            }
        }
        true
    }

    /// Writes a node with its children.
    fn write(&mut self, index: NodeId, children: &[NodeId], place: Place, block: &mut Block) -> bool {
        let is_try = matches!(self.graph.nodes[index].end, End::Try(..));
        let targets = self.graph.nodes[index].end.targets();
        // Children which can only be reached from here are written in the statement.
        let is_nested = |c: &NodeId| self.sources[*c] == 1 && targets.contains(c) || is_try && targets.contains(c);
        let mut nested: Vec<NodeId> = children.iter().copied().filter(is_nested).collect();
        let mut after: Vec<NodeId> = children.iter().copied().filter(|c| !nested.contains(c)).collect();
        if !is_try {
            // The scope of what follows can be larger.
            let scope = self.graph.nodes[index].scope;
            let (same, outer): (Vec<NodeId>, Vec<NodeId>) = nested.iter().partition(|&&c| self.graph.nodes[c].scope == scope);
            nested = same;
            after.extend(outer);
        }
        after.sort_by_key(|&c| self.order[c]);
        let inner = Place { next: after.first().copied().or(place.next), ..place };
        block.extend(std::mem::take(&mut self.graph.nodes[index].statements));
        let end = self.graph.nodes[index].end.clone();
        match end {
            End::Jump(target) => {
                if nested.contains(&target) {
                    if !self.tree(target, inner, block) {
                        return false;
                    }
                } else {
                    self.jump(target, inner, block);
                }
            }
            End::Branch(condition, yes, no) => {
                let mut sides = Vec::new();
                for target in [yes, no] {
                    let mut side = Vec::new();
                    if nested.contains(&target) {
                        if !self.tree(target, inner, &mut side) {
                            return false;
                        }
                    } else {
                        self.jump(target, inner, &mut side);
                    }
                    sides.push(side);
                }
                let (no_block, yes_block) = (sides.pop().unwrap_or_default(), sides.pop().unwrap_or_default());
                let is_first = self.graph.nodes[yes].offset <= self.graph.nodes[no].offset;
                push_if(block, condition, yes_block, no_block, is_first);
            }
            End::Switch(value, cases, other) => {
                let follow = inner.next;
                let mut parts: Vec<(Vec<Option<Expr>>, Block)> = Vec::new();
                let mut seen: Vec<NodeId> = Vec::new();
                for (label, target) in cases.into_iter().map(|(l, t)| (Some(l), t)).chain([(None, other)]) {
                    if let Some(position) = seen.iter().position(|&s| s == target) {
                        parts[position].0.push(label);
                        continue;
                    }
                    seen.push(target);
                    parts.push((vec![label], Vec::new()));
                }
                for (part, &target) in parts.iter_mut().zip(&seen) {
                    let place = Place { next: None, break_to: follow, continue_to: inner.continue_to };
                    if nested.contains(&target) {
                        let place = Place { next: follow, ..place };
                        if !self.tree(target, place, &mut part.1) {
                            return false;
                        }
                        if can_complete(&part.1) {
                            part.1.push(Stmt::Break);
                        }
                    } else {
                        self.jump(target, place, &mut part.1);
                        if can_complete(&part.1) {
                            part.1.push(Stmt::Break);
                        }
                    }
                }
                // Nothing happens for all other values.
                parts.retain(|(labels, block)| !(labels.contains(&None) && *block == [Stmt::Break]));
                block.push(Stmt::Switch(value, parts));
            }
            End::Return(value) => {
                if !(value.is_none() && place.next.is_none() && self.depth == 1) {
                    block.push(Stmt::Return(value));
                }
            }
            End::Throw(value) => block.push(Stmt::Throw(value)),
            End::Try(body, handlers) => {
                let mut inside = Vec::new();
                if !self.tree(body, inner, &mut inside) {
                    return false;
                }
                let mut catches = Vec::new();
                let mut finally = None;
                for handler in handlers {
                    let mut part = Vec::new();
                    let is_finally = matches!(handler.kind, HandlerKind::Finally | HandlerKind::Fault);
                    // There are no jumps out of `finally`.
                    let place = if is_finally { Place::default() } else { inner };
                    if !self.tree(handler.start, place, &mut part) {
                        return false;
                    }
                    match handler.kind {
                        HandlerKind::Catch(of, variable) => {
                            catches.push(Catch { exception: Some(of), variable: Some(variable), filter: None, block: part });
                        }
                        HandlerKind::Filter(filter, variable) => {
                            let mut statements = Vec::new();
                            if !self.tree(filter, Place::default(), &mut statements) {
                                return false;
                            }
                            let mut known = HashMap::new();
                            let Ok(Some(filter)) = filter_expression(&statements, variable, &mut known) else { return false };
                            // The exception was copied into variables of the right type.
                            let copies: Vec<VarId> =
                                known.iter().filter(|(_, v)| **v == Expr::Variable(variable)).map(|(&v, _)| v).collect();
                            super::tree::transform_block(&mut part, &mut |value| {
                                if matches!(value, Expr::Variable(v) if copies.contains(v)) {
                                    *value = Expr::Variable(variable);
                                }
                            });
                            catches.push(Catch { exception: None, variable: Some(variable), filter: Some(filter), block: part });
                        }
                        HandlerKind::Finally => finally = Some(part),
                        HandlerKind::Fault => {
                            part.push(Stmt::Throw(None));
                            catches.push(Catch { exception: None, variable: None, filter: None, block: part });
                        }
                    }
                }
                block.push(Stmt::Try(inside, catches, finally));
            }
            End::EndFinally => {}
            End::EndFilter(value) => block.push(Stmt::Return(Some(value))),
        }
        self.write_after(&after, None, place, block)
    }
}

/// The code in front of a handler as one expression. The values of variables are collected.
fn filter_expression(statements: &[Stmt], exception: VarId, known: &mut HashMap<VarId, Expr>) -> Result<Option<Expr>, ()> {
    fn insert(value: &Expr, known: &HashMap<VarId, Expr>) -> Expr {
        let mut result = value.clone();
        result.transform(&mut |part| {
            if let Expr::Variable(variable) = part
                && let Some(value) = known.get(variable)
            {
                *part = value.clone();
            }
        });
        result
    }
    for statement in statements {
        match statement {
            Stmt::Expr(value) => {
                let (variable, value) = match value {
                    Expr::Assign(None, target, value) => match **target {
                        Expr::Variable(variable) => (variable, insert(value, known)),
                        _ => return Err(()),
                    },
                    _ => return Err(()),
                };
                let is_exception = matches!(&value, Expr::As(inner, _) | Expr::Cast(_, inner) if **inner == Expr::Variable(exception));
                known.insert(variable, if is_exception { Expr::Variable(exception) } else { value });
            }
            Stmt::If(condition, yes, no) => {
                let condition = insert(condition, known);
                let (mut first, mut second) = (known.clone(), known.clone());
                if filter_expression(yes, exception, &mut first)?.is_some() || filter_expression(no, exception, &mut second)?.is_some() {
                    return Err(());
                }
                for (variable, b) in second {
                    let a = first.remove(&variable).unwrap_or_else(|| b.clone());
                    let value = if a == b {
                        a
                    } else {
                        let is = |e: &Expr, value: bool| *e == Expr::bool(value);
                        let binary = |op, x: Expr, y: Expr| Expr::Binary(op, Box::new(x), Box::new(y));
                        if is(&a, false) {
                            binary(BinaryOp::AndAlso, super::types::negate(condition.clone()), b)
                        } else if is(&b, false) {
                            binary(BinaryOp::AndAlso, condition.clone(), a)
                        } else if is(&a, true) {
                            binary(BinaryOp::OrElse, condition.clone(), b)
                        } else {
                            Expr::Conditional(Box::new(condition.clone()), Box::new(a), Box::new(b))
                        }
                    };
                    known.insert(variable, value);
                }
                first.into_iter().for_each(|(variable, value)| _ = known.insert(variable, value));
            }
            Stmt::Return(Some(value)) => return Ok(Some(insert(value, known))),
            Stmt::Label(_) => {}
            _ => return Err(()),
        }
    }
    Ok(None)
}

/// The variable which a statement changes, if it does nothing else
fn changed_variable(statement: &Stmt) -> Option<VarId> {
    match statement {
        Stmt::Expr(Expr::Increment(_, _, target)) => match **target {
            Expr::Variable(variable) => Some(variable),
            _ => None,
        },
        Stmt::Expr(Expr::Assign(_, target, _)) => match **target {
            Expr::Variable(variable) => Some(variable),
            _ => None,
        },
        _ => None,
    }
}

/// Whether the code after a block can be reached from it
pub fn can_complete(block: &[Stmt]) -> bool {
    match block.last() {
        None => true,
        Some(last) => match last {
            Stmt::Return(_) | Stmt::Throw(_) | Stmt::Break | Stmt::Continue | Stmt::Goto(_) | Stmt::YieldBreak => false,
            Stmt::If(_, a, b) => can_complete(a) || can_complete(b),
            Stmt::While(condition, body) => *condition != Expr::bool(true) || has_break(body),
            Stmt::For(_, None, _, body) => has_break(body),
            Stmt::DoWhile(body, _) => can_complete(body) || has_break(body) || has_continue(body),
            Stmt::Try(body, catches, finally) => {
                finally.as_ref().is_none_or(|f| can_complete(f)) && (can_complete(body) || catches.iter().any(|c| can_complete(&c.block)))
            }
            Stmt::Using(_, _, body) | Stmt::Fixed(_, _, body) | Stmt::Lock(_, body) => can_complete(body),
            Stmt::Switch(_, parts) => {
                !parts.iter().any(|(labels, _)| labels.contains(&None))
                    || parts.iter().any(|(_, block)| has_break(block) || can_complete(block))
            }
            _ => true,
        },
    }
}

/// Whether a loop is left with `break`
pub fn has_break(block: &[Stmt]) -> bool {
    block.iter().any(|statement| match statement {
        Stmt::Break => true,
        Stmt::While(..) | Stmt::DoWhile(..) | Stmt::For(..) | Stmt::Foreach(..) | Stmt::Switch(..) => false,
        other => {
            let mut result = false;
            other.blocks(&mut |inner| result |= has_break(inner));
            result
        }
    })
}

pub fn has_continue(block: &[Stmt]) -> bool {
    block.iter().any(|statement| match statement {
        Stmt::Continue => true,
        Stmt::While(..) | Stmt::DoWhile(..) | Stmt::For(..) | Stmt::Foreach(..) => false,
        other => {
            let mut result = false;
            other.blocks(&mut |inner| result |= has_continue(inner));
            result
        }
    })
}

/// How long a block is, to choose the clearer form of a condition
fn weight(block: &[Stmt]) -> usize {
    block
        .iter()
        .map(|statement| {
            let mut result = 1;
            statement.blocks(&mut |inner| result += weight(inner));
            result
        })
        .sum()
}

/// Adds a condition with both sides. The order is the one in the code if both have statements.
pub fn push_if(block: &mut Block, condition: Expr, yes: Block, no: Block, is_first: bool) {
    let (condition, mut then, mut other) = match (yes.is_empty(), no.is_empty()) {
        (true, true) => {
            if !is_pure(&condition) {
                block.push(Stmt::Expr(condition));
            }
            return;
        }
        (true, false) => (negate(condition), no, yes),
        (false, true) => (condition, yes, no),
        _ if is_first => (condition, yes, no),
        _ => (negate(condition), no, yes),
    };
    let mut condition = condition;
    let (is_open, is_other_open) = (can_complete(&then), can_complete(&other));
    let is_flat = !other.is_empty() && (!is_open || !is_other_open);
    if is_flat {
        // The side which ends is written first. If both do, it is the shorter one, if that is a lot shorter.
        let should_swap = is_open || !is_other_open && weight(&other) == 1 && weight(&then) > 3;
        if should_swap {
            std::mem::swap(&mut then, &mut other);
            condition = negate(condition);
        }
        block.push(Stmt::If(condition, then, Vec::new()));
        block.extend(other);
        return;
    }
    block.push(Stmt::If(condition, then, other));
}

/// The end of a method needs no `return`.
fn remove_last_return(block: &mut Block) {
    if let Some(Stmt::Return(None)) = block.last() {
        block.pop();
    }
    if let Some(Stmt::If(_, a, b)) = block.last_mut() {
        remove_last_return(a);
        remove_last_return(b);
    }
}

/// Removes the labels to which nothing jumps.
fn remove_labels(block: &mut Block, used: &HashSet<u32>) {
    block.retain(|s| !matches!(s, Stmt::Label(label) if !used.contains(label)));
    for statement in block {
        statement.blocks_mut(&mut |inner| remove_labels(inner, used));
    }
}
