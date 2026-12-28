//! Pointers to objects are only allowed in `fixed` statements. The compiler turns these into variables which look like all others.

use super::tree::*;
use super::types::Context;
use crate::ast::*;
use crate::model::*;

/// `(T*)reference`: the address of what a variable refers to
fn write_addresses(context: &Context, block: &mut Block) {
    transform_block(block, &mut |value| {
        if let Expr::Cast(Type::Pointer(_), inner) = value
            && let Expr::Variable(variable) = **inner
            && matches!(context.variable_type(variable), Type::Reference(_))
        {
            **inner = Expr::AddressOf(Box::new(Expr::Variable(variable)));
        }
    });
}

/// Removes `reference = null`, which ends the time in which an object cannot move.
fn remove_ends(context: &Context, block: &mut Block) {
    fn is_null(value: &Expr) -> bool {
        match value {
            Expr::AddressOf(inner) | Expr::Cast(_, inner) | Expr::Dereference(inner, _) => is_null(inner),
            Expr::Constant(constant) => *constant == Constant::Null || constant.as_i64() == Some(0),
            _ => false,
        }
    }
    let mut read: std::collections::HashMap<VarId, usize> = std::collections::HashMap::new();
    visit_block(block, &mut |value| {
        if let Expr::Variable(variable) = value {
            *read.entry(*variable).or_insert(0) += 1;
        }
    });
    transform_lists(block, &mut |list| {
        list.retain(|statement| match statement {
            Stmt::Expr(Expr::Assign(None, target, value)) => match **target {
                Expr::Variable(variable) => {
                    let is_only = read.get(&variable) == Some(&1);
                    !(is_only && is_null(value) && matches!(context.variable_type(variable), Type::Reference(_)))
                }
                _ => true,
            },
            _ => true,
        });
    });
}

/// Old compilers get the address of a text from that of the object: `c = (char*)text; if (c != null) c += OffsetToStringData;`
fn pin_texts(context: &mut Context, block: &mut Block) {
    fn text<'e>(context: &Context, value: &'e Expr) -> Option<&'e Expr> {
        let Expr::Cast(Type::Pointer(_), inner) = value else { return None };
        let Expr::Cast(Type::Primitive(Primitive::UIntPtr | Primitive::IntPtr), inner) = &**inner else { return None };
        (context.type_of(inner) == Type::STRING).then_some(inner)
    }
    transform_lists(block, &mut |list| {
        for index in (0..list.len()).rev() {
            let Stmt::Expr(Expr::Assign(None, target, value)) = &list[index] else { continue };
            let (Expr::Variable(pointer), Some(text)) = (&**target, text(context, value)) else { continue };
            let (pointer, text) = (*pointer, text.clone());
            let is_test = matches!(list.get(index + 1), Some(Stmt::If(_, then, other)) if other.is_empty() && matches!(then.as_slice(),
                [Stmt::Expr(Expr::Assign(None, target, _))] if **target == Expr::Variable(pointer)));
            let mut inside: Block = list.drain(index..).collect();
            inside.drain(..if is_test { 2 } else { 1 });
            let of = Type::Pointer(std::sync::Arc::new(Type::Primitive(Primitive::Char)));
            let variable = context.add_variable(of);
            inside.insert(0, Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(pointer)), Box::new(Expr::Variable(variable)))));
            list.push(Stmt::Fixed(variable, text, inside));
        }
    });
}

pub fn add_pins(context: &mut Context, block: &mut Block) {
    pin_texts(context, block);
    remove_ends(context, block);
    write_addresses(context, block);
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
        let mut pinned = Vec::new();
        for place in places {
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
            pinned.push((variable, Expr::Cast(pointer, Box::new(Expr::AddressOf(Box::new(place))))));
        }
        for (variable, value) in pinned.into_iter().rev() {
            inside = vec![Stmt::Fixed(variable, value, inside)];
        }
        list.splice(index..index, inside);
    }
}
