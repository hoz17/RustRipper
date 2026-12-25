//! Recognizes the code of `List<T>.Add` and `List<T>.Clear`, which the compiler puts into the methods that call them.

use std::collections::HashMap;
use std::sync::Arc;

use super::flow::variable_assignment;
use super::stack::{End, Graph, is_pure};
use crate::ast::*;
use crate::il::definition_ref;
use crate::model::*;

/// How many branches can share a call
const MAX_BRANCHES: usize = 24;

/// Values of variables which are assigned only once
type Values = HashMap<VarId, Expr>;

pub fn restore_list_calls(code: &Code, owner: &Type, graph: &mut Graph) {
    let mut uses_lists = false;
    let mut is_list_part = |value: &Expr| {
        value.visit(&mut |part| {
            uses_lists |= match part {
                Expr::Call(_, method, _) => &*method.name == "AddWithResize",
                Expr::Assign(None, target, _) => matches!(&**target, Expr::Field(_, field) if &*field.name == "_size"),
                _ => false,
            }
        });
    };
    graph.nodes.iter().for_each(|n| n.statements.iter().for_each(|s| s.expressions(&mut is_list_part)));
    if !uses_lists {
        return;
    }
    separate_calls(graph);
    let mut lists = Lists { code, values: single_values(graph), graph };
    lists.additions();
    lists.clearings();
    // Only the calls change the version.
    if !lists.is_list(owner) {
        for node in 0..lists.graph.nodes.len() {
            let mut statements = std::mem::take(&mut lists.graph.nodes[node].statements);
            statements.retain(|s| field_change(s, "_version").is_none_or(|(_, field, _)| !lists.is_list(&field.owner)));
            lists.graph.nodes[node].statements = statements;
        }
    }
}

/// Compilers join the calls of `AddWithResize` at the end of several branches. Each branch gets its own one again.
fn separate_calls(graph: &mut Graph) {
    let is_call = |s: &Stmt| matches!(s, Stmt::Expr(Expr::Call(Some(_), method, _)) if &*method.name == "AddWithResize");
    for node in 0..graph.nodes.len() {
        let Some(index) = graph.nodes[node].statements.iter().position(is_call) else { continue };
        // Only values which the call needs can be in front of it.
        let is_simple = |s: &Stmt| variable_assignment(s).is_some_and(|(_, value)| is_pure(value));
        let before: Vec<usize> = (0..graph.nodes.len()).filter(|n| graph.nodes[*n].end.targets().contains(&node)).collect();
        let is_part = before.iter().any(|n| matches!(graph.nodes[*n].end, End::Try(..)));
        if is_part || !(2..=MAX_BRANCHES).contains(&before.len()) || !graph.nodes[node].statements[..index].iter().all(is_simple) {
            continue;
        }
        let rest = graph.nodes.len();
        let mut after = graph.nodes[node].clone();
        after.statements.drain(..=index);
        graph.nodes.push(after);
        graph.nodes[node].statements.truncate(index + 1);
        graph.nodes[node].end = End::Jump(rest);
        for other in before.into_iter().skip(1) {
            let copy = graph.nodes.len();
            let content = graph.nodes[node].clone();
            graph.nodes.push(content);
            // The call can be the end of a loop around itself.
            let from = if other == node { rest } else { other };
            graph.nodes[from].end.targets_mut().into_iter().filter(|t| **t == node).for_each(|t| *t = copy);
        }
    }
}

fn single_values(graph: &Graph) -> Values {
    let mut result: HashMap<VarId, Option<Expr>> = HashMap::new();
    for statement in graph.nodes.iter().flat_map(|n| &n.statements) {
        if let Some((variable, value)) = variable_assignment(statement) {
            result.entry(variable).and_modify(|v| *v = None).or_insert_with(|| Some(value.clone()));
        }
    }
    result.into_iter().filter_map(|(variable, value)| Some((variable, value?))).collect()
}

struct Lists<'a> {
    code: &'a Code,
    values: Values,
    graph: &'a mut Graph,
}

/// The object and the value if a statement changes a field with a name
fn field_change<'a>(statement: &'a Stmt, name: &str) -> Option<(&'a Expr, &'a FieldRef, &'a Expr)> {
    match statement {
        Stmt::Expr(Expr::Assign(None, target, value)) => match &**target {
            Expr::Field(Some(list), field) if &*field.name == name => Some((list, field, value)),
            _ => None,
        },
        _ => None,
    }
}

impl Lists<'_> {
    /// The value behind variables and conversions
    fn origin<'e>(&'e self, mut value: &'e Expr) -> &'e Expr {
        for _ in 0..32 {
            value = match value {
                Expr::Variable(variable) => match self.values.get(variable) {
                    // Everything else can have changed since then, but not the variable.
                    Some(known @ (Expr::Variable(_) | Expr::Field(..) | Expr::Cast(..) | Expr::Property(..) | Expr::Call(..))) => known,
                    _ => return value,
                },
                Expr::Cast(_, inner) | Expr::As(inner, _) => inner,
                other => return other,
            };
        }
        value
    }

    fn is_same(&self, a: &Expr, b: &Expr) -> bool {
        a == b || self.origin(a) == self.origin(b)
    }

    fn is_list(&self, of: &Type) -> bool {
        self.code.definition(of).is_some_and(|id| &*self.code.get(id).name == "List`1")
    }

    fn before(&self, node: usize) -> Vec<usize> {
        let nodes = self.graph.nodes.iter().enumerate();
        nodes.filter(|(_, n)| n.end.targets().contains(&node)).map(|(i, _)| i).collect()
    }

    fn method(&self, list: &Type, name: &str) -> Option<Arc<MethodRef>> {
        let owner = self.code.definition(list)?;
        let index = self.code.get(owner).methods.iter().position(|m| &*m.name == name)? as u32;
        Some(Arc::new(definition_ref(self.code, list.clone(), MethodId { owner, index }, Vec::new())))
    }

    /// `_version++` on the only way to a place, which one call does
    fn remove_version(&mut self, list: &Expr, mut node: usize, mut end: usize) -> bool {
        for _ in 0..16 {
            for index in (0..end).rev() {
                let statement = &self.graph.nodes[node].statements[index];
                let Some((other, _, value)) = field_change(statement, "_version") else { continue };
                if !self.is_same(other, list) {
                    continue;
                }
                let value = match self.origin(value) {
                    Expr::Variable(variable) => self.values.get(variable),
                    other => Some(other),
                };
                let Some(Expr::Binary(BinaryOp::Add, old, count)) = value else { return false };
                match count.as_int() {
                    Some(1) => _ = self.graph.nodes[node].statements.remove(index),
                    // Two calls after each other
                    Some(count) if count > 1 => {
                        let rest = Expr::Binary(BinaryOp::Add, old.clone(), Box::new(Expr::int(count as i32 - 1)));
                        if let Stmt::Expr(Expr::Assign(_, _, value)) = &mut self.graph.nodes[node].statements[index] {
                            **value = rest;
                        }
                    }
                    _ => return false,
                }
                return true;
            }
            let before = self.before(node);
            let [only] = before[..] else { return false };
            node = only;
            end = self.graph.nodes[node].statements.len();
        }
        false
    }

    fn additions(&mut self) {
        for node in 0..self.graph.nodes.len() {
            let mut index = 0;
            while index < self.graph.nodes[node].statements.len() {
                self.addition(node, index);
                index += 1;
            }
        }
    }

    /// ```text
    /// list._version++;
    /// if (list._size < list._items.Length) { list._items[list._size++] = value; } else { list.AddWithResize(value); }
    /// ```
    fn addition(&mut self, node: usize, index: usize) -> Option<()> {
        let Stmt::Expr(Expr::Call(Some(list), method, arguments)) = &self.graph.nodes[node].statements[index] else { return None };
        if &*method.name != "AddWithResize" || !self.is_list(&method.owner) {
            return None;
        }
        let (list, arguments) = (list.clone(), arguments.clone());
        let add = self.method(&method.owner, "Add")?;
        // The start of the branch, which can have a node of its own for the call
        let mut start = node;
        let condition = loop {
            let before = self.before(start);
            let [only] = before[..] else { return None };
            match &self.graph.nodes[only].end {
                End::Branch(..) => break only,
                // What is in front of the call belongs to its value.
                End::Jump(_) => start = only,
                _ => return None,
            }
        };
        let End::Branch(_, a, b) = self.graph.nodes[condition].end else { return None };
        let mut other = if a == start { b } else { a };
        if a == b {
            return None;
        }
        // The other branch stores the value if there is space for it.
        let (mut has_size, mut has_item) = (false, false);
        for _ in 0..8 {
            if self.before(other).len() != 1 {
                break;
            }
            for statement in &self.graph.nodes[other].statements {
                if let Some((changed, ..)) = field_change(statement, "_size") {
                    has_size |= self.is_same(changed, &list);
                } else if let Stmt::Expr(Expr::Assign(None, target, _)) = statement {
                    has_item |= matches!(&**target, Expr::Element(..));
                }
            }
            match self.graph.nodes[other].end {
                End::Jump(next) if !(has_size && has_item) => other = next,
                _ => break,
            }
        }
        if !has_size || !has_item {
            return None;
        }
        self.graph.nodes[node].statements[index] = Stmt::Expr(Expr::Call(Some(list.clone()), add, arguments));
        let end = self.graph.nodes[condition].statements.len();
        self.graph.nodes[condition].end = End::Jump(start);
        if !self.remove_version(&list, node, index) {
            self.remove_version(&list, condition, end);
        }
        Some(())
    }

    fn clearings(&mut self) {
        for node in 0..self.graph.nodes.len() {
            let mut index = 0;
            while index < self.graph.nodes[node].statements.len() {
                self.clearing(node, index);
                index += 1;
            }
        }
    }

    /// ```text
    /// list._version++; int size = list._size; list._size = 0;
    /// if (size > 0) { Array.Clear(list._items, 0, size); }
    /// ```
    fn clearing(&mut self, node: usize, index: usize) -> Option<()> {
        let (list, field, value) = field_change(&self.graph.nodes[node].statements[index], "_size")?;
        if value.as_int() != Some(0) || !self.is_list(&field.owner) {
            return None;
        }
        let list = list.clone();
        let clear = self.method(&field.owner, "Clear")?;
        if !self.remove_version(&list, node, index) && !self.remove_later_version(&list, node, index) {
            return None;
        }
        // The position can be another one now.
        let statements = &self.graph.nodes[node].statements;
        let index =
            statements.iter().position(|s| field_change(s, "_size").is_some_and(|(l, _, v)| *l == list && v.as_int() == Some(0)))?;
        self.graph.nodes[node].statements[index] = Stmt::Expr(Expr::Call(Some(Box::new(list.clone())), clear, Vec::new()));
        // The items are set to null if they are objects.
        let mut current = node;
        for _ in 0..8 {
            match self.graph.nodes[current].end {
                End::Jump(next) if self.before(next).len() == 1 => {
                    if self.remove_array_clear(next, &list) {
                        break;
                    }
                    if !self.graph.nodes[next].statements.iter().all(is_quiet) {
                        break;
                    }
                    current = next;
                }
                End::Branch(_, a, b) => {
                    for start in [a, b] {
                        if self.remove_first_clear(start, &list) {
                            self.graph.nodes[current].end = End::Jump(start);
                            break;
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
        Some(())
    }

    fn remove_later_version(&mut self, list: &Expr, node: usize, index: usize) -> bool {
        let count = self.graph.nodes[node].statements.len();
        let is_version = |s: &Stmt| field_change(s, "_version").is_some_and(|(l, _, _)| self.is_same(l, list));
        let Some(place) = (index..count).find(|&i| is_version(&self.graph.nodes[node].statements[i])) else { return false };
        self.graph.nodes[node].statements.remove(place);
        true
    }

    /// Removes the same from the nodes which only follow one after the other.
    fn remove_first_clear(&mut self, mut node: usize, list: &Expr) -> bool {
        for _ in 0..4 {
            if self.before(node).len() != 1 {
                return false;
            }
            if self.remove_array_clear(node, list) {
                return true;
            }
            match self.graph.nodes[node].end {
                End::Jump(next) if self.graph.nodes[node].statements.iter().all(is_quiet) => node = next,
                _ => return false,
            }
        }
        false
    }

    /// Removes `Array.Clear(list._items, 0, size)` from the start of a node.
    fn remove_array_clear(&mut self, node: usize, list: &Expr) -> bool {
        let place = self.graph.nodes[node].statements.iter().position(|statement| match statement {
            Stmt::Expr(Expr::Call(None, method, arguments)) if &*method.name == "Clear" => {
                match arguments.first().map(|a| self.origin(a)) {
                    Some(Expr::Field(Some(other), field)) => &*field.name == "_items" && self.is_same(other, list),
                    _ => false,
                }
            }
            _ => false,
        });
        let Some(place) = place.filter(|&p| self.graph.nodes[node].statements[..p].iter().all(is_quiet)) else { return false };
        self.graph.nodes[node].statements.remove(place);
        true
    }
}

/// Whether a statement only computes a value
fn is_quiet(statement: &Stmt) -> bool {
    variable_assignment(statement).is_some_and(|(_, value)| is_pure(value))
}
