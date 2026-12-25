//! Adds the casts which native code does not show.
//!
//! A variable with values of several classes gets the type which they have in common, and optimized code can use an
//! object as another class without a test. C# needs a cast at the places which use a member of the actual class.

use std::sync::Arc;

use super::rules::derives;
use super::tree::transform_block;
use super::types::Context;
use crate::ast::*;
use crate::model::*;

/// The flag of a type parameter with `where T : class`
const CLASS_CONSTRAINT: u16 = 4;

/// Whether `as` can be used for a type
fn allows_as(context: &Context, method: &Method, of: &Type) -> bool {
    let parameter = match of {
        Type::TypeParameter(index) => {
            context.code.definition(&context.owner).and_then(|id| context.code.get(id).generic_parameters.get(*index as usize))
        }
        Type::MethodParameter(index) => method.generic_parameters.get(*index as usize),
        _ => return true,
    };
    parameter.is_none_or(|p| {
        let is_class =
            |of: &Type| context.code.definition(of).is_some_and(|id| context.code.get(id).kind == Kind::Class) && *of != Type::OBJECT;
        p.flags & CLASS_CONSTRAINT != 0 || p.constraints.iter().any(is_class)
    })
}

/// Adds casts to a method with a type of result.
pub fn add_casts(context: &Context, block: &mut Block, result: &Type, method: &Method) {
    transform_block(block, &mut |value| match value {
        Expr::Field(Some(target), field) => add_to_target(context, target, &field.owner),
        Expr::Property(target, method, arguments) | Expr::Call(target, method, arguments) => {
            if let Some(target) = target {
                add_to_target(context, target, &method.owner);
            }
            add_to_arguments(context, method, arguments);
        }
        Expr::New(method, arguments, _) => add_to_arguments(context, method, arguments),
        Expr::Delegate(_, Some(target), method) => add(context, target, &method.owner),
        Expr::Assign(None, target, value) => {
            let of = context.type_of(target);
            add(context, value, &of);
        }
        Expr::As(inner, of) if !allows_as(context, method, of) => {
            *value = Expr::Cast(of.clone(), std::mem::replace(inner, Box::new(Expr::NULL)));
        }
        // A variable for one of several tasks does not have the type with the result.
        Expr::Await(task, result) if *result != Type::VOID => {
            let of = context.type_of(task);
            let is_plain = context.code.name_of(&of).is_some_and(|(space, name)| space == "System.Threading.Tasks" && name == "Task");
            if is_plain && let Some(generic) = context.code.find(None, "System.Threading.Tasks", "Task`1") {
                let to = Type::Generic(Arc::new((Type::Class(generic), vec![result.clone()])));
                add(context, task, &to);
            }
        }
        Expr::Cast(to, inner) if matches!(**inner, Expr::Conditional(..)) => {
            let to = to.clone();
            add(context, inner, &to);
        }
        _ => {}
    });
    add_to_results(context, block, result);
}

fn add_to_target(context: &Context, target: &mut Expr, owner: &Type) {
    if *target == Expr::NULL {
        // `null` has no members.
        *target = Expr::Cast(owner.clone(), Box::new(Expr::NULL));
    } else {
        add(context, target, owner);
    }
}

fn add_to_arguments(context: &Context, method: &MethodRef, arguments: &mut [Expr]) {
    for (argument, of) in arguments.iter_mut().zip(&method.parameters) {
        add(context, argument, of);
    }
}

fn add_to_results(context: &Context, block: &mut Block, result: &Type) {
    for statement in block {
        if let Stmt::Return(Some(value)) = statement {
            add(context, value, result);
        }
        statement.blocks_mut(&mut |inner| add_to_results(context, inner, result));
    }
}

/// Adds a cast if an object is used as a class which it may not have.
fn add(context: &Context, value: &mut Expr, to: &Type) {
    match value {
        Expr::Conditional(_, a, b) => {
            add(context, a, to);
            add(context, b, to);
        }
        Expr::Constant(zero) if matches!(to, Type::TypeParameter(_) | Type::MethodParameter(_)) && zero.as_i64() == Some(0) => {
            *value = Expr::Default(to.clone());
        }
        // The type of the object in front of `?.` is not known here.
        Expr::Receiver | Expr::This | Expr::Base | Expr::Lambda(_) | Expr::Delegate(..) | Expr::Constant(_) | Expr::Throw(_) => {}
        _ if is_missing(context, &context.type_of(value), to) => {
            // The old cast is no longer needed.
            let old = match std::mem::replace(value, Expr::NULL) {
                Expr::Cast(_, inner) if context.is_reference_type(&context.type_of(&inner)) => inner,
                other => Box::new(other),
            };
            *value = Expr::Cast(to.clone(), old);
        }
        _ => {}
    }
}

fn is_missing(context: &Context, from: &Type, to: &Type) -> bool {
    if from == to || !context.is_reference_type(from) || !context.is_reference_type(to) || derives(context, from, to) {
        return false;
    }
    let definition = |of: &Type| context.code.definition(of);
    let is_interface = |of: &Type| definition(of).is_some_and(|id| context.code.get(id).kind == Kind::Interface);
    // Interfaces with other type arguments can be converted.
    let is_same = definition(from).is_some() && definition(from) == definition(to);
    !is_same && (derives(context, to, from) || is_interface(from) || is_interface(to))
}
