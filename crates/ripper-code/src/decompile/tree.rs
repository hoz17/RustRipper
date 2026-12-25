//! Helpers which also enter lambda expressions and local functions.

use std::sync::Arc;

use crate::ast::*;

pub fn transform_expression(value: &mut Expr, action: &mut dyn FnMut(&mut Expr)) {
    value.parts_mut(&mut |part| transform_expression(part, action));
    if let Expr::Lambda(lambda) = value {
        transform_block(&mut Arc::make_mut(lambda).block, action);
    }
    action(value);
}

/// Changes all expressions in a block, beginning with the smallest parts.
pub fn transform_block(block: &mut [Stmt], action: &mut dyn FnMut(&mut Expr)) {
    for statement in block {
        statement.expressions_mut(&mut |value| transform_expression(value, action));
        statement.blocks_mut(&mut |inner| transform_block(inner, action));
        if let Stmt::LocalFunction(function) = statement {
            transform_block(&mut Arc::make_mut(function).block, action);
        }
    }
}

pub fn visit_expression(value: &Expr, action: &mut dyn FnMut(&Expr)) {
    action(value);
    value.parts(&mut |part| visit_expression(part, action));
    if let Expr::Lambda(lambda) = value {
        visit_block(&lambda.block, action);
    }
}

pub fn visit_block(block: &[Stmt], action: &mut dyn FnMut(&Expr)) {
    for statement in block {
        visit_statement(statement, action);
    }
}

pub fn visit_statement(statement: &Stmt, action: &mut dyn FnMut(&Expr)) {
    statement.expressions(&mut |value| visit_expression(value, action));
    statement.blocks(&mut |inner| visit_block(inner, action));
    if let Stmt::LocalFunction(function) = statement {
        visit_block(&function.block, action);
    }
}

/// Changes all lists of statements, beginning with the innermost ones.
pub fn transform_lists(block: &mut Block, action: &mut dyn FnMut(&mut Block)) {
    for statement in block.iter_mut() {
        statement.expressions_mut(&mut |value| enter_lambdas(value, action));
        statement.blocks_mut(&mut |inner| transform_lists(inner, action));
        if let Stmt::LocalFunction(function) = statement {
            transform_lists(&mut Arc::make_mut(function).block, action);
        }
    }
    action(block);
}

fn enter_lambdas(value: &mut Expr, action: &mut dyn FnMut(&mut Block)) {
    value.parts_mut(&mut |part| enter_lambdas(part, action));
    if let Expr::Lambda(lambda) = value {
        transform_lists(&mut Arc::make_mut(lambda).block, action);
    }
}

/// The variables which statements declare or change without an expression
pub fn own_variables(statement: &Stmt, action: &mut dyn FnMut(VarId)) {
    match statement {
        Stmt::Declare(variable, _) | Stmt::Foreach(variable, ..) | Stmt::Using(Some(variable), ..) | Stmt::Fixed(variable, ..) => {
            action(*variable);
        }
        Stmt::Try(_, catches, _) => catches.iter().filter_map(|c| c.variable).for_each(action),
        _ => {}
    }
}

/// Calls a function for each place where a variable is used.
pub fn visit_variables(statement: &Stmt, action: &mut dyn FnMut(VarId)) {
    own_variables(statement, action);
    statement.expressions(&mut |value| {
        visit_expression(value, &mut |part| match part {
            Expr::Variable(variable) | Expr::Is(_, _, Some(variable)) => action(*variable),
            _ => {}
        });
    });
    statement.blocks(&mut |inner| inner.iter().for_each(|s| visit_variables(s, action)));
    if let Stmt::LocalFunction(function) = statement {
        function.block.iter().for_each(|s| visit_variables(s, action));
    }
}

/// How often each variable is used in a block
pub fn count_variables(block: &[Stmt], count: usize) -> Vec<u32> {
    let mut result = vec![0; count];
    block.iter().for_each(|s| visit_variables(s, &mut |v| result[v as usize] += 1));
    result
}

pub fn count_in(block: &[Stmt], variable: VarId) -> u32 {
    let mut result = 0;
    block.iter().for_each(|s| visit_variables(s, &mut |v| result += u32::from(v == variable)));
    result
}

pub fn count_in_expression(value: &Expr, variable: VarId) -> u32 {
    let mut result = 0;
    visit_expression(value, &mut |part| result += u32::from(*part == Expr::Variable(variable)));
    result
}

/// Whether statements contain something, also in lambda expressions
pub fn any_expression(block: &[Stmt], test: &mut dyn FnMut(&Expr) -> bool) -> bool {
    let mut result = false;
    visit_block(block, &mut |value| result |= test(value));
    result
}
