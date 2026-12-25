//! Compilers turn `switch` statements into many comparisons if the values are texts or far away from each other. Here they become one
//! statement again.

use std::collections::{HashMap, HashSet};

use super::flow::{replace_variable, variable_assignment};
use super::stack::{End, Graph, NodeId};
use super::tree::{count_in, count_in_expression, visit_expression, visit_variables};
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

    fn skip(&self, index: NodeId) -> NodeId {
        skip(self.graph, index)
    }
}

/// Follows jumps which do nothing else.
fn skip(graph: &Graph, mut index: NodeId) -> NodeId {
    for _ in 0..20 {
        match &graph.nodes[index] {
            node if !node.statements.is_empty() => break,
            node => match node.end {
                End::Jump(next) if graph.nodes[next].scope == node.scope => index = next,
                _ => break,
            },
        }
    }
    index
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

/// Native compilers join the comparisons of all texts which lead to the same code: every case of the hash only chooses the text.
/// This gives every case its own comparison again.
fn split_comparisons(graph: &mut Graph) {
    let subjects: HashSet<VarId> = graph
        .nodes
        .iter()
        .flat_map(|n| &n.statements)
        .filter_map(|s| if let Expr::Variable(text) = is_hash(variable_assignment(s)?.1)? { Some(*text) } else { None })
        .collect();
    if subjects.is_empty() {
        return;
    }
    // The results of the comparisons are not used by anything but the branches.
    let mut uses: HashMap<VarId, u32> = HashMap::new();
    for node in &graph.nodes {
        let mut count = |v: VarId| *uses.entry(v).or_default() += 1;
        node.statements.iter().for_each(|s| visit_variables(s, &mut count));
        if let Some(value) = node.end.expression() {
            visit_expression(value, &mut |part| {
                if let Expr::Variable(v) = part {
                    count(*v)
                }
            });
        }
    }
    for node in &mut graph.nodes {
        if let (Some((variable, value)), End::Branch(condition, ..)) = (node.statements.last().and_then(variable_assignment), &mut node.end)
            && matches!(value, Expr::Binary(BinaryOp::Equal | BinaryOp::NotEqual, a, _) if subjects.iter().any(|s| is_subject(a, *s)))
            && count_in_expression(condition, variable) == 1
            && uses.get(&variable) == Some(&2)
        {
            replace_variable(condition, variable, value);
            node.statements.pop();
        }
    }
    let is_reachable = graph.is_reachable();
    // The nodes with comparisons, and the variables which have the texts
    let mut found: Vec<(NodeId, VarId)> = Vec::new();
    for (index, node) in graph.nodes.iter().enumerate().filter(|(n, node)| is_reachable[*n] && node.statements.is_empty()) {
        let End::Branch(condition, ..) = &node.end else { continue };
        let mut inner = condition;
        while let Expr::Unary(UnaryOp::Not, value) = inner {
            inner = value;
        }
        if let Expr::Binary(BinaryOp::Equal | BinaryOp::NotEqual, a, b) = inner
            && let (Expr::Variable(subject), Expr::Variable(text)) = (&**a, &**b)
            && subjects.contains(subject)
            && !subjects.contains(text)
        {
            found.push((index, *text));
        }
    }
    for (comparison, text) in found {
        let End::Branch(condition, yes, no) = graph.nodes[comparison].end.clone() else { continue };
        let mut uses = 0;
        let mut choices: Vec<(NodeId, Expr)> = Vec::new();
        let mut is_only = true;
        for (index, node) in graph.nodes.iter().enumerate().filter(|(n, _)| is_reachable[*n]) {
            uses += count_in(&node.statements, text);
            uses += node.end.expression().map_or(0, |value| count_in_expression(value, text));
            let leads_here = node.end.targets().into_iter().any(|target| skip(graph, target) == comparison);
            match (node.statements.last().and_then(variable_assignment), &node.end) {
                (Some((variable, value @ Expr::Constant(Constant::String(_)))), End::Jump(_)) if leads_here && variable == text => {
                    choices.push((index, value.clone()));
                }
                // Another way without a text of its own
                _ => is_only &= !leads_here || node.statements.is_empty() && matches!(node.end, End::Jump(_)),
            }
        }
        if !is_only || choices.len() < 2 || uses as usize != choices.len() + 1 {
            continue;
        }
        for (index, value) in choices {
            let mut condition = condition.clone();
            replace_variable(&mut condition, text, &value);
            let node = &mut graph.nodes[index];
            node.statements.pop();
            node.end = End::Branch(condition, yes, no);
        }
    }
}

pub fn restore_switches(graph: &mut Graph) {
    split_comparisons(graph);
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

#[cfg(test)]
mod tests {
    use super::super::stack::Node;
    use super::*;

    fn binary(op: BinaryOp, variable: VarId, other: Expr) -> Expr {
        Expr::Binary(op, Box::new(Expr::Variable(variable)), Box::new(other))
    }

    fn text(value: &str) -> Expr {
        Expr::Constant(Constant::String(value.into()))
    }

    #[test]
    fn joined_comparisons_of_texts_are_split() {
        // 0 is the text, 1 its hash, 2 the chosen text and 3 the result of the comparison.
        let assign = |variable: VarId, value: Expr| Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(variable)), Box::new(value)));
        let node = |statements: Vec<Stmt>, end: End| Node { statements, end, offset: 0, scope: 0 };
        let method = MethodRef {
            owner: Type::STRING,
            name: "ComputeStringHash".into(),
            id: None,
            arguments: Vec::new(),
            parameters: vec![Type::STRING],
            result: Type::Primitive(Primitive::U32),
            is_static: true,
            is_inferred: false,
        };
        let hash = Expr::Call(None, method.into(), vec![Expr::Variable(0)]);
        let mut graph = Graph {
            nodes: vec![
                node(vec![assign(1, hash)], End::Branch(binary(BinaryOp::Equal, 1, Expr::int(77)), 1, 2)),
                node(vec![assign(2, text("life"))], End::Jump(4)),
                node(vec![], End::Branch(binary(BinaryOp::Equal, 1, Expr::int(88)), 3, 6)),
                node(vec![assign(2, text("heart"))], End::Jump(4)),
                node(
                    vec![assign(3, binary(BinaryOp::Equal, 0, Expr::Variable(2)))],
                    End::Branch(Expr::Unary(UnaryOp::Not, Box::new(Expr::Variable(3))), 6, 5),
                ),
                node(vec![], End::Return(Some(Expr::int(1)))),
                node(vec![], End::Return(Some(Expr::int(0)))),
            ],
            scopes: vec![0],
            notes: Vec::new(),
        };
        restore_switches(&mut graph);
        let End::Switch(value, cases, other) = &graph.nodes[0].end else { panic!("{:?}", graph.nodes[0].end) };
        let mut cases = cases.clone();
        cases.sort_by_key(|(label, _)| format!("{label:?}"));
        assert_eq!((value, cases, *other), (&Expr::Variable(0), vec![(text("heart"), 5), (text("life"), 5)], 6));
    }
}
