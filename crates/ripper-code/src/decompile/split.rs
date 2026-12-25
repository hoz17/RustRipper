//! Compilers use the same place for several variables. They are told apart by where their values are used.

use std::collections::HashMap;

use super::stack::{End, Graph, HandlerKind};
use super::types::Context;
use crate::ast::*;

struct Union(Vec<usize>);

impl Union {
    fn find(&mut self, mut index: usize) -> usize {
        while self.0[index] != index {
            self.0[index] = self.0[self.0[index]];
            index = self.0[index];
        }
        index
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        self.0[a.max(b)] = a.min(b);
    }
}

#[derive(Clone, PartialEq)]
struct Bits(Vec<u64>);

impl Bits {
    fn new(count: usize) -> Self {
        Self(vec![0; count.div_ceil(64)])
    }

    fn set(&mut self, index: usize) {
        self.0[index / 64] |= 1 << (index % 64);
    }

    fn has(&self, index: usize) -> bool {
        self.0[index / 64] & 1 << (index % 64) != 0
    }

    /// Returns whether something was added.
    fn add(&mut self, other: &Bits) -> bool {
        let mut has_changed = false;
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            let new = *a | b;
            has_changed |= new != *a;
            *a = new;
        }
        has_changed
    }

    fn remove(&mut self, other: &std::ops::Range<usize>) {
        for index in other.clone() {
            self.0[index / 64] &= !(1 << (index % 64));
        }
    }
}

/// The variable to which a statement gives a value
fn written(statement: &Stmt) -> Option<VarId> {
    super::flow::variable_assignment(statement).map(|(v, _)| v)
}

/// Gives each use of a place its own variable, from the first variable on. All changes of variables have to be statements.
pub fn split_variables(context: &mut Context, graph: &mut Graph, first: VarId) {
    let usages = graph.usages(context.variables.len());
    let candidates: Vec<VarId> = (first..context.variables.len() as VarId)
        .filter(|&v| {
            let usage = usages[v as usize];
            !context.variables[v as usize].is_temporary && usage.writes > 1 && !usage.has_address
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    let is_reachable = graph.is_reachable();
    // Each variable has a number for its value at the start, and one for each statement which changes it.
    let mut count = 0;
    let mut places: HashMap<VarId, std::ops::Range<usize>> = HashMap::new();
    let mut lists: HashMap<VarId, Vec<(usize, usize)>> = candidates.iter().map(|&v| (v, Vec::new())).collect();
    for (index, node) in graph.nodes.iter().enumerate() {
        for (position, statement) in node.statements.iter().enumerate() {
            if let Some(list) = written(statement).and_then(|v| lists.get_mut(&v)) {
                list.push((index, position));
            }
        }
    }
    let mut numbers: HashMap<(usize, usize), usize> = HashMap::new();
    for &variable in &candidates {
        let list = &lists[&variable];
        places.insert(variable, count..count + list.len() + 1);
        list.iter().enumerate().for_each(|(i, &place)| {
            numbers.insert(place, count + 1 + i);
        });
        count += list.len() + 1;
    }
    if count * graph.nodes.len() > 400_000_000 {
        return;
    }
    let nodes = graph.nodes.len();
    let run = |index: usize, state: &mut Bits, all: Option<&mut Bits>| {
        let mut all = all;
        for (position, statement) in graph.nodes[index].statements.iter().enumerate() {
            if let Some(&number) = numbers.get(&(index, position)) {
                let variable = written(statement).unwrap_or(0);
                state.remove(&places[&variable]);
                state.set(number);
                if let Some(all) = &mut all {
                    all.set(number);
                }
            }
        }
    };
    let mut starts = vec![Bits::new(count); nodes];
    candidates.iter().for_each(|v| starts[0].set(places[v].start));
    // An exception can happen anywhere in the protected part.
    let mut handlers: Vec<(usize, Vec<usize>)> = Vec::new();
    for node in &graph.nodes {
        if let End::Try(body, list) = &node.end {
            let mut targets: Vec<usize> = list.iter().map(|h| h.start).collect();
            targets.extend(list.iter().filter_map(|h| if let HandlerKind::Filter(f, _) = h.kind { Some(f) } else { None }));
            handlers.push((graph.nodes[*body].scope, targets));
        }
    }
    let mut open: Vec<usize> = vec![0];
    let mut is_done = vec![false; nodes];
    while let Some(index) = open.pop() {
        is_done[index] = true;
        let mut state = starts[index].clone();
        let mut all = starts[index].clone();
        run(index, &mut state, Some(&mut all));
        for target in graph.nodes[index].end.targets() {
            if starts[target].add(&state) || !is_done[target] {
                open.push(target);
            }
        }
        for (scope, targets) in &handlers {
            if graph.is_within(graph.nodes[index].scope, *scope) {
                for &target in targets {
                    if starts[target].add(&all) || !is_done[target] {
                        open.push(target);
                    }
                }
            }
        }
    }
    // All values which can arrive at the same place belong to one variable.
    let mut union = Union((0..count).collect());
    let mut read = |value: &Expr, state: &Bits| {
        value.visit(&mut |part| {
            if let Expr::Variable(variable) = part
                && let Some(range) = places.get(variable)
            {
                let mut found = range.clone().filter(|&n| state.has(n));
                if let Some(first) = found.next() {
                    found.for_each(|other| union.join(first, other));
                }
            }
        });
    };
    for index in (0..nodes).filter(|&n| is_reachable[n]) {
        let mut state = starts[index].clone();
        for (position, statement) in graph.nodes[index].statements.iter().enumerate() {
            visit_reads(statement, &mut |value| read(value, &state));
            if let Some(&number) = numbers.get(&(index, position)) {
                state.remove(&places[&written(statement).unwrap_or(0)]);
                state.set(number);
            }
        }
        if let Some(value) = graph.nodes[index].end.expression() {
            read(value, &state);
        }
    }
    let mut names: HashMap<usize, VarId> = HashMap::new();
    for &variable in &candidates {
        let mut is_first = true;
        for number in places[&variable].clone().skip(1) {
            let root = union.find(number);
            if names.contains_key(&root) {
                continue;
            }
            let has_start = union.find(places[&variable].start) == root;
            let name = if is_first || has_start {
                is_first = false;
                variable
            } else {
                context.variables.push(context.variables[variable as usize].clone());
                context.variables.len() as VarId - 1
            };
            names.insert(root, name);
        }
    }
    let mut rename = |value: &mut Expr, state: &Bits| {
        value.transform(&mut |part| {
            if let Expr::Variable(variable) = part
                && let Some(range) = places.get(variable)
                && let Some(number) = range.clone().find(|&n| state.has(n))
                && let Some(&name) = names.get(&union.find(number))
            {
                *variable = name;
            }
        });
    };
    for index in (0..nodes).filter(|&n| is_reachable[n]) {
        let mut state = starts[index].clone();
        let mut node = graph.nodes[index].clone();
        for (position, statement) in node.statements.iter_mut().enumerate() {
            let number = numbers.get(&(index, position)).copied();
            let variable = written(statement);
            if let Stmt::Expr(Expr::Assign(_, target, value)) = statement {
                if number.is_none() {
                    rename(target, &state);
                }
                rename(value, &state);
            } else {
                statement.expressions_mut(&mut |value| rename(value, &state));
            }
            if let (Some(number), Some(variable)) = (number, variable) {
                state.remove(&places[&variable]);
                state.set(number);
                if let Stmt::Expr(Expr::Assign(_, target, _)) = statement {
                    rename(target, &state);
                }
            }
        }
        if let Some(value) = node.end.expression_mut() {
            rename(value, &state);
        }
        graph.nodes[index] = node;
    }
}

/// Calls a function with everything that a statement reads.
fn visit_reads(statement: &Stmt, action: &mut dyn FnMut(&Expr)) {
    match statement {
        Stmt::Expr(Expr::Assign(None, target, value)) => {
            if !matches!(**target, Expr::Variable(_)) {
                action(target);
            }
            action(value);
        }
        other => other.expressions(&mut |value| action(value)),
    }
}
