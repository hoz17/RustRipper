//! Writes type tests of native code like people do: `if (entry is Bus bus)`.
//!
//! Native code does not show whether a class was tested with `is` and then cast, or both at once. Chains of tests come
//! from `switch` statements or `else if`, but the compiler moves the parts to the end, so all conditions are negated.

use super::flow::null_check;
use super::operators::find_method;
use super::stack::is_pure;
use super::structure::can_complete;
use super::tree::{count_in, transform_block, transform_expression, transform_lists, visit_block, visit_expression};
use super::types::{Context, is_comparison, negate};
use crate::ast::*;
use crate::model::*;
use std::sync::Arc;

pub fn restore_patterns(context: &mut Context, block: &mut Block) {
    transform_block(block, &mut |part| {
        remove_null_checks(context, part);
        match part {
            Expr::Binary(op @ (BinaryOp::AndAlso | BinaryOp::OrElse), ..) => {
                let is_true = *op == BinaryOp::AndAlso;
                name_tested(context, part, is_true, &mut [], None);
            }
            Expr::Conditional(condition, yes, no) => {
                name_tested(context, condition, true, &mut [], Some(yes));
                name_tested(context, condition, false, &mut [], Some(no));
            }
            _ => {}
        }
    });
    transform_lists(block, &mut |list| {
        restore_clamps(context, list);
        for statement in list.iter_mut() {
            order(statement);
        }
        for index in 0..list.len() {
            let (statement, rest) = list[index..].split_first_mut().unwrap_or_else(|| unreachable!());
            match statement {
                Stmt::If(condition, then, other) => {
                    name_tested(context, condition, true, then, None);
                    let is_exit = !can_complete(then) && other.is_empty();
                    name_tested(context, condition, false, if is_exit { rest } else { other }, None);
                }
                Stmt::While(condition, body) => name_tested(context, condition, true, body, None),
                _ => {}
            }
        }
    });
}

/// Writes the code of `Math.Clamp`, which starts with a check of the limits, as a call again.
fn restore_clamps(context: &Context, list: &mut Block) {
    let limits = |statement: &Stmt| {
        let Stmt::If(_, then, other) = statement else { return None };
        let [Stmt::Expr(Expr::Call(None, method, arguments))] = &then[..] else { return None };
        let [least, most] = &arguments[..] else { return None };
        (other.is_empty() && &*method.name == "ThrowMinMaxException").then(|| (method.owner.clone(), least.clone(), most.clone()))
    };
    let mut index = 0;
    while index + 1 < list.len() {
        let Some((owner, least, most)) = limits(&list[index]) else {
            index += 1;
            continue;
        };
        let mut is_found = false;
        transform_block(std::slice::from_mut(&mut list[index + 1]), &mut |part| {
            // The value is the last operand of the first comparison which is not a limit.
            let Expr::Conditional(first, a, rest) = &*part else { return };
            let Expr::Conditional(second, b, c) = &**rest else { return };
            let value = if **a == least && **c == most {
                b
            } else if **a == least && **b == most {
                c
            } else {
                return;
            };
            let compares = |test: &Expr, limit: &Expr| {
                matches!(test, Expr::Binary(op, x, y) if is_comparison(*op)
                    && (**x == **value && **y == *limit || **x == *limit && **y == **value))
            };
            if !compares(first, &least) || !compares(second, &most) || !is_pure(value) {
                return;
            }
            let of = context.type_of(value);
            if let Some(method) = find_method(context, &owner, "Clamp", &[&of, &of, &of]) {
                let arguments = vec![(**value).clone(), least.clone(), most.clone()];
                *part = Expr::Call(None, Arc::new(method), arguments);
                is_found = true;
            }
        });
        if is_found {
            list.remove(index);
        }
        index += 1;
    }
}

/// `is` is false for null, so `a != null && a is Type` needs only the second part.
fn remove_null_checks(context: &Context, value: &mut Expr) {
    let Expr::Binary(op @ (BinaryOp::AndAlso | BinaryOp::OrElse), a, b) = value else { return };
    let mut test = &**b;
    while let Expr::Binary(inner, first, _) = test
        && inner == op
    {
        test = first;
    }
    let tested = match test {
        Expr::Is(tested, ..) if *op == BinaryOp::AndAlso => tested,
        Expr::Unary(UnaryOp::Not, inner) if *op == BinaryOp::OrElse => match &**inner {
            Expr::Is(tested, ..) => tested,
            _ => return,
        },
        _ => return,
    };
    let is_needless = |check: &Expr| {
        null_check(context, check)
            .is_some_and(|(object, needs_one)| object == &**tested && needs_one == (*op == BinaryOp::AndAlso) && is_pure(object))
    };
    let new = match &**a {
        check if is_needless(check) => (**b).clone(),
        Expr::Binary(inner, first, check) if inner == op && is_needless(check) => Expr::Binary(*op, first.clone(), b.clone()),
        _ => return,
    };
    *value = new;
}

/// `if (!a) { … } else { b }` is `if (a) { b } else { … }`, and a chain of conditions belongs into `else`.
fn order(statement: &mut Stmt) {
    let Stmt::If(condition, then, other) = statement else { return };
    if other.is_empty() {
        return;
    }
    let is_chain = |block: &Block| matches!(block.as_slice(), [Stmt::If(..)]);
    let should_swap = match condition {
        Expr::Unary(UnaryOp::Not, _) => !is_chain(other) || is_chain(then),
        Expr::Binary(BinaryOp::Equal | BinaryOp::NotEqual, ..) => is_chain(then) && !is_chain(other),
        _ => false,
    };
    if should_swap {
        std::mem::swap(then, other);
        *condition = negate(std::mem::replace(condition, Expr::NULL));
    }
}

/// Gives the objects names whose types are tested in a condition, if they are cast to these types where the condition
/// is known to be true or false.
fn name_tested(context: &mut Context, condition: &mut Expr, is_true: bool, block: &mut [Stmt], mut value: Option<&mut Expr>) {
    // `a && b` says something about both parts if it is true, `a || b` if it is false.
    let mut open: Vec<(Vec<bool>, bool)> = vec![(Vec::new(), is_true)];
    while let Some((path, is_true)) = open.pop() {
        match part_at(condition, &path) {
            Expr::Unary(UnaryOp::Not, _) => open.push(([path, vec![false]].concat(), !is_true)),
            Expr::Binary(op, ..) if *op == if is_true { BinaryOp::AndAlso } else { BinaryOp::OrElse } => {
                open.push(([path.clone(), vec![false]].concat(), is_true));
                open.push(([path, vec![true]].concat(), is_true));
            }
            Expr::Is(object, of, name) if is_true => {
                let Expr::Variable(tested) = **object else { continue };
                let test = Test { tested, of: of.clone(), name: *name };
                test.apply(context, condition, &path, block, value.as_deref_mut());
            }
            _ => {}
        }
    }
}

fn part_at<'a>(condition: &'a mut Expr, path: &[bool]) -> &'a mut Expr {
    let mut part = condition;
    for &is_second in path {
        part = match part {
            Expr::Unary(_, inner) => inner,
            Expr::Binary(_, a, b) => {
                if is_second {
                    b
                } else {
                    a
                }
            }
            other => return other,
        };
    }
    part
}

/// `tested is of name`
struct Test {
    tested: VarId,
    of: Type,
    name: Option<VarId>,
}

impl Test {
    fn is_cast(&self, value: &Expr) -> bool {
        matches!(value, Expr::Cast(to, inner) if *to == self.of && **inner == Expr::Variable(self.tested))
    }

    /// Uses the name instead of casts in the places where the test was successful: in a block, a value and the parts of
    /// the condition behind the test.
    fn apply(&self, context: &mut Context, condition: &mut Expr, path: &[bool], block: &mut [Stmt], mut value: Option<&mut Expr>) {
        let is_same = context.variable_type(self.tested) == self.of;
        if is_same || matches!(self.of, Type::Reference(_) | Type::Pointer(_)) {
            return;
        }
        let behind: Vec<Vec<bool>> = (0..path.len())
            .filter(|&i| !path[i] && matches!(part_at(condition, &path[..i]), Expr::Binary(..)))
            .map(|i| [&path[..i], &[true]].concat())
            .collect();
        let (mut count, mut is_changed) = (0, false);
        let mut look = |part: &Expr| match part {
            // The code in a lambda expression can run after the variable was changed.
            Expr::Lambda(lambda) => is_changed |= count_in(&lambda.block, self.tested) > 0,
            Expr::Assign(_, target, _) | Expr::Increment(_, _, target) | Expr::AddressOf(target) => {
                is_changed |= **target == Expr::Variable(self.tested);
            }
            part => count += usize::from(self.is_cast(part)),
        };
        visit_block(block, &mut look);
        if let Some(value) = &value {
            visit_expression(value, &mut look);
        }
        for other in &behind {
            visit_expression(part_at(condition, other), &mut look);
        }
        if count == 0 || is_changed {
            return;
        }
        let name = self.name.unwrap_or_else(|| context.add_variable(self.of.clone()));
        let mut change = |part: &mut Expr| {
            if self.is_cast(part) {
                *part = Expr::Variable(name);
            }
        };
        transform_block(block, &mut change);
        if let Some(value) = &mut value {
            transform_expression(value, &mut change);
        }
        for other in &behind {
            transform_expression(part_at(condition, other), &mut change);
        }
        if let Expr::Is(_, _, known) = part_at(condition, path) {
            *known = Some(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is(of: Type) -> Expr {
        Expr::Is(Box::new(Expr::Variable(0)), of, None)
    }

    fn not(value: Expr) -> Expr {
        Expr::Unary(UnaryOp::Not, Box::new(value))
    }

    fn returned(value: i32) -> Block {
        vec![Stmt::Expr(Expr::int(value))]
    }

    #[test]
    fn chains_go_into_else() {
        let last = Stmt::If(is(Type::OBJECT), returned(2), Vec::new());
        let mut statement = Stmt::If(not(is(Type::STRING)), vec![last.clone()], returned(1));
        order(&mut statement);
        assert_eq!(statement, Stmt::If(is(Type::STRING), returned(1), vec![last]));
    }

    #[test]
    fn needs_no_null_check() {
        let check = |op| Expr::Binary(op, Box::new(Expr::Variable(0)), Box::new(Expr::NULL));
        let test = |op, a, b| Expr::Binary(op, Box::new(a), Box::new(b));
        let code = crate::model::Code::default();
        let context = Context { code: &code, owner: Type::OBJECT, variables: Vec::new(), parameters: 0 };
        let mut value = test(BinaryOp::AndAlso, check(BinaryOp::NotEqual), is(Type::STRING));
        remove_null_checks(&context, &mut value);
        assert_eq!(value, is(Type::STRING));
        let old = test(BinaryOp::AndAlso, check(BinaryOp::Equal), is(Type::STRING));
        let mut value = old.clone();
        remove_null_checks(&context, &mut value);
        assert_eq!(value, old);
    }

    #[test]
    fn finds_parts_of_conditions() {
        let mut condition = Expr::Binary(BinaryOp::OrElse, Box::new(not(is(Type::STRING))), Box::new(Expr::bool(true)));
        assert_eq!(*part_at(&mut condition, &[false, false]), is(Type::STRING));
        assert_eq!(*part_at(&mut condition, &[true]), Expr::bool(true));
    }
}
