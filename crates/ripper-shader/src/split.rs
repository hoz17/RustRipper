//! Gives each value a variable of its own.
//!
//! The compiled programs use few variables for many values. Here, all writes whose values can reach the same read belong
//! together, and get one variable with only the components which are read.

use crate::ir::*;

/// The number of the value in each component of each variable, or 0 if nothing was written yet
type State = Vec<u32>;

struct Splitter<'a> {
    function: &'a Function,
    /// For each variable, whether it is split
    is_split: Vec<bool>,
    /// The values: the variable they belong to
    owners: Vec<VarId>,
    /// Values which are one of several others, depending on where the program came from
    choices: Vec<Vec<u32>>,
    /// The components of each value which are read
    reads: Vec<u8>,
    around: Vec<Around>,
}

/// The states at the ends of a loop or switch
struct Around {
    is_loop: bool,
    breaks: Vec<State>,
    continues: Vec<State>,
}

const FIRST: usize = 1 << 24;

/// The variable and the components of a simple target or value
pub fn simple(value: &Expr) -> Option<(VarId, Vec<u8>)> {
    match &value.kind {
        Kind::Var(id) => Some((*id, (0..value.size()).collect())),
        Kind::Swizzle(inner, components) => match inner.kind {
            Kind::Var(id) => Some((id, components.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// Splits the local variables of a function, and removes writes which are never read.
pub fn split(function: &mut Function) {
    let mut is_split: Vec<bool> =
        function.variables.iter().map(|v| v.storage == Storage::Local && matches!(v.ty, Type::Vector(..)) && v.table.is_empty()).collect();
    // Components with a computed number belong to the whole variable.
    for_each_statement(&function.body, &mut |s| {
        if let Stmt::Assign(target, _) = s
            && simple(target).is_none()
        {
            let mut base = target;
            while let Kind::Index(inner, _) | Kind::Swizzle(inner, _) | Kind::Field(inner, _) = &base.kind {
                base = inner;
            }
            if let Kind::Var(id) = base.kind {
                is_split[id] = false;
            }
        }
    });
    let mut body = std::mem::take(&mut function.body);
    let mut splitter = Splitter { function, is_split, owners: vec![0], choices: vec![Vec::new()], reads: vec![0], around: Vec::new() };
    let mut state = Some(vec![0; function.variables.len() * 4]);
    splitter.block(&mut body, &mut state);
    let Splitter { owners, choices, mut reads, .. } = splitter;
    // All values which can reach a read are one variable.
    let mut groups: Vec<u32> = (0..owners.len() as u32).collect();
    fn root(groups: &mut [u32], mut id: u32) -> u32 {
        while groups[id as usize] != id {
            groups[id as usize] = groups[groups[id as usize] as usize];
            id = groups[id as usize];
        }
        id
    }
    let mut waiting: Vec<u32> = (0..owners.len() as u32).filter(|&v| reads[v as usize] != 0 && !choices[v as usize].is_empty()).collect();
    while let Some(value) = waiting.pop() {
        for &choice in &choices[value as usize] {
            if choice == 0 {
                continue;
            }
            let (a, b) = (root(&mut groups, value), root(&mut groups, choice));
            groups[a as usize] = b;
            let before = reads[choice as usize];
            reads[choice as usize] |= reads[value as usize];
            if reads[choice as usize] != before && !choices[choice as usize].is_empty() {
                waiting.push(choice);
            }
        }
    }
    let mut used = vec![0u8; owners.len()];
    for value in 1..owners.len() as u32 {
        used[root(&mut groups, value) as usize] |= reads[value as usize];
    }
    // The new variable for each group
    let mut created: Vec<Option<VarId>> = vec![None; owners.len()];
    let mut target = |function: &mut Function, value: u32| -> Option<(VarId, u8)> {
        let root = root(&mut groups, value) as usize;
        let mask = used[root];
        if mask == 0 {
            return None;
        }
        let id = *created[root].get_or_insert_with(|| {
            let old = &function.variables[owners[value as usize]];
            let ty = Type::Vector(old.ty.base().unwrap_or(Base::Float), mask.count_ones() as u8);
            let variable = Variable { ty, ..old.clone() };
            function.add(variable)
        });
        Some((id, mask))
    };
    rename(function, &mut body, &mut target);
    function.body = body;
}

/// Replaces the numbers of values by the new variables.
fn rename(function: &mut Function, body: &mut Vec<Stmt>, target: &mut impl FnMut(&mut Function, u32) -> Option<(VarId, u8)>) {
    // The number of a component among those which are left
    fn place(mask: u8, component: u8) -> u8 {
        (mask & ((1 << component) - 1)).count_ones() as u8
    }
    fn change(function: &mut Function, value: &mut Expr, target: &mut impl FnMut(&mut Function, u32) -> Option<(VarId, u8)>) {
        if let Some((id, components)) = simple(value)
            && id >= FIRST
        {
            let base = value.base();
            *value = match target(function, (id - FIRST) as u32) {
                Some((new, mask)) => {
                    let components: Vec<u8> = components.iter().map(|&c| place(mask, c)).collect();
                    function.var(new).swizzled(&components)
                }
                None => Expr::splat(0, base, components.len() as u8),
            };
            return;
        }
        value.for_each_mut(&mut |part| change(function, part, target));
    }
    let mut result = Vec::with_capacity(body.len());
    for mut statement in body.drain(..) {
        if let Stmt::Assign(goal, value) = &mut statement
            && let Some((id, components)) = simple(goal)
            && id >= FIRST
        {
            let Some((new, mask)) = target(function, (id - FIRST) as u32) else { continue };
            let kept: Vec<u8> = (0..components.len() as u8).filter(|&i| mask & 1 << components[i as usize] != 0).collect();
            if kept.is_empty() {
                continue;
            }
            let places: Vec<u8> = kept.iter().map(|&i| place(mask, components[i as usize])).collect();
            *goal = function.var(new).swizzled(&places);
            let mut new = std::mem::replace(value, Expr::number(0.0)).swizzled(&kept);
            change(function, &mut new, target);
            *value = new;
        } else {
            statement.for_each_expr_mut(&mut |e| change(function, e, target));
        }
        statement.blocks_mut().into_iter().for_each(|block| rename(function, block, target));
        result.push(statement);
    }
    *body = result;
}

impl Splitter<'_> {
    fn value(&mut self, owner: VarId, choices: Vec<u32>) -> u32 {
        self.owners.push(owner);
        self.choices.push(choices);
        self.reads.push(0);
        self.owners.len() as u32 - 1
    }

    fn block(&mut self, body: &mut [Stmt], state: &mut Option<State>) {
        for statement in body {
            self.statement(statement, state);
        }
    }

    fn statement(&mut self, statement: &mut Stmt, state: &mut Option<State>) {
        // Statements which are never reached keep any state.
        let mut nothing = None;
        let current = state.get_or_insert_with(|| {
            nothing = Some(());
            vec![0; self.function.variables.len() * 4]
        });
        match statement {
            Stmt::Assign(target, value) => {
                self.read(value, current);
                match simple(target) {
                    Some((id, components)) if self.is_split[id] => {
                        let new = self.value(id, Vec::new());
                        components.iter().for_each(|&c| current[id * 4 + c as usize] = new);
                        let ty = self.function.variables[id].ty.clone();
                        *target = Expr::new(Kind::Var(FIRST + new as usize), ty).swizzled(&components);
                    }
                    _ => self.read(target, current),
                }
            }
            Stmt::Do(value) => self.read(value, current),
            Stmt::If(condition, yes, no) => {
                self.read(condition, current);
                let mut other = Some(current.clone());
                self.block(yes, state);
                self.block(no, &mut other);
                let states: Vec<State> = [state.take(), other].into_iter().flatten().collect();
                *state = self.join(states);
            }
            Stmt::Loop(body) => {
                // Every variable which is written in the loop can come from the round before.
                let mut start = current.clone();
                let mut changed = Vec::new();
                for_each_statement(body, &mut |s| {
                    if let Stmt::Assign(target, _) = s
                        && let Some((id, components)) = simple(target)
                        && self.is_split[id]
                    {
                        changed.extend(components.iter().map(|&c| id * 4 + c as usize));
                    }
                });
                changed.sort_unstable();
                changed.dedup();
                for &slot in &changed {
                    let before = start[slot];
                    start[slot] = self.value(slot / 4, vec![before]);
                }
                let starts: Vec<u32> = changed.iter().map(|&slot| start[slot]).collect();
                self.around.push(Around { is_loop: true, breaks: Vec::new(), continues: Vec::new() });
                let mut inner = Some(start);
                self.block(body, &mut inner);
                let around = self.around.pop().unwrap_or(Around { is_loop: true, breaks: Vec::new(), continues: Vec::new() });
                for end in around.continues.into_iter().chain(inner) {
                    for (&slot, &start) in changed.iter().zip(&starts) {
                        if end[slot] != start {
                            self.choices[start as usize].push(end[slot]);
                        }
                    }
                }
                *state = self.join(around.breaks);
            }
            Stmt::Switch(value, cases) => {
                self.read(value, current);
                let before = current.clone();
                let has_default = cases.iter().any(|(numbers, _)| numbers.contains(&None));
                self.around.push(Around { is_loop: false, breaks: Vec::new(), continues: Vec::new() });
                for (_, body) in cases {
                    let mut inner = Some(before.clone());
                    self.block(body, &mut inner);
                    if let Some(end) = inner {
                        self.end(false, end);
                    }
                }
                let mut states = self.around.pop().map(|a| a.breaks).unwrap_or_default();
                if !has_default {
                    states.push(before);
                }
                *state = self.join(states);
            }
            Stmt::Break | Stmt::Continue => {
                if let Some(end) = state.take().filter(|_| nothing.is_none()) {
                    self.end(matches!(statement, Stmt::Continue), end);
                }
            }
            Stmt::Discard | Stmt::Return => *state = None,
        }
        if nothing.is_some() {
            *state = None;
        }
    }

    fn end(&mut self, is_continue: bool, state: State) {
        if is_continue {
            if let Some(around) = self.around.iter_mut().rev().find(|a| a.is_loop) {
                around.continues.push(state);
            }
        } else if let Some(around) = self.around.last_mut() {
            around.breaks.push(state);
        }
    }

    /// The state after several ways through the program come together
    fn join(&mut self, states: Vec<State>) -> Option<State> {
        let mut states = states.into_iter();
        let mut result = states.next()?;
        let others: Vec<State> = states.collect();
        for slot in 0..result.len() {
            let first = result[slot];
            if others.iter().any(|o| o[slot] != first) {
                let mut choices: Vec<u32> = others.iter().map(|o| o[slot]).chain([first]).collect();
                choices.sort_unstable();
                choices.dedup();
                result[slot] = self.value(slot / 4, choices);
            }
        }
        Some(result)
    }

    /// Replaces the variables in an expression by the numbers of their values.
    fn read(&mut self, value: &mut Expr, state: &State) {
        if let Some((id, components)) = simple(value) {
            if !self.is_split[id] {
                return;
            }
            let (ty, base) = (self.function.variables[id].ty.clone(), value.base());
            let parts = components.iter().map(|&c| {
                let known = state[id * 4 + c as usize];
                if known == 0 {
                    return Expr::splat(0, base, 1);
                }
                self.reads[known as usize] |= 1 << c;
                Expr::new(Kind::Var(FIRST + known as usize), ty.clone()).swizzled(&[c])
            });
            *value = Expr::construct(parts.collect(), base);
            return;
        }
        value.for_each_mut(&mut |part| self.read(part, state));
    }
}
