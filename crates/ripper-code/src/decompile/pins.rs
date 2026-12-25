//! Pointers to objects are only allowed in `fixed` statements. The compiler turns these into variables which look like all others.

use super::tree::*;
use super::types::Context;
use crate::ast::*;
use crate::model::*;

pub fn add_pins(context: &mut Context, block: &mut Block) {
    let mut has_address = false;
    visit_block(block, &mut |value| has_address |= address(context, value).is_some());
    if has_address {
        transform_lists(block, &mut |list| pin_list(context, list));
    }
}

/// The place whose address is used if it could move
fn address<'e>(context: &Context, value: &'e Expr) -> Option<&'e Expr> {
    match value {
        Expr::Cast(Type::Pointer(_), inner) => match &**inner {
            Expr::AddressOf(target) if !is_fixed(context, target) => Some(target),
            Expr::This if context.code.is_value_type(&context.owner) => Some(inner),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a place never moves
fn is_fixed(context: &Context, value: &Expr) -> bool {
    match value {
        Expr::Variable(variable) => !matches!(context.variable_type(*variable), Type::Reference(_)),
        Expr::Field(Some(target), _) => context.code.is_value_type(&context.type_of(target)) && is_fixed(context, target),
        Expr::Element(target, _) => match context.type_of(target) {
            Type::Pointer(_) => true,
            Type::Array(_) | Type::Matrix(..) => false,
            _ => is_fixed(context, target),
        },
        Expr::Dereference(inner, _) => matches!(context.type_of(inner), Type::Pointer(_)),
        _ => false,
    }
}

fn pin_list(context: &mut Context, list: &mut Block) {
    // The last statement comes first, because each one can contain all that follow.
    for index in (0..list.len()).rev() {
        // The address of something in a loop can change.
        if matches!(list[index], Stmt::While(..) | Stmt::DoWhile(..) | Stmt::For(..) | Stmt::Try(..) | Stmt::LocalFunction(_)) {
            continue;
        }
        let mut places: Vec<Expr> = Vec::new();
        list[index].expressions(&mut |value| {
            value.visit(&mut |part| {
                if let Some(place) = address(context, part)
                    && !places.contains(place)
                {
                    places.push(place.clone());
                }
            });
        });
        if places.is_empty() {
            continue;
        }
        // The pointer can be used later if it is kept.
        let is_kept = match &list[index] {
            Stmt::Expr(Expr::Assign(_, target, _)) => {
                let is_number =
                    matches!(context.type_of(target), Type::Primitive(p) if !matches!(p, Primitive::IntPtr | Primitive::UIntPtr));
                !is_number && matches!(**target, Expr::Variable(_))
            }
            _ => false,
        };
        let end = if is_kept { list.len() } else { index + 1 };
        let mut inside: Block = list.drain(index..end).collect();
        for place in places.into_iter().rev() {
            let of = context.type_of(&place);
            let of = if let Type::Reference(inner) = of { (*inner).clone() } else { of };
            let pointer = Type::Pointer(std::sync::Arc::new(of));
            let variable = context.add_variable(pointer.clone());
            inside[0].expressions_mut(&mut |value| {
                value.transform(&mut |part| {
                    if address(context, part) == Some(&place)
                        && let Expr::Cast(to, _) = part
                    {
                        *part = if *to == pointer {
                            Expr::Variable(variable)
                        } else {
                            Expr::Cast(to.clone(), Box::new(Expr::Variable(variable)))
                        };
                    }
                });
            });
            let value = Expr::Cast(pointer, Box::new(Expr::AddressOf(Box::new(place))));
            inside = vec![Stmt::Fixed(variable, value, inside)];
        }
        list.splice(index..index, inside);
    }
}
