//! Turns the code which runs after exceptions into `catch` clauses and `finally` blocks.
//!
//! The calls which lead to a handler tell what is protected. The compiler puts a copy of a `finally` block at each place where the code
//! leaves the `try` statement. These copies are found by comparing them with the handler, and removed.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::ast::*;
use crate::decompile::flow::{replace_variable, variable_assignment};
use crate::decompile::stack::{End, Graph, Handler, HandlerKind, Node, NodeId};
use crate::decompile::types::Context;
use crate::model::Type;

/// Where a node of the graph comes from
#[derive(Clone, Debug, Default)]
pub struct NodeCode {
    /// The copy of the code: zero without exceptions, otherwise one more than the number of the handler
    pub context: usize,
    /// Whether the statements can throw, and the handler for them, if it is in this method
    pub throws: Option<Option<usize>>,
    /// The start of the code for exceptions, and the node before this one, which gives variables their values for it
    pub pad: Option<(NodeId, NodeId)>,
    /// The type and the variable, if this is the test of a `catch`. The branch leads to the code for it first.
    pub clause: Option<(Type, VarId)>,
}

/// What is known about a handler before its code is examined
pub struct HandlerStart {
    pub home: usize,
    pub pads: Vec<NodeId>,
    /// The node which takes the exception
    pub begin: Option<NodeId>,
    pub exception: Option<VarId>,
}

type Found<T> = Result<T, &'static str>;

struct Clause {
    of: Type,
    variable: VarId,
    start: NodeId,
    scope: usize,
}

struct Part {
    home: usize,
    exception: Option<VarId>,
    /// The first node after the program took the exception
    start: NodeId,
    /// The handler which gets the exception next
    parent: Option<usize>,
    is_finally: bool,
    clauses: Vec<Clause>,
    /// The scope of the protected code, and the one around the statement
    body: usize,
    around: usize,
}

/// A position: the node and the statement
type Position = (NodeId, usize);

/// Whether a method belongs to a state machine
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MethodKind {
    Normal,
    Iterator,
    Async,
}

/// A copy of a `finally` block in the code without exceptions
struct Copy {
    start: Position,
    end: Option<Position>,
    /// The nodes which belong to it, except for the first one
    nodes: Vec<NodeId>,
    /// The nodes for those of the handler
    node_of: HashMap<NodeId, NodeId>,
    seen: HashSet<NodeId>,
    variables: HashMap<VarId, VarId>,
}

struct Regions<'a, 'c> {
    context: &'c mut Context<'a>,
    nodes: Vec<Node>,
    codes: Vec<NodeCode>,
    parts: Vec<Part>,
    /// The number of the `catch` clause for the nodes of handlers
    clause_of: Vec<usize>,
    /// The scope of each node, if it is known
    scope_of: Vec<Option<usize>>,
    /// The scopes around the scopes
    scopes: Vec<usize>,
    /// The handlers whose `finally` blocks are run after a node
    leaves: HashMap<NodeId, usize>,
}

/// Adds the `try` statements. If that is not possible, only the code without exceptions is left.
pub fn add_handlers(
    context: &mut Context,
    graph: &mut Graph,
    codes: Vec<NodeCode>,
    starts: Vec<HandlerStart>,
    kind: MethodKind,
) -> Found<()> {
    let first = try_handlers(context, graph, codes.clone(), &starts, kind);
    if first.is_ok() || kind != MethodKind::Async {
        return first;
    }
    // The code which goes on after a pause jumps into the statements.
    let mut other = graph.clone();
    crate::decompile::machines::assume_first_state(&mut other.nodes);
    try_handlers(context, &mut other, codes, &starts, kind)?;
    *graph = other;
    Ok(())
}

fn try_handlers(context: &mut Context, graph: &mut Graph, codes: Vec<NodeCode>, starts: &[HandlerStart], kind: MethodKind) -> Found<()> {
    let count = graph.nodes.len();
    let mut regions = Regions {
        context,
        nodes: graph.nodes.clone(),
        codes,
        parts: Vec::new(),
        clause_of: vec![0; count],
        scope_of: vec![None; count],
        scopes: vec![0],
        leaves: HashMap::new(),
    };
    let is_debug = std::env::var_os("RIPPER_PADS").is_some();
    let result = regions.run(starts, kind == MethodKind::Iterator);
    if is_debug && result.is_err() {
        regions.dump(&format!("{result:?}"));
    }
    result?;
    *graph = Graph { nodes: regions.nodes, scopes: regions.scopes };
    compact(graph);
    Ok(())
}

/// Removes nodes which cannot be reached.
fn compact(graph: &mut Graph) {
    let is_reachable = graph.is_reachable();
    let mut number = vec![0; graph.nodes.len()];
    let mut next = 0;
    for (index, is_reachable) in is_reachable.iter().enumerate() {
        number[index] = next;
        next += usize::from(*is_reachable);
    }
    let mut index = 0;
    graph.nodes.retain(|_| {
        index += 1;
        is_reachable[index - 1]
    });
    for node in &mut graph.nodes {
        node.end.targets_mut().into_iter().for_each(|t| *t = number[*t]);
    }
}

impl Regions<'_, '_> {
    fn run(&mut self, starts: &[HandlerStart], is_iterator: bool) -> Found<()> {
        // Handlers whose calls are never reached do not matter.
        let mut is_used: Vec<bool> = starts.iter().map(|s| s.begin.is_some()).collect();
        for (index, start) in starts.iter().enumerate() {
            let begin = match start.begin {
                Some(begin) => begin,
                None if start.pads.is_empty() => 0,
                None => return Err("the exception is not taken"),
            };
            self.parts.push(Part {
                home: start.home,
                exception: start.exception,
                start: 0,
                parent: None,
                is_finally: false,
                clauses: Vec::new(),
                body: 0,
                around: 0,
            });
            if is_used[index] {
                self.check_start(&start.pads, begin)?;
                let End::Jump(next) = self.nodes[begin].end else { return Err("the exception is not used") };
                self.parts[index].start = next;
                self.classify(index)?;
                if is_iterator && self.is_disposal(index) {
                    is_used[index] = false;
                    for code in self.codes.iter_mut().filter(|c| c.throws == Some(Some(index))) {
                        code.throws = Some(None);
                    }
                }
            }
        }
        let used: Vec<usize> = (0..self.parts.len()).filter(|h| is_used[*h]).collect();
        if used.iter().any(|h| self.parts[*h].parent.is_some_and(|p| !is_used[p])) {
            return Err("the handler around another one is missing");
        }
        // A handler which is only needed for another one is still around the whole other statement.
        for _ in 0..used.len() {
            for &handler in &used {
                if let Some(inner) = self.parts[handler].home.checked_sub(1)
                    && self.parts[inner].parent == Some(handler)
                {
                    self.parts[handler].home = self.parts[inner].home;
                }
            }
        }
        self.add_scopes(&used)?;
        let mut inner_first = used.clone();
        inner_first.sort_by_key(|h| std::cmp::Reverse(self.depth(self.parts[*h].body)));
        for &handler in &inner_first {
            if std::env::var_os("RIPPER_PADS").is_some() {
                self.dump(&format!("before {handler}"));
            }
            let result = if self.parts[handler].is_finally { self.remove_copies(handler) } else { Ok(()) };
            if std::env::var_os("RIPPER_PADS").is_some() {
                eprintln!("{handler} {result:?}");
            }
            if result.is_err() {
                // The copies stay where they are.
                self.make_catch(handler);
            }
        }
        self.assign_scopes()?;
        // The code before an inner statement can only be added to it after it is known to be in the outer one.
        for &handler in inner_first.iter().rev() {
            self.extend_start(handler);
        }
        self.check_edges()?;
        for &handler in &inner_first {
            self.add_statement(handler)?;
        }
        for (node, scope) in self.nodes.iter_mut().zip(&self.scope_of) {
            node.scope = scope.unwrap_or(0);
        }
        Ok(())
    }

    /// The nodes to which some nodes lead, without some others
    fn reach(&self, starts: &[NodeId], is_allowed: &dyn Fn(NodeId) -> bool) -> Vec<NodeId> {
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut open: Vec<NodeId> = starts.to_vec();
        let mut result = Vec::new();
        while let Some(node) = open.pop() {
            if is_allowed(node) && seen.insert(node) {
                result.push(node);
                open.extend(self.nodes[node].end.targets());
            }
        }
        result.sort_unstable();
        result
    }

    /// Before the program takes the exception, nothing else happens. Values are only given to other variables there.
    fn check_start(&mut self, pads: &[NodeId], begin: NodeId) -> Found<()> {
        const OTHER: &str = "statements before the exception is taken";
        let mut inside: HashSet<NodeId> = HashSet::new();
        let mut ways: Vec<(NodeId, HashMap<VarId, Expr>)> = Vec::new();
        for &pad in pads {
            let mut values: HashMap<VarId, Expr> = HashMap::new();
            let mut seen = HashSet::new();
            let mut node = pad;
            while seen.insert(node) {
                for statement in &self.nodes[node].statements {
                    let value = match variable_assignment(statement) {
                        Some((variable, Expr::Variable(from))) => (variable, values.get(from).cloned().unwrap_or(Expr::Variable(*from))),
                        Some((variable, value @ Expr::Constant(_))) => (variable, value.clone()),
                        _ => return Err(OTHER),
                    };
                    values.insert(value.0, value.1);
                }
                match self.nodes[node].end {
                    _ if node == begin => break,
                    End::Jump(next) => node = next,
                    _ => return Err("a branch before the exception is taken"),
                }
            }
            inside.extend(seen);
            ways.push((pad, values));
        }
        let variables: BTreeSet<VarId> = ways.iter().flat_map(|w| w.1.keys().copied()).collect();
        if variables.is_empty() {
            return Ok(());
        }
        let mut same: HashMap<VarId, Expr> = HashMap::new();
        let mut different: Vec<VarId> = Vec::new();
        for variable in variables {
            let is_read = |e: &Expr| crate::decompile::stack::uses_variable(e, variable);
            let (mut is_used, mut is_changed) = (false, false);
            let all: Vec<Option<&Expr>> = ways.iter().map(|w| w.1.get(&variable)).collect();
            let is_source = |v: VarId| all.iter().any(|e| matches!(e, Some(Expr::Variable(from)) if *from == v));
            for (index, node) in self.nodes.iter().enumerate().filter(|(n, _)| !inside.contains(n)) {
                for statement in &node.statements {
                    statement.expressions(&mut |e| is_used |= is_read(e));
                    is_changed |= variable_assignment(statement)
                        .is_some_and(|(v, _)| v == variable || (self.codes[index].context != 0 && is_source(v)));
                }
                is_used |= node.end.expression().is_some_and(is_read);
            }
            match all[0] {
                _ if !is_used => {}
                Some(value) if !is_changed && all.iter().all(|e| *e == Some(value)) => {
                    same.insert(variable, value.clone());
                }
                _ => different.push(variable),
            }
        }
        for node in inside {
            self.nodes[node].statements.clear();
        }
        // Different values are already given to the variable before the exception.
        for (pad, values) in &ways {
            let copies: Vec<(VarId, Expr)> = different.iter().filter_map(|v| values.get(v).map(|e| (*v, e.clone()))).collect();
            if copies.iter().any(|(v, _)| copies.iter().any(|(other, e)| other != v && *e == Expr::Variable(*v))) {
                return Err("variables which get each other's value");
            }
            let places: Vec<NodeId> = self.codes.iter().filter_map(|c| c.pad.filter(|p| p.0 == *pad)).map(|p| p.1).collect();
            for place in places {
                let new = copies.iter().filter(|(v, e)| *e != Expr::Variable(*v));
                let new = new.map(|(v, e)| crate::decompile::flow::assignment(Expr::Variable(*v), e.clone()));
                self.nodes[place].statements.extend(new);
            }
        }
        let mut replace = |e: &mut Expr| {
            e.transform(&mut |part| {
                if let Expr::Variable(variable) = part
                    && let Some(value) = same.get(variable)
                {
                    *part = value.clone();
                }
            });
        };
        for node in self.nodes.iter_mut().filter(|_| !same.is_empty()) {
            node.statements.iter_mut().for_each(|s| s.expressions_mut(&mut |e| replace(e)));
            node.end.expression_mut().into_iter().for_each(&mut replace);
        }
        Ok(())
    }

    /// Whether a handler only runs the `finally` blocks of an iterator, which are not a part of its code
    fn is_disposal(&self, handler: usize) -> bool {
        let part = &self.parts[handler];
        let mut has_state = false;
        for (node, _) in self.nodes.iter().zip(&self.codes).filter(|(_, c)| c.context == handler + 1) {
            let mut look = |e: &Expr| has_state |= crate::decompile::machines::uses_state(e);
            node.statements.iter().for_each(|s| s.expressions(&mut look));
            node.end.expression().into_iter().for_each(&mut look);
        }
        part.home == 0 && part.is_finally && part.parent.is_none() && has_state
    }

    /// Finds the `catch` clauses, or that this is a `finally` block.
    fn classify(&mut self, handler: usize) -> Found<()> {
        let context = handler + 1;
        let mut current = self.parts[handler].start;
        let mut seen = HashSet::new();
        let mut tests: HashSet<NodeId> = HashSet::new();
        let mut passed = Vec::new();
        let mut ends: Vec<NodeId> = Vec::new();
        while seen.insert(current) && self.codes[current].context == context {
            let node = &self.nodes[current];
            if let Some((of, variable)) = self.codes[current].clause.clone() {
                let End::Branch(_, start, other) = node.end else { break };
                if !node.statements.is_empty() {
                    return Err("statements before the test of a type");
                }
                tests.extend(passed.drain(..));
                tests.insert(current);
                self.parts[handler].clauses.push(Clause { of, variable, start, scope: 0 });
                current = other;
                continue;
            }
            match node.end {
                End::Jump(next) if node.statements.is_empty() => {
                    passed.push(current);
                    current = next;
                }
                End::Throw(None) if !self.parts[handler].clauses.is_empty() && node.statements.is_empty() => {
                    ends.push(current);
                    break;
                }
                _ if !self.parts[handler].clauses.is_empty() => return Err("something else after the tests of the types"),
                _ => break,
            }
        }
        if self.parts[handler].clauses.is_empty() {
            self.parts[handler].is_finally = true;
            for node in self.reach(&[self.parts[handler].start], &|n| self.codes[n].context == context) {
                match self.nodes[node].end {
                    End::Throw(None) => ends.push(node),
                    _ if self.codes[node].clause.is_some() => return Err("the test of a type after other code"),
                    _ => {}
                }
            }
        }
        let mut parents: Vec<Option<usize>> = ends.iter().map(|e| self.codes[*e].throws.flatten()).collect();
        parents.sort_unstable();
        parents.dedup();
        self.parts[handler].parent = match parents[..] {
            [parent] => parent,
            [] if self.parts.len() == 1 => None,
            [] => return Err("a handler which does not throw the exception again"),
            _ => return Err("a handler which throws to several others"),
        };
        // Each clause has its own code.
        let mut owned: HashSet<NodeId> = HashSet::new();
        for index in 0..self.parts[handler].clauses.len() {
            let start = self.parts[handler].clauses[index].start;
            let body = self.reach(&[start], &|n| self.codes[n].context == context && !tests.contains(&n) && !ends.contains(&n));
            let mut copies: HashMap<NodeId, NodeId> = HashMap::new();
            for &node in &body {
                if !owned.insert(node) {
                    copies.insert(node, self.nodes.len());
                    self.add_node(self.nodes[node].clone(), self.codes[node].clone(), None);
                }
            }
            for node in body {
                let node = copies.get(&node).copied().unwrap_or(node);
                self.clause_of[node] = index;
                self.nodes[node].end.targets_mut().into_iter().for_each(|t| *t = copies.get(t).copied().unwrap_or(*t));
            }
            if let Some(copy) = copies.get(&start) {
                self.parts[handler].clauses[index].start = *copy;
            }
        }
        Ok(())
    }

    fn add_node(&mut self, node: Node, code: NodeCode, scope: Option<usize>) -> NodeId {
        self.nodes.push(node);
        self.codes.push(code);
        self.clause_of.push(0);
        self.scope_of.push(scope);
        self.nodes.len() - 1
    }

    /// Creates the scopes for the protected code and the handlers.
    fn add_scopes(&mut self, handlers: &[usize]) -> Found<()> {
        for &handler in handlers {
            let mut new = || {
                self.scopes.push(0);
                self.scopes.len() - 1
            };
            let part = &mut self.parts[handler];
            part.body = new();
            if part.is_finally {
                let variable = part.exception.unwrap_or(0);
                part.clauses.push(Clause { of: Type::OBJECT, variable, start: part.start, scope: new() });
            } else {
                part.clauses.iter_mut().for_each(|c| c.scope = new());
            }
        }
        for &handler in handlers {
            let Part { home, parent, .. } = self.parts[handler];
            let around = match parent {
                Some(parent) if self.parts[parent].home == home => self.parts[parent].body,
                // The statement is in the handler of another one, which throws to the same handler.
                _ if home > 0 && self.parts[home - 1].parent == parent => {
                    let is_thrower = |n: &NodeId| self.codes[*n].context == home && self.codes[*n].throws == Some(Some(handler));
                    let thrower = (0..self.nodes.len()).find(is_thrower).ok_or("a handler for nothing")?;
                    self.parts[home - 1].clauses.get(self.clause_of[thrower]).ok_or("a handler for nothing")?.scope
                }
                None if home == 0 => 0,
                _ => return Err("a handler in another one"),
            };
            self.parts[handler].around = around;
            self.scopes[self.parts[handler].body] = around;
            for clause in &self.parts[handler].clauses {
                self.scopes[clause.scope] = around;
            }
        }
        // Each scope must lead to the whole method.
        for scope in 0..self.scopes.len() {
            let (mut current, mut steps) = (scope, 0);
            while current != 0 {
                current = self.scopes[current];
                steps += 1;
                if steps > self.scopes.len() {
                    return Err("handlers which are inside of each other");
                }
            }
        }
        Ok(())
    }

    fn depth(&self, mut scope: usize) -> usize {
        let mut result = 0;
        while scope != 0 {
            scope = self.scopes[scope];
            result += 1;
        }
        result
    }

    fn is_within(&self, mut scope: usize, around: usize) -> bool {
        while scope != around {
            if scope == 0 {
                return false;
            }
            scope = self.scopes[scope];
        }
        true
    }

    fn common(&self, mut a: usize, mut b: usize) -> usize {
        while !self.is_within(b, a) {
            a = self.scopes[a];
        }
        while !self.is_within(a, b) {
            b = self.scopes[b];
        }
        a
    }

    /// Whether an exception for a handler can come to another one later
    fn leads_to(&self, handler: Option<usize>, outer: usize) -> bool {
        let mut current = handler;
        let mut steps = 0;
        while let Some(handler) = current.filter(|_| steps <= self.parts.len()) {
            if handler == outer {
                return true;
            }
            current = self.parts[handler].parent;
            steps += 1;
        }
        false
    }

    /// The nodes which can be reached, also by exceptions
    fn used_nodes(&self) -> Vec<bool> {
        let mut result = vec![false; self.nodes.len()];
        let mut open = vec![0];
        while let Some(node) = open.pop() {
            if std::mem::replace(&mut result[node], true) {
                continue;
            }
            open.extend(self.nodes[node].end.targets());
            if let Some(Some(handler)) = self.codes[node].throws {
                open.extend(self.parts.get(handler).into_iter().flat_map(|p| p.clauses.iter().map(|c| c.start)));
            }
        }
        result
    }

    /// Removes the copies of a `finally` block.
    fn remove_copies(&mut self, handler: usize) -> Found<()> {
        let part = &self.parts[handler];
        let (home, context) = (part.home, handler + 1);
        if let Some(exception) = part.exception {
            let reads = |n: usize| {
                let mut result = false;
                let mut look = |e: &Expr| result |= crate::decompile::stack::uses_variable(e, exception);
                self.nodes[n].statements.iter().for_each(|s| s.expressions(&mut look));
                self.nodes[n].end.expression().into_iter().for_each(&mut look);
                result
            };
            if (0..self.nodes.len()).any(|n| self.codes[n].context == context && reads(n)) {
                return Err("the exception is used");
            }
        }
        let is_used = self.used_nodes();
        let body = self.reach(&[self.parts[handler].start], &|_| true);
        if body.iter().any(|n| self.codes[*n].context != context || matches!(self.nodes[*n].end, End::Return(_))) {
            return Err("a jump out of a finally block");
        }
        let mut open: VecDeque<Position> = VecDeque::new();
        let mut starts: HashSet<NodeId> = HashSet::new();
        for node in (0..self.nodes.len()).filter(|n| is_used[*n]) {
            let code = &self.codes[node];
            if code.context == home && code.throws.is_some_and(|t| self.leads_to(t, handler)) {
                open.push_back((node, usize::from(!self.nodes[node].statements.is_empty())));
            }
            let is_inner = code.context > 0 && code.context != context && self.leads_to(Some(code.context - 1), handler);
            if is_inner {
                for target in self.nodes[node].end.targets() {
                    if self.codes[target].context == home && starts.insert(target) {
                        open.push_back((target, 0));
                    }
                }
            }
        }
        let mut seen: HashSet<Position> = HashSet::new();
        let mut copies: Vec<Copy> = Vec::new();
        while let Some((node, mut index)) = open.pop_front() {
            while seen.insert((node, index)) {
                let is_jump = index == self.nodes[node].statements.len() && matches!(self.nodes[node].end, End::Jump(_));
                if !is_jump && let Some(copy) = self.find_copy(handler, (node, index)) {
                    copies.push(copy);
                    break;
                }
                if index == 0 && self.codes[node].throws.is_some_and(|t| !self.leads_to(t, handler)) {
                    return Err("code after a try statement without its finally block");
                }
                if index < self.nodes[node].statements.len() {
                    index += 1;
                    continue;
                }
                match self.nodes[node].end {
                    End::Return(_) => return Err("a return without the finally block"),
                    End::Throw(_) => {}
                    _ => {
                        for target in self.nodes[node].end.targets() {
                            if self.codes[target].context != home {
                                return Err("a jump into a handler");
                            }
                            if starts.insert(target) {
                                open.push_back((target, 0));
                            }
                        }
                    }
                }
                break;
            }
        }
        if copies.is_empty() {
            return Err("a finally block without copies");
        }
        let mut owned: HashSet<NodeId> = HashSet::new();
        for copy in &copies {
            let mut nodes: HashSet<NodeId> = copy.nodes.iter().copied().chain([copy.start.0]).collect();
            if let Some((node, index)) = copy.end {
                if index == 0 {
                    nodes.remove(&node)
                } else {
                    nodes.insert(node)
                };
            }
            if nodes.into_iter().any(|n| !owned.insert(n)) {
                return Err("copies of a finally block which have the same code");
            }
        }
        for copy in &copies {
            self.check_copy(copy, &is_used)?;
        }
        for copy in copies {
            let Some((mut end, index)) = copy.end else { continue };
            if index > 0 {
                end = self.split((end, index));
            }
            let (node, index) = copy.start;
            self.nodes[node].statements.truncate(index);
            self.nodes[node].end = End::Jump(end);
            if index == 0 {
                self.codes[node].throws = None;
            }
            self.leaves.insert(node, handler);
        }
        Ok(())
    }

    /// Moves everything after a position into a new node.
    fn split(&mut self, (node, index): Position) -> NodeId {
        let statements = self.nodes[node].statements.split_off(index);
        let end = std::mem::replace(&mut self.nodes[node].end, End::Return(None));
        let new = Node { statements, end, offset: self.nodes[node].offset, scope: 0 };
        let mut code = self.codes[node].clone();
        // Only the first statement can throw.
        code.throws = None;
        let new = self.add_node(new, code, self.scope_of[node]);
        self.clause_of[new] = self.clause_of[node];
        self.nodes[node].end = End::Jump(new);
        if let Some(handler) = self.leaves.remove(&node) {
            self.leaves.insert(new, handler);
        }
        new
    }

    /// Whether nothing else needs a copy of a `finally` block
    fn check_copy(&self, copy: &Copy, is_used: &[bool]) -> Found<()> {
        let Some((end, end_index)) = copy.end else { return Err("a finally block without an end") };
        let inner: HashSet<NodeId> = copy.nodes.iter().copied().filter(|n| *n != end || end_index > 0).collect();
        for (index, node) in self.nodes.iter().enumerate().filter(|(n, _)| is_used[*n]) {
            if index != copy.start.0 && !inner.contains(&index) && node.end.targets().iter().any(|t| inner.contains(t)) {
                return Err("a jump into a copy of a finally block");
            }
        }
        // The values of the copy are not used after it.
        let is_removed = |node: NodeId, index: usize| {
            (node == copy.start.0 && index >= copy.start.1 || inner.contains(&node)) && !(node == end && index >= end_index)
        };
        let mut changed: HashSet<VarId> = HashSet::new();
        let mut needed: Vec<VarId> = Vec::new();
        for (node, _) in is_used.iter().enumerate().filter(|(n, used)| **used && *n < self.nodes.len()) {
            let statements = &self.nodes[node].statements;
            for (index, statement) in statements.iter().enumerate() {
                if !is_removed(node, index) {
                    statement.expressions(&mut |e| read(e, &mut needed));
                } else if let Some((variable, _)) = variable_assignment(statement) {
                    changed.insert(variable);
                }
            }
            if !is_removed(node, statements.len())
                && let Some(value) = self.nodes[node].end.expression()
            {
                read(value, &mut needed);
            }
        }
        if needed.iter().any(|v| changed.contains(v)) { Err("a value of a finally block which is used after it") } else { Ok(()) }
    }

    /// Compares the `finally` block with the code at a position.
    fn find_copy(&self, handler: usize, start: Position) -> Option<Copy> {
        let first = self.parts[handler].start;
        let mut copy =
            Copy { start, end: None, nodes: Vec::new(), node_of: HashMap::new(), seen: HashSet::from([first]), variables: HashMap::new() };
        if start.1 == 0 {
            copy.node_of.insert(first, start.0);
        }
        (self.compare(&mut copy, (first, 0), start, 0) && copy.end.is_some()).then_some(copy)
    }

    fn compare(&self, copy: &mut Copy, mut expected: Position, mut found: Position, depth: u32) -> bool {
        const MAX_DEPTH: u32 = 32;
        if depth > MAX_DEPTH {
            return false;
        }
        loop {
            let (theirs, ours) = (&self.nodes[expected.0], &self.nodes[found.0]);
            let is_end = found.1 == ours.statements.len();
            // Jumps do not matter, because the copies can be split differently.
            let their_jump = match theirs.end {
                End::Jump(target) if expected.1 == theirs.statements.len() => Some(target),
                _ => None,
            };
            let our_jump = match ours.end {
                End::Jump(target) if is_end && !self.leaves.contains_key(&found.0) => Some(target),
                _ => None,
            };
            if let Some(joined) = their_jump.and_then(|t| copy.node_of.get(&t)) {
                let mut place = found;
                // The other path can have more nodes in between.
                for _ in 0..8 {
                    if place == (*joined, 0) {
                        return true;
                    }
                    let node = &self.nodes[place.0];
                    match node.end {
                        End::Jump(target) if place.1 == node.statements.len() => {
                            if place.0 != copy.start.0 && !copy.nodes.contains(&place.0) {
                                copy.nodes.push(place.0);
                            }
                            place = (target, 0);
                        }
                        _ => return false,
                    }
                }
                return false;
            }
            if let Some(target) = our_jump {
                if found.0 != copy.start.0 && !copy.nodes.contains(&found.0) {
                    copy.nodes.push(found.0);
                }
                if target == copy.start.0 || copy.nodes.contains(&target) || self.codes[target].context != self.codes[found.0].context {
                    return false;
                }
                found = (target, 0);
                continue;
            }
            if let Some(target) = their_jump {
                if !copy.seen.insert(target) {
                    return false;
                }
                if found.1 == 0 {
                    copy.node_of.insert(target, found.0);
                }
                expected = (target, 0);
                continue;
            }
            let is_their_end = expected.1 == theirs.statements.len();
            if is_their_end && matches!(theirs.end, End::Throw(None)) {
                return match copy.end {
                    Some(end) => end == found,
                    None => {
                        copy.end = Some(found);
                        // The nodes before the end belong to the copy.
                        if found.1 > 0 && found.0 != copy.start.0 {
                            copy.nodes.push(found.0);
                        }
                        true
                    }
                };
            }
            if is_their_end != is_end {
                return false;
            }
            if !is_their_end {
                if !self.is_same_statement(copy, &theirs.statements[expected.1], &ours.statements[found.1]) {
                    return false;
                }
                expected.1 += 1;
                found.1 += 1;
                continue;
            }
            if found.0 != copy.start.0 && !copy.nodes.contains(&found.0) {
                copy.nodes.push(found.0);
            }
            let is_same_value = match (theirs.end.expression(), ours.end.expression()) {
                (Some(a), Some(b)) => self.is_same(copy, a, b),
                (a, b) => a.is_none() && b.is_none(),
            };
            return match (&theirs.end, &ours.end) {
                _ if !is_same_value => false,
                (End::Throw(Some(_)), End::Throw(Some(_))) => true,
                (End::Branch(_, a, b), End::Branch(_, c, d)) => [(*a, *c), (*b, *d)].into_iter().all(|(their_arm, arm)| {
                    if let Some(known) = copy.node_of.get(&their_arm) {
                        return *known == arm;
                    }
                    if !copy.seen.insert(their_arm) || arm == copy.start.0 {
                        return false;
                    }
                    copy.node_of.insert(their_arm, arm);
                    self.compare(copy, (their_arm, 0), (arm, 0), depth + 1)
                }),
                _ => false,
            };
        }
    }

    fn is_same_statement(&self, copy: &mut Copy, theirs: &Stmt, ours: &Stmt) -> bool {
        match (variable_assignment(theirs), variable_assignment(ours)) {
            (Some((a, x)), Some((b, y))) => {
                if self.context.variable_type(a) != self.context.variable_type(b) || !self.is_same(copy, x, y) {
                    return false;
                }
                copy.variables.insert(a, b);
                true
            }
            (None, None) => {
                let (mut a, mut b) = (Vec::new(), Vec::new());
                theirs.expressions(&mut |e| a.push(e.clone()));
                ours.expressions(&mut |e| b.push(e.clone()));
                std::mem::discriminant(theirs) == std::mem::discriminant(ours)
                    && a.len() == b.len()
                    && a.iter().zip(&b).all(|(a, b)| self.is_same(copy, a, b))
            }
            _ => false,
        }
    }

    fn is_same(&self, copy: &mut Copy, theirs: &Expr, ours: &Expr) -> bool {
        if theirs == ours && copy.variables.is_empty() {
            return true;
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        theirs.visit(&mut |e| {
            if let Expr::Variable(v) = e {
                a.push(*v)
            }
        });
        ours.visit(&mut |e| {
            if let Expr::Variable(v) = e {
                b.push(*v)
            }
        });
        if a.len() != b.len() {
            return false;
        }
        // Variables whose address is used the first time
        for (x, y) in a.iter().zip(&b).filter(|(x, y)| x != y) {
            if !copy.variables.contains_key(x) && self.context.variable_type(*x) == self.context.variable_type(*y) {
                copy.variables.insert(*x, *y);
            }
        }
        let mut changed = theirs.clone();
        // All of them change at the same time.
        let offset = self.context.variables.len() as VarId;
        a.sort_unstable();
        a.dedup();
        for x in &a {
            replace_variable(&mut changed, *x, &Expr::Variable(copy.variables.get(x).copied().unwrap_or(*x) + offset));
        }
        for y in b {
            replace_variable(&mut changed, y + offset, &Expr::Variable(y));
        }
        changed == *ours
    }

    /// Turns a `finally` block into `catch { …; throw; }`.
    fn make_catch(&mut self, handler: usize) {
        let part = &mut self.parts[handler];
        part.is_finally = false;
        if let Some(clause) = part.clauses.first_mut() {
            clause.of = self.context.system_type("Exception");
            clause.variable = match part.exception {
                Some(known) => known,
                None => self.context.add_variable(self.context.system_type("Exception")),
            };
        }
    }

    /// The scope for the code of a copy which is in no other statement
    fn base(&self, node: NodeId) -> usize {
        match self.codes[node].context {
            0 => 0,
            context => self.parts[context - 1].clauses.get(self.clause_of[node]).map_or(0, |c| c.scope),
        }
    }

    /// Finds the scope of each node.
    fn assign_scopes(&mut self) -> Found<()> {
        let is_used = self.used_nodes();
        for node in 0..self.nodes.len() {
            if !is_used[node] {
                continue;
            }
            let left = self.leaves.get(&node).map(|h| self.parts[*h].body);
            let known = match self.codes[node].throws {
                Some(Some(handler)) if self.parts[handler].home == self.codes[node].context => Some(self.parts[handler].body),
                Some(_) => Some(self.base(node)),
                None => None,
            };
            self.scope_of[node] = known.or(left);
            // The end of the protected code
            if let (Some(known), Some(left)) = (known, left)
                && known != left
            {
                let new = self.split((node, self.nodes[node].statements.len()));
                self.scope_of[new] = Some(left);
            }
        }
        let is_used = self.used_nodes();
        let count = self.nodes.len();
        let mut before: Vec<Vec<NodeId>> = vec![Vec::new(); count];
        for node in (0..count).filter(|n| is_used[*n]) {
            self.nodes[node].end.targets().into_iter().for_each(|t| before[t].push(node));
        }
        // The start of a part without jumps belongs to the first call in it.
        self.scope_of[0] = Some(0);
        for first in (1..count).filter(|n| is_used[*n]) {
            if self.scope_of[first].is_some()
                || matches!(before[first][..], [other] if other != 0 && matches!(self.nodes[other].end, End::Jump(_)))
            {
                continue;
            }
            let mut passed = vec![first];
            let mut current = first;
            while let End::Jump(next) = self.nodes[current].end
                && self.scope_of[next].is_none()
                && before[next].len() == 1
                && !passed.contains(&next)
            {
                passed.push(next);
                current = next;
            }
            if let End::Jump(next) = self.nodes[current].end
                && before[next].len() == 1
                && let Some(scope) = self.scope_of[next]
                && self.codes[next].throws.is_some()
            {
                passed.into_iter().for_each(|n| self.scope_of[n] = Some(scope));
            }
        }
        let free: Vec<NodeId> = (0..count).filter(|n| is_used[*n] && self.scope_of[*n].is_none()).collect();
        let mut starts: HashSet<NodeId> = HashSet::from([0]);
        starts.extend(self.parts.iter().flat_map(|p| p.clauses.iter().map(|c| c.start)));
        for _ in 0..count * 4 {
            let mut has_changed = false;
            for &node in &free {
                let mut result = starts.contains(&node).then(|| self.base(node));
                for &other in &before[node] {
                    let Some(mut scope) = self.scope_of[other] else { continue };
                    if let Some(handler) = self.leaves.get(&other) {
                        scope = self.parts[*handler].around;
                    } else if self.codes[other].context != self.codes[node].context {
                        // The end of a handler
                        let Some(part) = self.codes[other].context.checked_sub(1).map(|h| &self.parts[h]) else { continue };
                        scope = part.around;
                    }
                    result = Some(result.map_or(scope, |r| self.common(r, scope)));
                }
                if result.is_some() && result != self.scope_of[node] {
                    self.scope_of[node] = result;
                    has_changed = true;
                }
            }
            if !has_changed {
                break;
            }
        }
        if free.iter().any(|n| self.scope_of[*n].is_none()) { Err("code without a place") } else { Ok(()) }
    }

    /// The nodes at which the protected code of a handler starts
    fn starts_of(&self, handler: usize) -> Vec<NodeId> {
        let is_used = self.used_nodes();
        let body = self.parts[handler].body;
        let is_inside = |n: NodeId| self.scope_of[n].is_some_and(|s| self.is_within(s, body));
        let mut result: Vec<NodeId> = (0..self.nodes.len())
            .filter(|n| is_used[*n] && !is_inside(*n))
            .flat_map(|n| self.nodes[n].end.targets())
            .filter(|t| is_inside(*t))
            .collect();
        result.sort_unstable();
        result.dedup();
        result
    }

    /// Code which cannot throw at the start of a `try` statement, such as a condition, is a part of it if there would be several starts.
    fn extend_start(&mut self, handler: usize) {
        let starts = self.starts_of(handler);
        let Part { body, around, home, .. } = self.parts[handler];
        if starts.len() < 2 || starts.iter().any(|s| self.codes[*s].context != home) {
            return;
        }
        let is_used = self.used_nodes();
        let mut before: Vec<Vec<NodeId>> = vec![Vec::new(); self.nodes.len()];
        for node in (0..self.nodes.len()).filter(|n| is_used[*n]) {
            self.nodes[node].end.targets().into_iter().for_each(|t| before[t].push(node));
        }
        let is_inside = |n: NodeId| self.scope_of[n].is_some_and(|s| self.is_within(s, body));
        let is_free = |n: NodeId| self.scope_of[n] == Some(around) && self.codes[n].throws.is_none() && !self.leaves.contains_key(&n);
        // The last node through which all ways to the starts lead, if everything in between is free
        let mut added: HashSet<NodeId> = HashSet::new();
        let mut open: Vec<NodeId> = starts.clone();
        let mut heads: HashSet<NodeId> = HashSet::new();
        loop {
            while let Some(node) = open.pop() {
                for &other in &before[node] {
                    if !is_inside(other) && !added.contains(&other) {
                        heads.insert(other);
                    }
                }
            }
            if heads.len() == 1 {
                break;
            }
            // A node all of whose ways lead to what is known already
            let is_known = |n: &NodeId| added.contains(n) || is_inside(*n);
            let next = heads.iter().copied().find(|h| *h != 0 && is_free(*h) && self.nodes[*h].end.targets().iter().all(is_known));
            let Some(next) = next else { return };
            heads.remove(&next);
            added.insert(next);
            open.push(next);
        }
        let Some(&head) = heads.iter().next() else { return };
        if self.scope_of[head] != Some(around) || !self.nodes[head].end.targets().iter().all(|t| added.contains(t) || is_inside(*t)) {
            return;
        }
        let head = if head == 0 || !is_free(head) || !self.nodes[head].statements.is_empty() {
            self.split((head, self.nodes[head].statements.len()))
        } else {
            head
        };
        self.scope_of[head] = Some(body);
        added.into_iter().for_each(|n| self.scope_of[n] = Some(body));
    }

    /// Checks that nothing jumps into or out of the statements in a way which C# does not have.
    fn check_edges(&self) -> Found<()> {
        let is_used = self.used_nodes();
        let body_of: HashMap<usize, usize> = self.parts.iter().enumerate().filter(|(_, p)| p.body > 0).map(|(h, p)| (p.body, h)).collect();
        let handler_of: HashMap<usize, usize> =
            self.parts.iter().enumerate().flat_map(|(h, p)| p.clauses.iter().map(move |c| (c.scope, h))).collect();
        for node in (0..self.nodes.len()).filter(|n| is_used[*n]) {
            let Some(from) = self.scope_of[node] else { return Err("code without a place") };
            let around = |stop: usize| {
                let mut result = Vec::new();
                let mut current = from;
                while current != stop && current != 0 {
                    result.push(current);
                    current = self.scopes[current];
                }
                result
            };
            let is_finally = |scope: &usize| handler_of.get(scope).is_some_and(|h| self.parts[*h].is_finally);
            let protects = |scope: &usize| body_of.get(scope).copied().filter(|h| self.parts[*h].is_finally);
            match self.nodes[node].end {
                End::Return(_) if around(0).iter().any(|s| is_finally(s) || protects(s).is_some()) => {
                    return Err("a return without the finally block");
                }
                End::Throw(None) if !around(0).iter().any(|s| handler_of.get(s) == self.codes[node].context.checked_sub(1).as_ref()) => {
                    return Err("an exception which is thrown again somewhere else");
                }
                _ => {}
            }
            for target in self.nodes[node].end.targets() {
                let Some(to) = self.scope_of[target] else { return Err("code without a place") };
                let common = self.common(from, to);
                let mut left = self.leaves.get(&node).copied();
                for scope in around(common) {
                    if is_finally(&scope) {
                        return Err("a jump out of a finally block");
                    }
                    if let Some(handler) = protects(&scope)
                        && left.take() != Some(handler)
                    {
                        return Err("a jump out of a try statement without its finally block");
                    }
                }
                if left.is_some() {
                    return Err("a finally block outside of its try statement");
                }
                let mut current = to;
                while current != common {
                    if !body_of.contains_key(&current) {
                        return Err("a jump into a handler");
                    }
                    current = self.scopes[current];
                }
            }
        }
        Ok(())
    }

    /// Adds the node from which the protected code and the handlers can be reached.
    fn add_statement(&mut self, handler: usize) -> Found<()> {
        let start = match self.starts_of(handler)[..] {
            [start] => start,
            [] => return Err("a try statement without a start"),
            _ => return Err("a try statement with several starts"),
        };
        let Part { body, around, home, is_finally, .. } = self.parts[handler];
        let offset = self.nodes[start].offset;
        let mut handlers = Vec::new();
        let clauses: Vec<(Type, VarId, NodeId, usize)> =
            self.parts[handler].clauses.iter().map(|c| (c.of.clone(), c.variable, c.start, c.scope)).collect();
        for (of, variable, first, scope) in clauses {
            let new = Node { statements: Vec::new(), end: End::Jump(first), offset: self.nodes[first].offset, scope };
            let new = self.add_node(new, NodeCode { context: handler + 1, ..NodeCode::default() }, Some(scope));
            handlers.push(Handler { start: new, kind: if is_finally { HandlerKind::Finally } else { HandlerKind::Catch(of, variable) } });
            if is_finally {
                for node in 0..self.nodes.len() {
                    if self.codes[node].context == handler + 1 && matches!(self.nodes[node].end, End::Throw(None)) {
                        self.nodes[node].end = End::EndFinally;
                    }
                }
            }
        }
        let statement = Node { statements: Vec::new(), end: End::Try(start, handlers), offset, scope: around };
        let statement = self.add_node(statement, NodeCode { context: home, ..NodeCode::default() }, Some(around));
        for node in 0..statement {
            if !self.scope_of[node].is_some_and(|s| self.is_within(s, body)) {
                self.nodes[node].end.targets_mut().into_iter().filter(|t| **t == start).for_each(|t| *t = statement);
            }
        }
        Ok(())
    }
}

fn read(value: &Expr, result: &mut Vec<VarId>) {
    match value {
        Expr::Variable(variable) => result.push(*variable),
        Expr::Assign(None, target, inner) if matches!(**target, Expr::Variable(_)) => read(inner, result),
        other => other.parts(&mut |part| read(part, result)),
    }
}

// DEBUG
fn brief(value: &Expr) -> String {
    match value {
        Expr::Variable(v) => format!("v{v}"),
        Expr::Constant(c) => format!("{c:?}"),
        other => {
            let mut parts = Vec::new();
            other.parts(&mut |p| parts.push(brief(p)));
            let name = match other {
                Expr::Call(_, m, _) => format!("call {}", m.name),
                Expr::New(m, ..) => format!("new {:.40}", format!("{:?}", m.owner)),
                Expr::Field(_, f) => format!("field {}", f.name),
                other => format!("{other:?}").split(['(', ' ']).next().unwrap_or_default().to_owned(),
            };
            format!("{name}({})", parts.join(", "))
        }
    }
}

impl Regions<'_, '_> {
    fn dump(&self, title: &str) {
        eprintln!("== {title}; scopes {:?}", self.scopes);
        for (h, p) in self.parts.iter().enumerate() {
            let clauses: Vec<_> = p.clauses.iter().map(|c| (c.start, c.scope)).collect();
            eprintln!(
                "handler {h}: home {} start {} parent {:?} finally {} body {} around {} {clauses:?}",
                p.home, p.start, p.parent, p.is_finally, p.body, p.around
            );
        }
        let used = self.used_nodes();
        for (n, node) in self.nodes.iter().enumerate().filter(|(n, _)| used[*n] || self.codes[*n].context != 0) {
            let code = &self.codes[n];
            eprintln!(
                "{n}: ctx {} throws {:?} scope {:?} leaves {:?} @{:x}",
                code.context,
                code.throws,
                self.scope_of[n],
                self.leaves.get(&n),
                node.offset
            );
            for s in &node.statements {
                let mut parts = Vec::new();
                s.expressions(&mut |e| parts.push(brief(e)));
                eprintln!("      {}", parts.join("; "));
            }
            let end = node.end.expression().map(brief).unwrap_or_default();
            eprintln!("   -> {} {end} {:?}", format!("{:?}", node.end).split(['(', ' ']).next().unwrap_or_default(), node.end.targets());
        }
    }
}
