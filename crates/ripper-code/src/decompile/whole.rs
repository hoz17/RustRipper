//! Joins assignments to all fields of a structure into one assignment of the whole structure.
//!
//! Native code copies and clears structures in parts, also those whose fields are private.

use super::access::is_accessible;
use super::tree::{transform_block, transform_lists};
use super::types::Context;
use crate::ast::*;
use crate::model::*;

/// Writes `a.x = b.x; a.y = b.y;` as `a = b;` and `a.x = 0; a.y = null;` as `a = default(T);`.
pub fn join_fields(context: &Context, block: &mut Block) {
    transform_block(block, &mut |value| {
        if let Some(source) = copied(context, value) {
            *value = source;
        }
    });
    transform_lists(block, &mut |list| {
        let mut index = 0;
        while index < list.len() {
            if let Some((count, whole)) = whole_assignment(context, &list[index..]) {
                list.splice(index..index + count, [whole]);
            }
            index += 1;
        }
    });
}

/// The other structure if a new one gets all fields of it: `new T { x = a.x, y = a.y }`
fn copied(context: &Context, value: &Expr) -> Option<Expr> {
    let Expr::New(method, arguments, members) = value else { return None };
    if !arguments.is_empty() || !context.code.is_value_type(&method.owner) {
        return None;
    }
    let definition = context.code.get(context.code.definition(&method.owner)?);
    let count = definition.fields.iter().filter(|f| f.flags & field_flags::STATIC == 0).count();
    // Other types cannot set hidden fields, so this has to be a copy. The fields which are not here have no value yet.
    let is_hidden = |field: &FieldRef| {
        field.id.is_some_and(|(owner, index)| !is_accessible(context, owner, context.code.get(owner).fields[index as usize].flags))
    };
    let mut has_hidden = false;
    let mut source = None;
    for member in members {
        let Initializer::Member(name, value) = member else { return None };
        let mut value = value;
        while let Expr::Cast(Type::Primitive(_) | Type::Class(_), inner) = value {
            value = inner;
        }
        let from = match value {
            Expr::Field(Some(from), field) if field.name == *name && field.owner == method.owner => {
                has_hidden |= is_hidden(field);
                from
            }
            Expr::Property(Some(from), getter, _)
                if getter.name.strip_prefix("get_").is_some_and(|n| is_same_name(n, name)) && getter.owner == method.owner =>
            {
                from
            }
            _ => return None,
        };
        if source.is_some_and(|s: &Expr| *s != **from) || !is_place(from) {
            return None;
        }
        source = Some(&**from);
    }
    source.filter(|_| members.len() == count || has_hidden).cloned()
}

/// Whether a property has the name of its field: `Length` and `m_Length`
fn is_same_name(property: &str, field: &str) -> bool {
    property == field || property.eq_ignore_ascii_case(field.strip_prefix("m_").unwrap_or(field).trim_start_matches('_'))
}

/// The object, the field and the value of `object.field = value`
fn field_assignment(statement: &Stmt) -> Option<(&Expr, &FieldRef, &Expr)> {
    let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { return None };
    let Expr::Field(Some(object), field) = &**target else { return None };
    Some((object, field, value))
}

/// The number of statements which are needed and the statement which replaces them
fn whole_assignment(context: &Context, list: &[Stmt]) -> Option<(usize, Stmt)> {
    let (object, first, value) = field_assignment(list.first()?)?;
    if !context.code.is_value_type(&first.owner) || !is_place(object) {
        return None;
    }
    let definition = context.code.get(context.code.definition(&first.owner)?);
    let count = definition.fields.iter().filter(|f| f.flags & field_flags::STATIC == 0).count();
    if count == 0 || list.len() < count {
        return None;
    }
    // The other structure, if this is a copy
    let source = match value {
        Expr::Field(Some(source), field) if **field == *first => Some(&**source),
        _ => None,
    };
    if source.is_some_and(|s| !is_place(s) || s == object) || source.is_none() && !is_empty(value) {
        return None;
    }
    let mut seen: Vec<&str> = Vec::new();
    for statement in &list[..count] {
        let (other, field, value) = field_assignment(statement)?;
        let is_part = match source {
            Some(source) => matches!(value, Expr::Field(Some(from), same) if **from == *source && **same == *field),
            None => is_empty(value),
        };
        if other != object || field.owner != first.owner || !is_part || seen.contains(&&*field.name) {
            return None;
        }
        seen.push(&field.name);
    }
    let value = source.cloned().unwrap_or_else(|| Expr::Default(first.owner.clone()));
    Some((count, super::flow::assignment(object.clone(), value)))
}

/// Whether an expression is a place which stays the same while its parts are written
fn is_place(value: &Expr) -> bool {
    match value {
        Expr::This | Expr::Variable(_) => true,
        Expr::Field(object, _) => object.as_ref().is_none_or(|o| is_place(o)),
        _ => false,
    }
}

fn is_empty(value: &Expr) -> bool {
    match value {
        Expr::Constant(constant) => *constant == Constant::Null || constant.as_i64() == Some(0),
        Expr::Enum(_, number) => *number == 0,
        Expr::Default(_) => true,
        _ => false,
    }
}
