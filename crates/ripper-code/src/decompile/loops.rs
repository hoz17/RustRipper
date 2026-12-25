//! Restores loops which the native compiler turned around.
//!
//! `for (int i = 0; i < array.Length; i++)` is `if (array.Length >= 1) { long i = 0; do { … n = array.Length; i++; }
//! while (i < (long)n); }` in native code: the first test is separate, and the counter has the size of an address.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::flow::variable_assignment;
use super::polish::step_variable;
use super::stack::is_pure;
use super::structure::has_continue;
use super::tree::{count_in, count_in_expression, count_variables, transform_expression, transform_lists, visit_block};
use super::types::{Context, negate};
use crate::ast::*;
use crate::model::*;

const I32: Type = Type::Primitive(Primitive::I32);
const U32: Type = Type::Primitive(Primitive::U32);
const I64: Type = Type::Primitive(Primitive::I64);

pub fn restore_loops(context: &mut Context, block: &mut Block) {
    let mut has_loop = false;
    transform_lists(block, &mut |list| {
        has_loop |= list.iter().any(|s| matches!(s, Stmt::DoWhile(..) | Stmt::While(..)));
    });
    if !has_loop {
        return;
    }
    let totals = count_variables(block, context.variables.len());
    transform_lists(block, &mut |list| {
        for statement in list {
            test_at_end(context, statement);
            if let Stmt::DoWhile(body, condition) = statement {
                join_condition(body, condition, &totals);
            }
        }
    });
    transform_lists(block, &mut |list| {
        for index in 0..list.len() {
            use_signed_limits(list, index);
        }
    });
    narrow_counters(context, block);
    let totals = count_variables(block, context.variables.len());
    let lengths = lengths(block, context.variables.len());
    let restorer = Restorer { totals, lengths };
    transform_lists(block, &mut |list| restorer.list(list));
}

/// `while (true) { …; if (a) break; }` is `do { … } while (!a);`.
fn test_at_end(context: &Context, statement: &mut Stmt) {
    let Stmt::While(condition, body) = statement else { return };
    let is_end = |s: &Stmt| matches!(s, Stmt::If(_, then, other) if other.is_empty() && matches!(then[..], [Stmt::Break]));
    if *condition != Expr::bool(true) || body.len() < 2 || !body.last().is_some_and(is_end) || has_continue(body) {
        return;
    }
    if let Some(Stmt::If(end, ..)) = body.pop() {
        *statement = Stmt::DoWhile(std::mem::take(body), opposite(context, end));
    }
}

/// The opposite of a condition, with the opposite comparison if there are only numbers for it
fn opposite(context: &Context, condition: Expr) -> Expr {
    let is_integer = |value: &Expr| matches!(context.type_of(value), Type::Primitive(of) if !matches!(of, Primitive::F32 | Primitive::F64 | Primitive::Bool));
    match condition {
        Expr::Binary(op, a, b) if is_integer(&a) && is_integer(&b) => {
            let op = match op {
                BinaryOp::Less => BinaryOp::GreaterOrEqual,
                BinaryOp::LessOrEqual => BinaryOp::Greater,
                BinaryOp::Greater => BinaryOp::LessOrEqual,
                BinaryOp::GreaterOrEqual => BinaryOp::Less,
                op => return negate(Expr::Binary(op, a, b)),
            };
            Expr::Binary(op, a, b)
        }
        other => negate(other),
    }
}

/// Uses values directly in the condition which are only calculated for it at the end of the loop.
fn join_condition(body: &mut Block, condition: &mut Expr, totals: &[u32]) {
    if has_continue(body) {
        return;
    }
    let mut changed: Vec<VarId> = Vec::new();
    let mut index = body.len();
    while index > 0 {
        index -= 1;
        let Stmt::Expr(last) = &body[index] else { break };
        if let Some((variable, value)) = variable_assignment(&body[index]) {
            let uses = count_in_expression(condition, variable);
            let is_own = uses > 0 && totals.get(variable as usize) == Some(&(uses + 1));
            if is_own && is_harmless(value) && changed.iter().all(|&v| count_in_expression(value, v) == 0) {
                let value = value.clone();
                transform_expression(condition, &mut |part| {
                    if *part == Expr::Variable(variable) {
                        *part = value.clone();
                    }
                });
                body.remove(index);
                continue;
            }
            if !is_pure(value) {
                break;
            }
            changed.push(variable);
        } else if let Some(variable) = step_variable(last) {
            changed.push(variable);
        } else {
            break;
        }
    }
}

/// The number of statements in front of a loop which only give variables their first values
fn starts(list: &[Stmt]) -> usize {
    let is_start = |s: &&Stmt| variable_assignment(s).is_some_and(|(_, value)| is_pure(value));
    list.iter().rev().take_while(is_start).count()
}

/// The condition which is known for a loop because the method is left otherwise
fn guard_before(list: &[Stmt], index: usize) -> Option<Expr> {
    match index.checked_sub(starts(&list[..index]) + 1).map(|i| &list[i]) {
        Some(Stmt::If(condition, then, other)) if other.is_empty() && then.last().is_some_and(is_exit) => {
            Some(negate(condition.clone())).filter(is_harmless)
        }
        _ => None,
    }
}

/// Uses `(long)count` instead of `(long)(uint)count` in the conditions of loops which are only entered if the number
/// is positive.
fn use_signed_limits(list: &mut Block, index: usize) {
    fn change(guard: &Expr, list: &mut [Stmt], place: usize) {
        let last = if let Expr::Binary(BinaryOp::AndAlso, _, last) = guard { last } else { guard };
        let Some(AtLeast { value: known @ Expr::Variable(limit), least: 0.. }) = at_least(last, &|v| v.clone()) else {
            return;
        };
        let Stmt::DoWhile(body, condition) = &mut list[place] else { return };
        let mut is_changed = false;
        visit_block(body, &mut |part| {
            if let Expr::Assign(_, target, _) | Expr::Increment(_, _, target) | Expr::AddressOf(target) = part {
                is_changed |= **target == Expr::Variable(limit);
            }
        });
        if is_changed {
            return;
        }
        transform_expression(condition, &mut |part| {
            if let Expr::Cast(to, inner) = part
                && *to == I64
                && let Expr::Cast(from, number) = &**inner
                && *from == U32
                && **number == known
            {
                *part = Expr::Cast(I64, number.clone());
            }
        });
    }
    if matches!(list[index], Stmt::DoWhile(..))
        && let Some(guard) = guard_before(list, index)
    {
        change(&guard, list, index);
    }
    let Stmt::If(guard, then, other) = &mut list[index] else { return };
    for (block, guard) in [(then, guard.clone()), (other, negate(guard.clone()))] {
        if let Some(place) = block.iter().position(|s| matches!(s, Stmt::DoWhile(..)))
            && starts(&block[..place]) == place
        {
            change(&guard, block, place);
        }
    }
}

/// Whether a number is never negative
fn is_size(value: &Expr) -> bool {
    match value {
        Expr::Length(_) => true,
        Expr::Property(Some(_), method, arguments) => arguments.is_empty() && matches!(&*method.name, "get_Count" | "get_Length"),
        Expr::Call(Some(_), method, arguments) => arguments.is_empty() && matches!(&*method.name, "get_Count" | "get_Length"),
        _ => false,
    }
}

/// Whether it makes no difference how often a condition is calculated
fn is_harmless(value: &Expr) -> bool {
    let mut value = value.clone();
    transform_expression(&mut value, &mut |part| {
        if is_size(part) {
            *part = Expr::int(0);
        }
    });
    is_pure(&value)
}

/// Counters with 64 bits which only count something with 32 bits
struct Counters<'a, 'c> {
    context: &'a Context<'c>,
    variables: HashSet<VarId>,
}

fn narrow_counters(context: &mut Context, block: &mut Block) {
    let mut variables = HashSet::new();
    visit_block(block, &mut |part| {
        if let Some(variable) = step_variable(part)
            && context.variable_type(variable) == I64
            && !context.is_parameter(variable)
        {
            variables.insert(variable);
        }
    });
    let mut counters = Counters { context, variables };
    loop {
        if counters.variables.is_empty() {
            return;
        }
        let mut others = HashSet::new();
        counters.look_at_block(block, &mut others);
        if others.is_empty() {
            break;
        }
        counters.variables.retain(|v| !others.contains(v));
    }
    counters.change_block(block);
    let variables = counters.variables;
    for variable in variables {
        context.variables[variable as usize].var_type = I32;
    }
}

impl Counters<'_, '_> {
    /// The same number with 32 bits
    fn narrow(&self, value: &Expr) -> Option<Expr> {
        match value {
            Expr::Variable(variable) if self.variables.contains(variable) => Some(value.clone()),
            Expr::Constant(_) => value.as_int().and_then(|n| i32::try_from(n).ok()).map(Expr::int),
            Expr::Cast(to, inner) if *to == I64 => match &**inner {
                Expr::Cast(from, size) if *from == U32 && is_size(size) => Some((**size).clone()),
                inner => (self.context.type_of(inner) == I32).then(|| inner.clone()),
            },
            Expr::Binary(op @ (BinaryOp::Add | BinaryOp::Subtract), a, b) => {
                Some(Expr::Binary(*op, Box::new(self.narrow(a)?), Box::new(self.narrow(b)?)))
            }
            _ => None,
        }
    }

    fn has_counter(&self, value: &Expr) -> bool {
        let mut result = false;
        value.visit(&mut |part| result |= matches!(part, Expr::Variable(v) if self.variables.contains(v)));
        result
    }

    /// The expression without counters of 64 bits, if this is a place at which that makes no difference
    fn changed(&self, value: &Expr) -> Option<Expr> {
        if !self.has_counter(value) {
            return None;
        }
        match value {
            Expr::Cast(to, inner) if *to == I32 => self.narrow(inner),
            Expr::Binary(op, a, b)
                if matches!(
                    op,
                    BinaryOp::Equal
                        | BinaryOp::NotEqual
                        | BinaryOp::Less
                        | BinaryOp::LessOrEqual
                        | BinaryOp::Greater
                        | BinaryOp::GreaterOrEqual
                ) =>
            {
                Some(Expr::Binary(*op, Box::new(self.narrow(a)?), Box::new(self.narrow(b)?)))
            }
            Expr::Element(array, places) => {
                let [place] = places.as_slice() else { return None };
                if !self.has_counter(place) || self.has_counter(array) {
                    return None;
                }
                Some(Expr::Element(array.clone(), vec![self.narrow(place)?]))
            }
            Expr::Assign(op @ (None | Some(BinaryOp::Add | BinaryOp::Subtract)), target, value) => {
                let is_own = matches!(&**target, Expr::Variable(v) if self.variables.contains(v));
                let value = is_own.then(|| self.narrow(value)).flatten()?;
                Some(Expr::Assign(*op, target.clone(), Box::new(value)))
            }
            Expr::Increment(_, _, target) => matches!(&**target, Expr::Variable(v) if self.variables.contains(v)).then(|| value.clone()),
            _ => None,
        }
    }

    /// Finds the counters which are also used in other ways.
    fn look_at(&self, value: &Expr, others: &mut HashSet<VarId>) {
        match value {
            Expr::Variable(variable) if self.variables.contains(variable) => {
                others.insert(*variable);
            }
            Expr::Lambda(lambda) => self.look_at_block(&lambda.block, others),
            // The list of an element can have other counters in it.
            Expr::Element(array, _) if self.changed(value).is_some() => self.look_at(array, others),
            value if self.changed(value).is_some() => {}
            value => value.parts(&mut |part| self.look_at(part, others)),
        }
    }

    fn look_at_block(&self, block: &Block, others: &mut HashSet<VarId>) {
        for statement in block {
            statement.expressions(&mut |value| self.look_at(value, others));
            statement.blocks(&mut |inner| self.look_at_block(inner, others));
            if let Stmt::LocalFunction(function) = statement {
                self.look_at_block(&function.block, others);
            }
        }
    }

    fn change(&self, value: &mut Expr) {
        if let Some(new) = self.changed(value) {
            *value = new;
            if let Expr::Element(array, _) = value {
                self.change(array);
            }
        } else if let Expr::Lambda(lambda) = value {
            self.change_block(&mut Arc::make_mut(lambda).block);
        } else {
            value.parts_mut(&mut |part| self.change(part));
        }
    }

    fn change_block(&self, block: &mut Block) {
        for statement in block {
            statement.expressions_mut(&mut |value| self.change(value));
            statement.blocks_mut(&mut |inner| self.change_block(inner));
            if let Stmt::LocalFunction(function) = statement {
                self.change_block(&mut Arc::make_mut(function).block);
            }
        }
    }
}

/// The variables which only get the length of an array which is never replaced
fn lengths(block: &Block, count: usize) -> HashMap<VarId, Expr> {
    let mut writes: Vec<u32> = vec![0; count];
    let mut result = HashMap::new();
    visit_block(block, &mut |part| {
        let target = match part {
            Expr::Assign(_, target, _) | Expr::Increment(_, _, target) | Expr::AddressOf(target) => target,
            _ => return,
        };
        let Expr::Variable(variable) = &**target else { return };
        writes[*variable as usize] += 1;
        if let Expr::Assign(None, _, value) = part
            && matches!(&**value, Expr::Length(array) if matches!(**array, Expr::Variable(_)))
        {
            result.insert(*variable, (**value).clone());
        }
    });
    result.retain(|variable, value| {
        let Expr::Length(array) = value else { return false };
        writes[*variable as usize] == 1 && matches!(**array, Expr::Variable(v) if writes[v as usize] <= 1)
    });
    result
}

/// `value >= least`
#[derive(Debug, PartialEq)]
struct AtLeast {
    value: Expr,
    least: i64,
}

/// The smallest number which fulfils a condition
fn at_least(condition: &Expr, plain: &dyn Fn(&Expr) -> Expr) -> Option<AtLeast> {
    let (is_opposite, condition) = match condition {
        Expr::Unary(UnaryOp::Not, inner) => (true, &**inner),
        other => (false, other),
    };
    let Expr::Binary(op, a, b) = condition else { return None };
    let op = &match op {
        BinaryOp::Less if is_opposite => BinaryOp::GreaterOrEqual,
        BinaryOp::LessOrEqual if is_opposite => BinaryOp::Greater,
        BinaryOp::Greater if is_opposite => BinaryOp::LessOrEqual,
        BinaryOp::GreaterOrEqual if is_opposite => BinaryOp::Less,
        _ if is_opposite => return None,
        op => *op,
    };
    let (value, number, op) = if let Some(number) = b.as_int() {
        (a, number, *op)
    } else {
        let turned = match op {
            BinaryOp::Less => BinaryOp::Greater,
            BinaryOp::LessOrEqual => BinaryOp::GreaterOrEqual,
            _ => return None,
        };
        (b, a.as_int()?, turned)
    };
    let least = match op {
        BinaryOp::GreaterOrEqual => number,
        BinaryOp::Greater => number.checked_add(1)?,
        _ => return None,
    };
    Some(AtLeast { value: plain(value), least })
}

struct Restorer {
    totals: Vec<u32>,
    lengths: HashMap<VarId, Expr>,
}

impl Restorer {
    /// A number without conversions, with the length of an array instead of a copy of it
    fn plain(&self, value: &Expr) -> Expr {
        let mut value = value;
        while let Expr::Cast(Type::Primitive(Primitive::I64 | Primitive::U32), inner) = value {
            value = inner;
        }
        match value {
            Expr::Variable(variable) => self.lengths.get(variable).unwrap_or(value).clone(),
            _ => value.clone(),
        }
    }

    fn at_least(&self, condition: &Expr) -> Option<AtLeast> {
        at_least(condition, &|value| self.plain(value))
    }

    /// The condition of a loop at its start
    fn first_condition(condition: &Expr, starts: &[Stmt]) -> Expr {
        let mut result = condition.clone();
        for (variable, value) in starts.iter().rev().filter_map(variable_assignment) {
            transform_expression(&mut result, &mut |part| {
                if *part == Expr::Variable(variable) {
                    *part = value.clone();
                }
            });
        }
        result
    }

    /// Changes `i != count` to `i < count` if the counter goes up to this number in steps of one, or `i != 0` to `i > 0`.
    fn use_less(condition: &Expr, body: &[Stmt]) -> Option<Expr> {
        let Expr::Binary(BinaryOp::NotEqual, a, b) = condition else { return None };
        let strip = |value: &Expr| match value {
            Expr::Cast(Type::Primitive(Primitive::I64), inner) => (**inner).clone(),
            other => other.clone(),
        };
        let (a, b) = (strip(a), strip(b));
        let mut found = None;
        for (counter, limit) in [(&a, &b), (&b, &a)] {
            let Expr::Variable(variable) = counter else { continue };
            let mut steps = Vec::new();
            let mut is_limit_changed = !is_pure(limit);
            visit_block(body, &mut |part| match part {
                Expr::Assign(_, target, _) | Expr::Increment(_, _, target) | Expr::AddressOf(target) => {
                    if **target == *counter {
                        steps.push(part.clone());
                    }
                    if let Expr::Variable(other) = **target {
                        is_limit_changed |= count_in_expression(limit, other) > 0;
                    }
                }
                _ => {}
            });
            let [step] = steps.as_slice() else { continue };
            let by = match step {
                Expr::Increment(_, is_down, _) => {
                    if *is_down {
                        -1
                    } else {
                        1
                    }
                }
                Expr::Assign(Some(BinaryOp::Add), _, by) => by.as_int().unwrap_or(0),
                Expr::Assign(Some(BinaryOp::Subtract), _, by) => -by.as_int().unwrap_or(0),
                _ => 0,
            };
            let is_plain = matches!(limit, Expr::Variable(_) | Expr::Length(_) | Expr::Constant(_));
            if is_limit_changed || !is_plain || step_variable(step) != Some(*variable) {
                continue;
            }
            let op = match by {
                1 => BinaryOp::Less,
                -1 => BinaryOp::Greater,
                _ => continue,
            };
            found = Some(Expr::Binary(op, Box::new(counter.clone()), Box::new(limit.clone())));
        }
        found
    }

    /// The condition for a loop which is tested at its start if that makes no difference, and whether the guard says
    /// nothing else
    fn condition(&self, guard: Option<&Expr>, starts: &[Stmt], body: &[Stmt], condition: &Expr) -> Option<(Expr, bool)> {
        let new = Self::use_less(condition, body).unwrap_or_else(|| condition.clone());
        let first = Self::first_condition(&new, starts);
        if let Expr::Binary(op, a, b) = &first
            && let (Some(a), Some(b)) = (a.as_int(), b.as_int())
        {
            let is_true = match op {
                BinaryOp::Less => a < b,
                BinaryOp::LessOrEqual => a <= b,
                BinaryOp::Greater => a > b,
                BinaryOp::GreaterOrEqual => a >= b,
                BinaryOp::NotEqual => a != b,
                _ => false,
            };
            return is_true.then_some((new, false));
        }
        let guard = guard?;
        if *guard == first {
            return Some((new, true));
        }
        let (known, needed) = (self.at_least(guard)?, self.at_least(&first)?);
        (known.value == needed.value && known.least >= needed.least).then(|| (new, known.least == needed.least))
    }

    /// Puts the first value of the counter directly in front of the loop.
    fn move_start(list: &mut Block, from: usize, place: usize) {
        let Stmt::While(condition, body) = &list[place] else { return };
        let Some(Stmt::Expr(last)) = body.last() else { return };
        let Some(counter) = step_variable(last).filter(|v| count_in_expression(condition, *v) > 0) else { return };
        let start = (from..place).rfind(|&i| variable_assignment(&list[i]).is_some_and(|(v, _)| v == counter));
        let Some(start) = start else { return };
        let Some((_, value)) = variable_assignment(&list[start]) else { return };
        let is_free = list[start + 1..place].iter().all(|s| {
            count_in(std::slice::from_ref(s), counter) == 0
                && variable_assignment(s).is_some_and(|(v, _)| count_in_expression(value, v) == 0)
        });
        if is_free {
            let statement = list.remove(start);
            list.insert(place - 1, statement);
        }
    }

    fn list(&self, list: &mut Block) {
        let mut index = 0;
        while index < list.len() {
            if matches!(list[index], Stmt::DoWhile(..)) {
                self.after_exit(list, index);
            }
            if matches!(&list[index], Stmt::If(..)) {
                self.guarded(list, index);
            }
            if let Some(Stmt::If(guard, _, other)) = list.get_mut(index) {
                self.otherwise(guard, other);
            }
            index += 1;
        }
    }

    /// `if (count < 1) return; … do { … } while (i < count);`
    fn after_exit(&self, list: &mut Block, index: usize) {
        let from = index - starts(&list[..index]);
        let guard = guard_before(list, index);
        let Stmt::DoWhile(body, condition) = &list[index] else { return };
        let Some((new, _)) = self.condition(guard.as_ref(), &list[from..index], body, condition) else { return };
        if let Stmt::DoWhile(body, _) = std::mem::replace(&mut list[index], Stmt::Break) {
            list[index] = Stmt::While(new, body);
            Self::move_start(list, from, index);
        }
    }

    /// `if (count < 1) { … } else { … do { … } while (i < count); }`
    fn otherwise(&self, guard: &Expr, other: &mut Block) {
        let Some(place) = other.iter().position(|s| matches!(s, Stmt::DoWhile(..))) else { return };
        let Stmt::DoWhile(body, condition) = &other[place] else { return };
        let guard = Some(negate(guard.clone())).filter(is_harmless);
        if starts(&other[..place]) != place {
            return;
        }
        let Some((new, _)) = self.condition(guard.as_ref(), &other[..place], body, condition) else { return };
        if let Stmt::DoWhile(body, _) = std::mem::replace(&mut other[place], Stmt::Break) {
            other[place] = Stmt::While(new, body);
            Self::move_start(other, 0, place);
        }
    }

    /// `if (count >= 1) { … do { … } while (i < count); }`
    fn guarded(&self, list: &mut Block, index: usize) {
        let Stmt::If(guard, then, other) = &mut list[index] else { return };
        let Some(place) = then.iter().position(|s| matches!(s, Stmt::DoWhile(..))) else { return };
        if starts(&then[..place]) != place {
            return;
        }
        let Stmt::DoWhile(body, condition) = &then[place] else { return };
        let (rest, last) = match &*guard {
            Expr::Binary(BinaryOp::AndAlso, rest, last) => (Some((**rest).clone()), &**last),
            all => (None, all),
        };
        let Some((new, is_same)) = self.condition(Some(last), &then[..place], body, condition) else { return };
        // The variables have no other values if the loop is not entered.
        let is_own = |s: &Stmt| variable_assignment(s).is_some_and(|(v, _)| self.totals.get(v as usize) == Some(&count_in(then, v)));
        let is_all = is_same && other.is_empty() && place + 1 == then.len() && then[..place].iter().all(is_own);
        if !is_all && !is_harmless(last) {
            return;
        }
        if let Stmt::DoWhile(body, _) = std::mem::replace(&mut then[place], Stmt::Break) {
            then[place] = Stmt::While(new, body);
        }
        Self::move_start(then, 0, place);
        if is_all {
            let then = std::mem::take(then);
            match rest {
                Some(rest) => list[index] = Stmt::If(rest, then, Vec::new()),
                None => {
                    list.splice(index..=index, then);
                }
            }
        }
    }
}

fn is_exit(statement: &Stmt) -> bool {
    matches!(statement, Stmt::Return(_) | Stmt::Throw(_) | Stmt::Break | Stmt::Continue | Stmt::Goto(_) | Stmt::YieldBreak)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COUNT: VarId = 0;
    const INDEX: VarId = 1;

    fn binary(op: BinaryOp, a: Expr, b: Expr) -> Expr {
        Expr::Binary(op, Box::new(a), Box::new(b))
    }

    fn step(is_down: bool, variable: VarId) -> Stmt {
        Stmt::Expr(Expr::Increment(false, is_down, Box::new(Expr::Variable(variable))))
    }

    fn assign(variable: VarId, value: Expr) -> Stmt {
        Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(variable)), Box::new(value)))
    }

    fn restore(block: &mut Block) {
        let totals = count_variables(block, 3);
        let lengths = lengths(block, 3);
        let restorer = Restorer { totals, lengths };
        transform_lists(block, &mut |list| restorer.list(list));
    }

    #[test]
    fn removes_the_first_test() {
        let condition = binary(BinaryOp::Less, Expr::Variable(INDEX), Expr::Variable(COUNT));
        let guard = binary(BinaryOp::GreaterOrEqual, Expr::Variable(COUNT), Expr::int(1));
        let body = vec![step(false, INDEX)];
        let start = assign(INDEX, Expr::int(0));
        let mut block = vec![Stmt::If(guard, vec![start.clone(), Stmt::DoWhile(body.clone(), condition.clone())], Vec::new())];
        restore(&mut block);
        assert_eq!(block, vec![start, Stmt::While(condition, body)]);
    }

    #[test]
    fn keeps_a_test_which_says_something_else() {
        let condition = binary(BinaryOp::Less, Expr::Variable(INDEX), Expr::Variable(COUNT));
        let body = vec![step(false, INDEX)];
        let start = assign(INDEX, Expr::int(0));
        let inner = |statement| vec![start.clone(), statement];
        // The loop is only entered with two or more: the condition is true at the start, but the test is needed.
        let guard = binary(BinaryOp::GreaterOrEqual, Expr::Variable(COUNT), Expr::int(2));
        let mut block = vec![Stmt::If(guard.clone(), inner(Stmt::DoWhile(body.clone(), condition.clone())), Vec::new())];
        restore(&mut block);
        assert_eq!(block, vec![Stmt::If(guard, inner(Stmt::While(condition.clone(), body.clone())), Vec::new())]);
        // The loop runs once even if the condition is false.
        let guard = binary(BinaryOp::GreaterOrEqual, Expr::Variable(COUNT), Expr::int(0));
        let old = vec![Stmt::If(guard, inner(Stmt::DoWhile(body, condition)), Vec::new())];
        let mut block = old.clone();
        restore(&mut block);
        assert_eq!(block, old);
    }

    #[test]
    fn counts_down_after_an_exit() {
        let exit = binary(BinaryOp::Less, Expr::Variable(COUNT), Expr::int(1));
        let exit = Stmt::If(exit, vec![Stmt::Return(None)], Vec::new());
        let body = vec![step(true, COUNT)];
        let condition = binary(BinaryOp::NotEqual, Expr::Variable(COUNT), Expr::int(0));
        let mut block = vec![exit.clone(), Stmt::DoWhile(body.clone(), condition)];
        restore(&mut block);
        let condition = binary(BinaryOp::Greater, Expr::Variable(COUNT), Expr::int(0));
        assert_eq!(block, vec![exit, Stmt::While(condition, body)]);
    }

    #[test]
    fn uses_the_values_of_the_condition_directly() {
        let length = Expr::Length(Box::new(Expr::Variable(COUNT)));
        let mut body = vec![assign(2, length.clone()), step(false, INDEX)];
        let mut condition = binary(BinaryOp::Less, Expr::Variable(INDEX), Expr::Variable(2));
        let totals = [2, 3, 2];
        join_condition(&mut body, &mut condition, &totals);
        assert_eq!(body, vec![step(false, INDEX)]);
        assert_eq!(condition, binary(BinaryOp::Less, Expr::Variable(INDEX), length));
    }
}
