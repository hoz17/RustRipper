//! Follows variables which only get a few known numbers.
//!
//! Native code gives each way out of a protected part a number and compares it behind the part, such as
//! `way = 4; … if (way == 4) goto a; if (way != 0) return;`. Some of these ways can never be taken, and others can
//! lead directly to their targets. The code of a method would have to return a value on ways which do not exist.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::flow::variable_assignment;
use super::stack::{End, Graph, HandlerKind, Node, NodeId};
use crate::ast::*;
use crate::model::{Primitive, Type};

/// The numbers which a variable can have. `None` is any number.
type Numbers = Option<BTreeSet<i64>>;
type Known = HashMap<VarId, Numbers>;

const MAX_NUMBERS: usize = 16;
const MAX_ROUNDS: usize = 8;
const MAX_STEPS: usize = 32;

/// Removes ways which can not be taken and shortens those which are decided by a number.
/// Variables from `first_local` on are examined. Returns whether something was changed.
pub fn follow_numbers(graph: &mut Graph, variable_count: usize, first_local: VarId) -> bool {
    let mut has_changed = false;
    for _ in 0..MAX_ROUNDS {
        let tested = tested_variables(graph, variable_count, first_local);
        if tested.is_empty() {
            break;
        }
        let known = find_numbers(graph, &tested);
        let is_changed = remove_ways(graph, &known) | shorten_ways(graph, &known, &tested);
        if !is_changed {
            break;
        }
        has_changed = true;
    }
    has_changed
}

/// The only variable of a condition which can be calculated
fn tested_variable(node: &Node) -> Option<VarId> {
    let value = match &node.end {
        End::Branch(value, ..) | End::Switch(value, ..) => value,
        _ => return None,
    };
    let mut result = None;
    let mut is_simple = true;
    value.visit(&mut |part| match part {
        Expr::Variable(variable) => is_simple &= result.replace(*variable).is_none_or(|old| old == *variable),
        Expr::Constant(_) | Expr::Enum(..) | Expr::Cast(..) | Expr::Unary(UnaryOp::Not, _) | Expr::Binary(..) => {}
        _ => is_simple = false,
    });
    result.filter(|_| is_simple)
}

/// The variables whose numbers decide something and which are only changed by simple assignments
fn tested_variables(graph: &Graph, variable_count: usize, first_local: VarId) -> HashSet<VarId> {
    let mut result: HashSet<VarId> = graph.nodes.iter().filter_map(tested_variable).filter(|v| *v >= first_local).collect();
    if result.is_empty() {
        return result;
    }
    let mut constants = HashSet::new();
    let mut assignments: HashMap<VarId, u32> = HashMap::new();
    let mut handler_scopes = Vec::new();
    for node in &graph.nodes {
        if let End::Try(_, handlers) = &node.end {
            handler_scopes.extend(
                handlers.iter().filter(|h| matches!(h.kind, HandlerKind::Finally | HandlerKind::Fault)).map(|h| graph.nodes[h.start].scope),
            );
        }
    }
    for node in &graph.nodes {
        for (variable, value) in node.statements.iter().filter_map(variable_assignment) {
            *assignments.entry(variable).or_default() += 1;
            if value.as_int().is_some() {
                constants.insert(variable);
            }
            // These parts run in between, which is not visible in the ways.
            if handler_scopes.iter().any(|&scope| graph.is_within(node.scope, scope)) {
                result.remove(&variable);
            }
        }
    }
    let usages = graph.usages(variable_count);
    result.retain(|variable| {
        let usage = usages[*variable as usize];
        !usage.has_address && constants.contains(variable) && assignments.get(variable) == Some(&usage.writes)
    });
    result
}

/// Calculates a condition for a number of its variable.
fn calculate(value: &Expr, number: i64) -> Option<i64> {
    match value {
        Expr::Variable(_) => Some(number),
        Expr::Cast(Type::Primitive(of), inner) => {
            let inner = calculate(inner, number)?;
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Some(match of {
                Primitive::I8 => i64::from(inner as i8),
                Primitive::U8 => i64::from(inner as u8),
                Primitive::I16 => i64::from(inner as i16),
                Primitive::U16 | Primitive::Char => i64::from(inner as u16),
                Primitive::I32 => i64::from(inner as i32),
                Primitive::U32 => i64::from(inner as u32),
                Primitive::I64 => inner,
                _ => return None,
            })
        }
        Expr::Unary(UnaryOp::Not, inner) => calculate(inner, number).map(|v| i64::from(v == 0)),
        Expr::Binary(op, a, b) => {
            let (a, b) = (calculate(a, number)?, calculate(b, number)?);
            Some(i64::from(match op {
                BinaryOp::And => return Some(a & b),
                BinaryOp::Or => return Some(a | b),
                BinaryOp::Equal => a == b,
                BinaryOp::NotEqual => a != b,
                BinaryOp::Less => a < b,
                BinaryOp::LessOrEqual => a <= b,
                BinaryOp::Greater => a > b,
                BinaryOp::GreaterOrEqual => a >= b,
                BinaryOp::AndAlso => a != 0 && b != 0,
                BinaryOp::OrElse => a != 0 || b != 0,
                _ => return None,
            }))
        }
        value => value.as_int(),
    }
}

/// The place in the targets of a node to which a number leads
fn choose(end: &End, number: i64) -> Option<usize> {
    match end {
        End::Branch(condition, ..) => calculate(condition, number).map(|v| usize::from(v == 0)),
        End::Switch(value, cases, _) => {
            let value = calculate(value, number)?;
            // All labels have to be known.
            let labels: Option<Vec<i64>> = cases.iter().map(|(label, _)| label.as_int()).collect();
            Some(labels?.iter().position(|&label| label == value).unwrap_or(cases.len()))
        }
        _ => None,
    }
}

/// The numbers behind the statements of a node
fn after_statements(node: &Node, mut known: Known) -> Known {
    for statement in &node.statements {
        let mut is_unknown = false;
        statement.expressions(&mut |value| value.visit(&mut |part| is_unknown |= matches!(part, Expr::Unknown(..))));
        if is_unknown {
            // A change can be missing here.
            known.values_mut().for_each(|numbers| *numbers = None);
        }
        if let Some((variable, value)) = variable_assignment(statement) {
            let new = match value {
                Expr::Variable(other) => known.get(other).cloned().flatten(),
                value => value.as_int().map(|number| BTreeSet::from([number])),
            };
            if let Some(numbers) = known.get_mut(&variable) {
                *numbers = new;
            }
        }
    }
    known
}

/// The numbers on each way out of a node. Ways which can not be taken are `None`.
fn on_ways(node: &Node, known: &Known) -> Vec<Option<Known>> {
    let count = node.end.targets().len();
    if let End::Try(..) = node.end {
        // An exception can come from anywhere in the protected part.
        let unknown: Known = known.keys().map(|v| (*v, None)).collect();
        return (0..count).map(|i| Some(if i == 0 { known.clone() } else { unknown.clone() })).collect();
    }
    let Some(variable) = tested_variable(node).filter(|v| known.contains_key(v)) else {
        return vec![Some(known.clone()); count];
    };
    let with = |numbers: Numbers| {
        let mut result = known.clone();
        result.insert(variable, numbers);
        Some(result)
    };
    let Some(numbers) = &known[&variable] else {
        // The comparison itself tells the number.
        return (0..count).map(|way| with(compared_number(&node.end, way).map(|n| BTreeSet::from([n])))).collect();
    };
    let mut ways = vec![BTreeSet::new(); count];
    for &number in numbers {
        match choose(&node.end, number) {
            Some(way) => {
                ways[way].insert(number);
            }
            None => return vec![Some(known.clone()); count],
        }
    }
    ways.into_iter().map(|numbers| if numbers.is_empty() { None } else { with(Some(numbers)) }).collect()
}

/// The number which a variable must have on a way after `variable == number`
fn compared_number(end: &End, way: usize) -> Option<i64> {
    let End::Branch(Expr::Binary(op, variable, number), ..) = end else { return None };
    let is_equal = match op {
        BinaryOp::Equal => way == 0,
        BinaryOp::NotEqual => way == 1,
        _ => false,
    };
    number.as_int().filter(|_| is_equal && matches!(**variable, Expr::Variable(_)))
}

/// The numbers which variables get in the protected part or another handler of each `try` statement.
/// A handler can begin with each of them, because an exception can come from anywhere.
fn numbers_in_handlers(graph: &Graph, tested: &HashSet<VarId>) -> HashMap<NodeId, Known> {
    let mut result = HashMap::new();
    let is_reachable = graph.is_reachable();
    let used = || graph.nodes.iter().enumerate().filter(|(index, _)| is_reachable[*index]);
    for (index, node) in used() {
        let End::Try(body, handlers) = &node.end else { continue };
        let scopes: Vec<usize> = std::iter::once(*body).chain(handlers.iter().map(|h| h.start)).map(|n| graph.nodes[n].scope).collect();
        let mut known: Known = tested.iter().map(|v| (*v, Some(BTreeSet::new()))).collect();
        for (_, node) in used().filter(|(_, n)| scopes.iter().any(|&s| graph.is_within(n.scope, s))) {
            for statement in &node.statements {
                let mut is_unknown = false;
                statement.expressions(&mut |value| {
                    value.visit(&mut |part| is_unknown |= matches!(part, Expr::Unknown(..)));
                });
                if is_unknown {
                    known.values_mut().for_each(|numbers| *numbers = None);
                }
                if let Some((variable, value)) = variable_assignment(statement)
                    && let Some(numbers) = known.get_mut(&variable)
                {
                    add(numbers, value.as_int().map(|number| BTreeSet::from([number])));
                }
            }
        }
        result.insert(index, known);
    }
    result
}

/// The numbers at the start of all nodes which can be reached
fn find_numbers(graph: &Graph, tested: &HashSet<VarId>) -> Vec<Option<Known>> {
    let mut result: Vec<Option<Known>> = vec![None; graph.nodes.len()];
    // Nothing reads a variable before it gets its first number.
    result[0] = Some(tested.iter().map(|v| (*v, Some(BTreeSet::new()))).collect());
    let mut open = vec![0];
    let in_handlers = numbers_in_handlers(graph, tested);
    while let Some(index) = open.pop() {
        let node = &graph.nodes[index];
        let Some(known) = result[index].clone() else { continue };
        let known = after_statements(node, known);
        let mut ways = on_ways(node, &known);
        if let Some(changed) = in_handlers.get(&index) {
            for way in ways.iter_mut().skip(1) {
                let mut start = known.clone();
                for (variable, numbers) in &mut start {
                    add(numbers, changed.get(variable).cloned().flatten());
                }
                *way = Some(start);
            }
        }
        for (target, new) in node.end.targets().into_iter().zip(ways) {
            let Some(new) = new else { continue };
            let is_changed = match &mut result[target] {
                Some(old) => new.into_iter().fold(false, |is_changed, (variable, numbers)| {
                    old.get_mut(&variable).is_some_and(|old| add(old, numbers)) || is_changed
                }),
                empty => {
                    *empty = Some(new);
                    true
                }
            };
            if is_changed {
                open.push(target);
            }
        }
    }
    result
}

/// Adds more possible numbers. Returns whether there were new ones.
fn add(old: &mut Numbers, new: Numbers) -> bool {
    let Some(numbers) = old else { return false };
    let Some(new) = new else {
        *old = None;
        return true;
    };
    let count = numbers.len();
    numbers.extend(new);
    let is_changed = numbers.len() != count;
    if numbers.len() > MAX_NUMBERS {
        *old = None;
    }
    is_changed
}

fn remove_ways(graph: &mut Graph, known: &[Option<Known>]) -> bool {
    let mut has_changed = false;
    for (node, known) in graph.nodes.iter_mut().zip(known) {
        let Some(known) = known else { continue };
        if tested_variable(node).is_none_or(|v| !known.contains_key(&v)) {
            continue;
        }
        let is_possible: Vec<bool> = on_ways(node, &after_statements(node, known.clone())).into_iter().map(|way| way.is_some()).collect();
        if is_possible.iter().all(|&p| p) || !is_possible.contains(&true) {
            continue;
        }
        let new = match &mut node.end {
            End::Branch(_, yes, no) => End::Jump(if is_possible[0] { *yes } else { *no }),
            End::Switch(value, cases, other) => {
                let mut place = 0;
                cases.retain(|_| {
                    place += 1;
                    is_possible[place - 1]
                });
                if !is_possible[place]
                    && let Some(last) = cases.last().map(|c| c.1)
                {
                    *other = last;
                    cases.retain(|c| c.1 != last);
                }
                if cases.is_empty() { End::Jump(*other) } else { End::Switch(value.clone(), std::mem::take(cases), *other) }
            }
            _ => continue,
        };
        node.end = new;
        has_changed = true;
    }
    has_changed
}

/// The nodes to which a way leads back
fn loop_starts(graph: &Graph) -> HashSet<NodeId> {
    let mut result = HashSet::new();
    let mut is_seen = vec![false; graph.nodes.len()];
    let mut is_open = vec![false; graph.nodes.len()];
    let mut path = vec![(0, graph.nodes[0].end.targets().into_iter())];
    (is_seen[0], is_open[0]) = (true, true);
    while let Some((index, targets)) = path.last_mut() {
        if let Some(target) = targets.next() {
            if is_open[target] {
                result.insert(target);
            } else if !is_seen[target] {
                (is_seen[target], is_open[target]) = (true, true);
                path.push((target, graph.nodes[target].end.targets().into_iter()));
            }
        } else {
            is_open[*index] = false;
            path.pop();
        }
    }
    result
}

/// Lets ways lead directly to the target which their number chooses.
fn shorten_ways(graph: &mut Graph, known: &[Option<Known>], tested: &HashSet<VarId>) -> bool {
    let starts = loop_starts(graph);
    let mut changes = Vec::new();
    for (index, node) in graph.nodes.iter().enumerate() {
        let Some(known) = &known[index] else { continue };
        if matches!(node.end, End::Try(..)) {
            continue;
        }
        let ways = on_ways(node, &after_statements(node, known.clone()));
        for (place, (target, way)) in node.end.targets().into_iter().zip(ways).enumerate() {
            let Some(way) = way else { continue };
            let mut current = target;
            let mut result = target;
            for _ in 0..MAX_STEPS {
                let next = &graph.nodes[current];
                if !next.statements.is_empty() || starts.contains(&current) {
                    break;
                }
                if let End::Jump(target) = next.end {
                    current = target;
                    continue;
                }
                let number = tested_variable(next).filter(|v| tested.contains(v)).and_then(|variable| {
                    let numbers = way.get(&variable)?.as_ref()?;
                    numbers.first().copied().filter(|_| numbers.len() == 1)
                });
                let Some(chosen) = number.and_then(|number| choose(&next.end, number)) else { break };
                current = next.end.targets()[chosen];
                result = current;
            }
            if result != target {
                changes.push((index, place, result));
            }
        }
    }
    for &(index, place, target) in &changes {
        *graph.nodes[index].end.targets_mut()[place] = target;
    }
    !changes.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(statements: Vec<(VarId, i32)>, end: End) -> Node {
        let statements = statements.into_iter().map(|(v, n)| super::super::flow::assignment(Expr::Variable(v), Expr::int(n)));
        Node { statements: statements.collect(), end, offset: 0, scope: 0 }
    }

    fn compare(op: BinaryOp, variable: VarId, number: i32) -> Expr {
        Expr::Binary(op, Box::new(Expr::Variable(variable)), Box::new(Expr::int(number)))
    }

    fn number(value: i32) -> End {
        End::Return(Some(Expr::int(value)))
    }

    #[test]
    fn numbers_choose_the_way() {
        // The variable 0 is unknown, 1 has the number of the way.
        let mut graph = Graph {
            nodes: vec![
                node(vec![], End::Branch(compare(BinaryOp::Equal, 0, 7), 1, 2)),
                node(vec![(1, 4)], End::Jump(3)),
                node(vec![(1, 0)], End::Jump(3)),
                node(vec![], End::Branch(compare(BinaryOp::Equal, 1, 4), 5, 4)),
                node(vec![], End::Branch(compare(BinaryOp::NotEqual, 1, 0), 6, 7)),
                node(vec![], number(1)),
                node(vec![], number(2)),
                node(vec![], number(3)),
            ],
            scopes: vec![0],
            notes: Vec::new(),
        };
        assert!(follow_numbers(&mut graph, 2, 0));
        let result = |mut index: NodeId| {
            while let End::Jump(next) = graph.nodes[index].end {
                index = next;
            }
            index
        };
        assert_eq!((result(1), result(2)), (5, 7));
    }

    #[test]
    fn impossible_cases_are_removed() {
        let cases = vec![(Expr::int(4), 4), (Expr::int(9), 5)];
        let mut graph = Graph {
            nodes: vec![
                node(vec![], End::Branch(compare(BinaryOp::Equal, 0, 7), 1, 2)),
                node(vec![(1, 4)], End::Jump(3)),
                node(vec![(1, 9)], End::Jump(3)),
                // Something is done before the comparison.
                node(vec![(2, 0)], End::Switch(Expr::Variable(1), cases, 6)),
                node(vec![], number(1)),
                node(vec![], number(2)),
                node(vec![], End::Return(None)),
            ],
            scopes: vec![0],
            notes: Vec::new(),
        };
        assert!(follow_numbers(&mut graph, 3, 0));
        let End::Switch(_, cases, other) = &graph.nodes[3].end else { panic!() };
        assert_eq!((cases.len(), cases[0].1, *other), (1, 4, 5));
    }

    #[test]
    fn loops_keep_their_conditions() {
        // for (i = 0; i < 10; i = other) …
        let mut graph = Graph {
            nodes: vec![
                node(vec![(0, 0)], End::Jump(1)),
                node(vec![], End::Branch(compare(BinaryOp::Less, 0, 10), 2, 3)),
                Node {
                    statements: vec![super::super::flow::assignment(Expr::Variable(0), Expr::Variable(1))],
                    end: End::Jump(1),
                    offset: 0,
                    scope: 0,
                },
                node(vec![], number(0)),
            ],
            scopes: vec![0],
            notes: Vec::new(),
        };
        assert!(!follow_numbers(&mut graph, 2, 0));
    }

    #[test]
    fn unsigned_comparisons_see_large_numbers() {
        let value = Expr::Cast(Type::Primitive(Primitive::U32), Box::new(Expr::Variable(0)));
        let value = Expr::Binary(BinaryOp::Less, Box::new(value), Box::new(Expr::int(2)));
        assert_eq!((calculate(&value, 1), calculate(&value, -1)), (Some(1), Some(0)));
    }
}
