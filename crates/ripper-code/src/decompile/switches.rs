//! Compilers turn `switch` statements into many comparisons if the values are texts or far away from each other. Here they become one
//! statement again.

use std::collections::HashSet;

use super::flow::variable_assignment;
use super::stack::{End, Graph, NodeId};
use crate::ast::*;
use crate::model::*;

/// The comparisons which were found for a value
struct Search<'a> {
    graph: &'a Graph,
    subject: VarId,
    /// Variables which only depend on the value, like the hash of a text
    keys: HashSet<VarId>,
    is_text: bool,
    cases: Vec<(Constant, NodeId)>,
    other: Option<NodeId>,
    tests: Vec<NodeId>,
}

fn is_subject(value: &Expr, subject: VarId) -> bool {
    matches!(value, Expr::Variable(v) if *v == subject)
}

impl Search<'_> {
    /// Whether an expression only depends on parts of the text or numbers calculated from it
    fn is_key(&self, value: &Expr) -> bool {
        match value {
            Expr::Constant(_) | Expr::Enum(..) => true,
            Expr::Variable(v) => self.keys.contains(v) || !self.is_text && *v == self.subject,
            Expr::Cast(_, inner) => self.is_key(inner),
            Expr::Binary(_, a, b) => self.is_key(a) && self.is_key(b),
            Expr::Unary(_, inner) => self.is_key(inner),
            Expr::Property(Some(target), method, arguments) => {
                self.is_text
                    && is_subject(target, self.subject)
                    && matches!(&*method.name, "get_Length" | "get_Chars")
                    && arguments.iter().all(|a| a.as_int().is_some())
            }
            _ => is_hash(value).is_some_and(|text| is_subject(text, self.subject)),
        }
    }

    /// The constant with which a condition compares the value, and whether it is true if they are the same
    fn comparison(&self, condition: &Expr) -> Option<(Constant, bool)> {
        match condition {
            Expr::Unary(UnaryOp::Not, inner) => self.comparison(inner).map(|(c, is_equal)| (c, !is_equal)),
            Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), a, b) if is_subject(a, self.subject) => {
                let constant = match &**b {
                    Expr::Constant(c @ Constant::String(_)) if self.is_text => c.clone(),
                    Expr::Constant(c) if !self.is_text && c.as_i64().is_some() => c.clone(),
                    Expr::Enum(_, number) if !self.is_text => Constant::I64(*number),
                    _ => return None,
                };
                Some((constant, *op == BinaryOp::Equal))
            }
            // The empty text is found by its length.
            Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), a, b) if self.is_text && b.as_int() == Some(0) => match &**a {
                Expr::Property(Some(target), method, _) if is_subject(target, self.subject) && &*method.name == "get_Length" => {
                    Some((Constant::String(String::new()), *op == BinaryOp::Equal))
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn add(&mut self, constant: Constant, target: NodeId) {
        // Only the first comparison matters.
        if !self.cases.iter().any(|(c, _)| *c == constant) {
            self.cases.push((constant, target));
        }
    }

    /// Follows the comparisons from a node. Returns false if they are not a `switch` statement.
    fn run(&mut self, index: NodeId, start: usize) -> bool {
        let index = if start == 0 { self.skip(index) } else { index };
        if self.tests.contains(&index) || self.tests.len() > 5000 {
            return false;
        }
        let node = &self.graph.nodes[index];
        let mut new_keys = Vec::new();
        let mut is_test = true;
        for statement in &node.statements[start.min(node.statements.len())..] {
            match variable_assignment(statement) {
                Some((variable, value)) if self.is_text && !matches!(value, Expr::Constant(_)) && self.is_key(value) => {
                    new_keys.push(variable);
                    self.keys.insert(variable);
                }
                _ => is_test = false,
            }
        }
        if is_test {
            match &node.end {
                End::Branch(condition, yes, no) => {
                    if let Some((constant, is_equal)) = self.comparison(condition) {
                        self.tests.push(index);
                        let (same, different) = if is_equal { (*yes, *no) } else { (*no, *yes) };
                        self.add(constant, same);
                        return self.run(different, 0);
                    }
                    if self.is_key(condition) {
                        self.tests.push(index);
                        return self.run(*yes, 0) && self.run(*no, 0);
                    }
                }
                End::Switch(value, cases, other) if self.is_key(value) => {
                    self.tests.push(index);
                    if self.is_text {
                        let mut targets: Vec<NodeId> = cases.iter().map(|c| c.1).collect();
                        targets.dedup();
                        return targets.into_iter().all(|t| self.run(t, 0)) && self.run(*other, 0);
                    }
                    let Some(offset) = offset(value, self.subject) else { return false };
                    for (label, target) in cases {
                        let Some(number) = label.as_int() else { return false };
                        self.add(Constant::I64(number + offset), *target);
                    }
                    return self.run(*other, 0);
                }
                _ => {}
            }
        }
        for variable in new_keys {
            self.keys.remove(&variable);
        }
        if start != 0 {
            return false;
        }
        *self.other.get_or_insert(index) == index
    }

    /// Follows jumps which do nothing else.
    fn skip(&self, mut index: NodeId) -> NodeId {
        for _ in 0..20 {
            match &self.graph.nodes[index] {
                node if !node.statements.is_empty() => break,
                node => match node.end {
                    End::Jump(next) if self.graph.nodes[next].scope == node.scope => index = next,
                    _ => break,
                },
            }
        }
        index
    }
}

/// The number which has to be added to the cases if something is calculated with the value first
fn offset(value: &Expr, subject: VarId) -> Option<i64> {
    match value {
        Expr::Variable(v) if *v == subject => Some(0),
        Expr::Cast(_, inner) => offset(inner, subject),
        Expr::Binary(BinaryOp::Subtract, a, b) => Some(offset(a, subject)? + b.as_int()?),
        Expr::Binary(BinaryOp::Add, a, b) => Some(offset(a, subject)? - b.as_int()?),
        _ => None,
    }
}

/// The text whose hash is calculated
fn is_hash(value: &Expr) -> Option<&Expr> {
    match value {
        Expr::Call(None, method, arguments) if &*method.name == "ComputeStringHash" => arguments.first(),
        _ => None,
    }
}

/// The variable which a condition compares with a constant
fn compared(condition: &Expr) -> Option<(VarId, bool)> {
    match condition {
        Expr::Unary(UnaryOp::Not, inner) => compared(inner),
        Expr::Binary(op, a, b) if super::types::is_comparison(*op) => {
            let Expr::Variable(variable) = &**a else { return None };
            match &**b {
                Expr::Constant(Constant::String(_)) => Some((*variable, true)),
                Expr::Constant(c) if c.as_i64().is_some() && !matches!(c, Constant::Bool(_)) => Some((*variable, false)),
                Expr::Enum(..) => Some((*variable, false)),
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn restore_switches(graph: &mut Graph) {
    let mut is_used = vec![false; graph.nodes.len()];
    let mut order: Vec<NodeId> = (0..graph.nodes.len()).collect();
    order.sort_by_key(|&n| graph.nodes[n].offset);
    let is_reachable = graph.is_reachable();
    for index in order {
        if is_used[index] || !is_reachable[index] {
            continue;
        }
        // A hash or the length of a text in front of the comparisons
        let node = &graph.nodes[index];
        let hash = node.statements.iter().enumerate().find_map(|(position, statement)| {
            let (_, value) = variable_assignment(statement)?;
            let text = match value {
                Expr::Property(Some(target), method, _) if &*method.name == "get_Length" && method.owner == Type::STRING => target,
                other => is_hash(other)?,
            };
            if let Expr::Variable(subject) = text { Some((position, *subject)) } else { None }
        });
        let (start, subject, is_text, least) = match (hash, &node.end) {
            (Some((position, subject)), _) => (position, subject, true, 2),
            (None, End::Branch(condition, ..)) => match compared(condition) {
                Some((subject, is_text)) => (node.statements.len(), subject, is_text, 3),
                None => continue,
            },
            _ => continue,
        };
        let mut search = Search { graph, subject, keys: HashSet::new(), is_text, cases: Vec::new(), other: None, tests: Vec::new() };
        let is_complete = search.run(index, start);
        let Search { cases, other, tests, .. } = search;
        let (true, Some(other)) = (is_complete && cases.len() >= least && tests.first() == Some(&index), other) else { continue };
        let is_outside = cases.iter().any(|c| tests.contains(&c.1)) || tests.contains(&other);
        // The comparisons of a `switch` statement come before the code of all cases.
        let last = tests.iter().map(|&t| graph.nodes[t].offset).max().unwrap_or(0);
        let is_before = cases.iter().all(|c| graph.nodes[c.1].offset > last);
        if is_outside || !is_before && hash.is_none() {
            continue;
        }
        let mut cases: Vec<(Expr, NodeId)> = cases
            .into_iter()
            .filter(|c| c.1 != other)
            .map(|(constant, target)| {
                let label = match constant {
                    Constant::String(_) => constant,
                    ref number => {
                        let number = number.as_i64().unwrap_or(0);
                        i32::try_from(number).map_or(Constant::I64(number), Constant::I32)
                    }
                };
                (Expr::Constant(label), target)
            })
            .collect();
        cases.sort_by_key(|(label, target)| (graph.nodes[*target].offset, label.as_int()));
        tests.iter().for_each(|&t| is_used[t] = true);
        let node = &mut graph.nodes[index];
        node.statements.truncate(start);
        node.end = End::Switch(Expr::Variable(subject), cases, other);
    }
}
