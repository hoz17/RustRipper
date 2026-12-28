//! Adapts the code to the rules of C#, which are stricter than those of the virtual machine or choose other methods.

use std::sync::Arc;

use super::flow::simplify_expression;
use super::tree::*;
use super::types::{Context, is_bool};
use crate::ast::*;
use crate::model::*;

/// The result is that of the method.
pub fn apply(context: &Context, block: &mut Block, result: &Type) {
    transform_block(block, &mut |value| {
        simplify_expression(context, value);
        cast(context, value);
        call(context, value);
    });
    // References are changed after everything that needs to know them.
    statements(context, block, result);
    transform_block(block, &mut |value| {
        if let Expr::Dereference(inner, of) = value
            && matches!(context.type_of(inner), Type::Reference(target) if *target == *of)
        {
            *value = std::mem::replace(inner, Expr::NULL);
        }
    });
    transform_block(block, &mut |value| conditions(context, value));
    transform_lists(block, &mut |list| {
        for statement in list {
            if let Stmt::If(value, ..) | Stmt::While(value, _) | Stmt::DoWhile(_, value) | Stmt::For(_, Some(value), ..) = statement {
                relax_condition(context, value);
            }
        }
    });
}

/// Some values can only be converted if they are an `object` first.
fn cast(context: &Context, value: &mut Expr) {
    let Expr::Cast(to, inner) = value else { return };
    if **inner == Expr::NULL && (context.code.is_value_type(to) || matches!(to, Type::TypeParameter(_) | Type::MethodParameter(_))) {
        *value = Expr::Default(to.clone());
        return;
    }
    let from = context.type_of(inner);
    let is_parameter = |t: &Type| matches!(t, Type::TypeParameter(_) | Type::MethodParameter(_));
    let interface = |t: &Type| context.code.definition(t).filter(|&id| context.code.get(id).kind == Kind::Interface);
    let is_final = |t: &Type| {
        let sealed = |id: TypeId| context.code.get(id).flags & type_flags::SEALED != 0;
        context.code.definition(t).is_some_and(sealed) && !context.code.inherits(t, "System", "Delegate")
    };
    if from == Type::OBJECT || *to == Type::OBJECT || from == *to || matches!(from, Type::Pointer(_) | Type::Reference(_)) {
        return;
    }
    let needs_object = match (is_parameter(&from), is_parameter(to)) {
        (true, true) => true,
        (false, true) => interface(&from).is_none(),
        (true, false) => interface(to).is_none(),
        (false, false) => {
            interface(to).is_some() && is_final(&from) && !derives(context, &from, to) && !has_implicit_operator(context, &from, to)
        }
    };
    if needs_object {
        let old = std::mem::replace(&mut **inner, Expr::NULL);
        **inner = Expr::Cast(Type::OBJECT, Box::new(old));
    }
}

/// The type of a value as C# sees it. Small numbers are only an `int` in the code.
fn natural_type(context: &Context, value: &Expr) -> Type {
    match value {
        Expr::Constant(Constant::I8(_) | Constant::U8(_) | Constant::I16(_) | Constant::U16(_)) => Type::Primitive(Primitive::I32),
        other => context.type_of(other),
    }
}

/// Both values of a `?:` need a common type.
fn fix_choice(context: &Context, value: &mut Expr, to: &Type) {
    let Expr::Conditional(_, a, b) = value else { return };
    fix_choice(context, a, to);
    fix_choice(context, b, to);
    if matches!(**a, Expr::Throw(_)) || matches!(**b, Expr::Throw(_)) || matches!(to, Type::Reference(_)) || *to == Type::VOID {
        return;
    }
    let (first, second) = (natural_type(context, a), natural_type(context, b));
    if first == second && first == *to {
        return;
    }
    let is_small = matches!(to, Type::Primitive(p) if super::types::size_of(*p).is_some_and(|s| s < 4) && !is_bool(to));
    let is_same = |context: &Context| {
        let converts = |value: &Expr, from: &Type, other: &Type| match value {
            Expr::Constant(Constant::Null) => !context.code.is_value_type(other) || context.code.is(other, "System", "Nullable`1"),
            _ => derives(context, from, other) || converts(context, None, from, other),
        };
        converts(a, &first, &second) || converts(b, &second, &first)
    };
    if is_small && first == second && matches!((&**a, &**b), (Expr::Constant(_), Expr::Constant(_))) {
        let old = std::mem::replace(value, Expr::NULL);
        *value = Expr::Cast(to.clone(), Box::new(old));
        return;
    }
    let needs_cast = if is_small { first != second } else { !is_same(context) };
    if needs_cast {
        for side in [a, b] {
            if natural_type(context, side) != *to && !matches!(**side, Expr::Constant(Constant::Null) | Expr::Lambda(_)) {
                let old = std::mem::replace(&mut **side, Expr::NULL);
                **side = Expr::Cast(to.clone(), Box::new(old));
                break;
            }
        }
    }
}

fn relax_condition(context: &Context, value: &mut Expr) {
    if is_implicit(context, value) && is_bool(&context.type_of(value)) {
        take_cast(value);
    }
}

fn conditions(context: &Context, value: &mut Expr) {
    match value {
        Expr::Unary(UnaryOp::Not, inner) => relax_condition(context, inner),
        Expr::Binary(BinaryOp::AndAlso | BinaryOp::OrElse, a, b) => {
            relax_condition(context, a);
            relax_condition(context, b);
        }
        Expr::Conditional(condition, ..) => relax_condition(context, condition),
        _ => {}
    }
}

fn take_cast(value: &mut Expr) {
    if let Expr::Cast(_, inner) = value {
        *value = std::mem::replace(inner, Expr::NULL);
    }
}

/// Whether a value is converted with an operator which does not have to be written
fn is_implicit(context: &Context, value: &Expr) -> bool {
    let Expr::Cast(to, inner) = value else { return false };
    has_implicit_operator(context, &context.type_of(inner), to)
}

fn has_implicit_operator(context: &Context, from: &Type, to: &Type) -> bool {
    let code = context.code;
    let from = if let Type::Reference(inner) = from { inner } else { from };
    let check = |of: &Type| {
        let mut current = Some(of.clone());
        for _ in 0..20 {
            let Some(t) = current else { return false };
            let Some(id) = code.definition(&t) else { return false };
            let found = code.get(id).methods.iter().any(|m| {
                &*m.name == "op_Implicit"
                    && m.return_type.substitute(t.arguments(), &[]) == *to
                    && m.parameters.first().is_some_and(|p| {
                        let parameter = p.parameter_type.substitute(t.arguments(), &[]);
                        parameter == *from || derives(context, from, &parameter)
                    })
            });
            if found {
                return true;
            }
            current = code.parent(&t);
        }
        false
    };
    check(to) || check(from)
}

/// Whether a type is derived from another one or implements it
pub fn derives(context: &Context, from: &Type, to: &Type) -> bool {
    if from == to {
        return true;
    }
    if *to == Type::OBJECT {
        return !matches!(from, Type::Pointer(_) | Type::Reference(_));
    }
    if let (Type::Array(a), Type::Array(b)) = (from, to) {
        return !context.code.is_value_type(a) && derives(context, a, b);
    }
    let mut open = vec![from.clone()];
    let mut count = 0;
    while let Some(of) = open.pop() {
        count += 1;
        if of == *to {
            return true;
        }
        if count > 200 {
            return false;
        }
        if let (Type::Array(element), Type::Generic(list)) = (&of, to) {
            return context.code.name_of(&list.0).is_some_and(|n| n.0 == "System.Collections.Generic")
                && list.1.len() == 1
                && derives(context, element, &list.1[0]);
        }
        let Some(id) = context.code.definition(&of) else { continue };
        let definition = context.code.get(id);
        open.extend(definition.interfaces.iter().map(|i| i.substitute(of.arguments(), &[])));
        open.extend(definition.parent.iter().map(|p| p.substitute(of.arguments(), &[])));
    }
    false
}

/// Whether C# converts a value on its own
pub fn converts(context: &Context, value: Option<&Expr>, from: &Type, to: &Type) -> bool {
    let code = context.code;
    match value {
        Some(Expr::Constant(Constant::Null)) => return !code.is_value_type(to) || code.is(to, "System", "Nullable`1"),
        Some(Expr::Lambda(lambda)) => {
            return context.invoke_method(to).is_some_and(|m| m.parameters.len() == lambda.parameters.len());
        }
        Some(Expr::Delegate(..)) => return code.inherits(to, "System", "Delegate"),
        Some(Expr::Constant(Constant::I32(number))) if *to != Type::OBJECT => {
            if let Type::Primitive(p) = to {
                return match p {
                    Primitive::I8 => i8::try_from(*number).is_ok(),
                    Primitive::U8 => u8::try_from(*number).is_ok(),
                    Primitive::I16 => i16::try_from(*number).is_ok(),
                    Primitive::U16 => u16::try_from(*number).is_ok(),
                    Primitive::U32 | Primitive::U64 => *number >= 0,
                    Primitive::I32 | Primitive::I64 | Primitive::F32 | Primitive::F64 => true,
                    _ => false,
                };
            }
        }
        _ => {}
    }
    if matches!(to, Type::MethodParameter(_)) {
        return true;
    }
    if let (Type::Primitive(a), Type::Primitive(b)) = (from, to) {
        use Primitive::*;
        let targets: &[Primitive] = match a {
            I8 => &[I16, I32, I64, F32, F64],
            U8 => &[I16, U16, I32, U32, I64, U64, F32, F64],
            I16 => &[I32, I64, F32, F64],
            U16 => &[I32, U32, I64, U64, F32, F64],
            Char => &[U16, I32, U32, I64, U64, F32, F64],
            I32 => &[I64, F32, F64],
            U32 => &[I64, U64, F32, F64],
            I64 | U64 => &[F32, F64],
            F32 => &[F64],
            _ => &[],
        };
        if a == b || targets.contains(b) {
            return true;
        }
    }
    derives(context, from, to) || has_implicit_operator(context, from, to) || is_open(to) && from.definition() == to.definition()
}

fn is_open(of: &Type) -> bool {
    match of {
        Type::MethodParameter(_) => true,
        Type::Generic(generic) => generic.1.iter().any(is_open),
        Type::Array(t) | Type::Reference(t) | Type::Pointer(t) => is_open(t),
        _ => false,
    }
}

/// Other methods with the same name which take the same arguments, as the types of their parameters
fn other_methods(context: &Context, method: &MethodRef, arguments: &[Expr], types: &[Type]) -> Vec<Vec<Type>> {
    let mut result = Vec::new();
    let mut owner = Some(method.owner.clone());
    for _ in 0..20 {
        let Some(of) = owner else { break };
        let Some(id) = context.code.definition(&of) else { break };
        for (index, other) in context.code.get(id).methods.iter().enumerate() {
            if other.name != method.name || method.id == Some(MethodId { owner: id, index: index as u32 }) {
                continue;
            }
            let mut parameters: Vec<Type> = other.parameters.iter().map(|p| p.parameter_type.substitute(of.arguments(), &[])).collect();
            let has_list = other.parameters.last().is_some_and(|p| has_attribute(context.code, &p.attributes, "ParamArrayAttribute"));
            let mut lists = Vec::new();
            if parameters.len() == arguments.len() {
                lists.push(parameters.clone());
            }
            if has_list
                && arguments.len() + 1 >= parameters.len()
                && let Some(Type::Array(element)) = parameters.pop()
            {
                parameters.resize(arguments.len(), (*element).clone());
                lists.push(parameters);
            }
            for list in lists {
                let is_possible = list.iter().zip(arguments).zip(types).all(|((to, value), from)| match (to, from) {
                    (Type::Reference(a), Type::Reference(b)) => a == b,
                    (Type::Reference(_), _) | (_, Type::Reference(_)) => {
                        matches!(value, Expr::Variable(_)) && !matches!(to, Type::Reference(_))
                    }
                    _ => converts(context, Some(value), from, to),
                });
                if is_possible && list != method.parameters {
                    result.push(list);
                }
            }
        }
        if &*method.name == ".ctor" {
            break;
        }
        owner = context.code.parent(&of);
    }
    result
}

/// Whether a value is the structure of the method itself, maybe as an object
fn is_this(value: &Expr) -> bool {
    match value {
        Expr::This => true,
        Expr::Cast(_, inner) | Expr::Dereference(inner, _) | Expr::AddressOf(inner) => is_this(inner),
        _ => false,
    }
}

/// C# prefers methods of the class of an object to those of its parents, even if their parameters fit worse. It only calls
/// a method of a parent like `JContainer.Add(object)` for an object which is known as such.
fn use_owner(context: &Context, target: &mut Expr, method: &MethodRef, arguments: &[Expr]) {
    let code = context.code;
    let Some(id) = method.id else { return };
    let definition = &code.get(id.owner).methods[id.index as usize];
    if matches!(target, Expr::Base | Expr::Receiver) || &*method.name == ".ctor" {
        return;
    }
    // `base.GetHashCode()` in a structure
    let is_general = ["Object", "ValueType", "Enum"].iter().any(|name| code.is(&method.owner, "System", name));
    if is_general && code.is_value_type(&context.owner) && is_this(target) {
        *target = Expr::Base;
        return;
    }
    let is_own = *target == Expr::This && definition.flags & method_flags::VIRTUAL == 0 && code.get(id.owner).kind != Kind::Interface;
    if !is_own && definition.flags & method_flags::ACCESS != method_flags::PUBLIC {
        return;
    }
    let of = context.type_of(target);
    let of = context.value_of_reference(&of).clone();
    if code.is_value_type(&of) || code.definition(&of).is_none_or(|owner| owner == id.owner) {
        return;
    }
    let types: Vec<Type> = arguments.iter().map(|a| context.type_of(a)).collect();
    let is_interface = |of: &Type| code.definition(of).is_some_and(|id| code.get(id).kind == Kind::Interface);
    let mut next = vec![of];
    for _ in 0..30 {
        let Some(of) = next.pop() else { return };
        let Some(owner) = code.definition(&of).filter(|&owner| owner != id.owner) else { continue };
        let definition = code.get(owner);
        let is_hiding = |other: &Method| {
            let is_override = other.flags & method_flags::VIRTUAL != 0 && other.flags & method_flags::NEW_SLOT == 0;
            other.name == method.name
                && !is_override
                && other.parameters.len() == arguments.len()
                && other.generic_parameters.len() == method.arguments.len()
                && other.parameters.iter().zip(arguments).zip(&types).all(|((parameter, value), from)| {
                    match (&parameter.parameter_type.substitute(of.arguments(), &method.arguments), from) {
                        (Type::Reference(a), Type::Reference(b)) => a == b,
                        (Type::Reference(_), _) => false,
                        (to, from) => converts(context, Some(value), context.value_of_reference(from), to),
                    }
                })
        };
        if definition.methods.iter().any(is_hiding) {
            let inner = std::mem::replace(target, Expr::NULL);
            *target = if is_own { Expr::Base } else { Expr::Cast(method.owner.clone(), Box::new(inner)) };
            return;
        }
        if is_interface(&of) {
            next.extend(definition.interfaces.iter().map(|i| i.substitute(of.arguments(), &[])));
        } else {
            next.extend(code.parent(&of));
        }
    }
}

/// Changes a call so that C# calls the same method.
fn call(context: &Context, value: &mut Expr) {
    // Methods of an interface can be hidden by those of the class.
    if let Expr::Call(Some(target), method, _) | Expr::Property(Some(target), method, _) = value
        && let Some(id) = method.id
        && context.code.get(id.owner).kind == Kind::Interface
        && !matches!(**target, Expr::Base | Expr::Receiver)
    {
        let of = context.type_of(target);
        let of = context.value_of_reference(&of).clone();
        let is_hidden = match &of {
            // Arrays have the methods of `Array`, which do not know the type of the elements.
            Type::Array(_) => !method.owner.arguments().is_empty(),
            _ => context
                .code
                .definition(&of)
                .is_some_and(|owner| context.code.get(owner).kind != Kind::Interface && !has_public_method(context, &of, method)),
        };
        if is_hidden {
            let inner = std::mem::replace(&mut **target, Expr::NULL);
            **target = Expr::Cast(method.owner.clone(), Box::new(inner));
        }
    }
    if let Expr::Call(Some(target), method, arguments) = value {
        use_owner(context, target, method, arguments);
    }
    let (method, arguments) = match value {
        Expr::Call(_, method, arguments) | Expr::New(method, arguments, _) => (method, arguments),
        _ => return,
    };
    if arguments.is_empty() || arguments.len() != method.parameters.len() {
        return;
    }
    overload(context, method, arguments);
}

pub fn overload(context: &Context, method: &Arc<MethodRef>, arguments: &mut [Expr]) {
    for (argument, to) in arguments.iter_mut().zip(&method.parameters) {
        fix_choice(context, argument, to);
    }
    // Without the conversions, which can be needed to choose the method
    let mut bare = arguments.to_vec();
    let mut has_changed = false;
    for (argument, to) in bare.iter_mut().zip(&method.parameters) {
        if is_implicit(context, argument) && matches!(argument, Expr::Cast(of, _) if of == to) && !is_open(to) {
            take_cast(argument);
            has_changed = true;
        }
    }
    if has_changed {
        let types: Vec<Type> = bare.iter().map(|a| context.type_of(a)).collect();
        if other_methods(context, method, &bare, &types).is_empty() {
            arguments.iter_mut().zip(bare).for_each(|(old, new)| *old = new);
        }
        return;
    }
    let types: Vec<Type> = arguments.iter().map(|a| context.type_of(a)).collect();
    let is_exact = |value: &Expr, from: &Type, to: &Type| from == to && *value != Expr::NULL;
    if arguments
        .iter()
        .zip(&types)
        .zip(&method.parameters)
        .all(|((value, from), to)| is_exact(value, from, to) && !is_implicit(context, value))
    {
        return;
    }
    let others = other_methods(context, method, arguments, &types);
    if others.is_empty() {
        return;
    }
    let mut needed = vec![false; arguments.len()];
    for other in others {
        let is_better = method.parameters.iter().zip(&other).all(|(a, b)| a == b || !is_open(a) && converts(context, None, a, b));
        if is_better {
            continue;
        }
        for (index, (a, b)) in method.parameters.iter().zip(&other).enumerate() {
            needed[index] |= a != b;
        }
    }
    for (((argument, from), to), is_needed) in arguments.iter_mut().zip(&types).zip(&method.parameters).zip(needed) {
        let is_known = !matches!(to, Type::Reference(_) | Type::Pointer(_) | Type::MethodParameter(_));
        if is_needed
            && is_known
            && !is_exact(argument, from, to)
            && !matches!(argument, Expr::Lambda(_) | Expr::Delegate(..) | Expr::NewArray(..))
        {
            let old = std::mem::replace(argument, Expr::NULL);
            *argument = Expr::Cast(to.clone(), Box::new(old));
        }
    }
}

/// Whether a class has a public method for that of an interface
fn has_public_method(context: &Context, of: &Type, method: &MethodRef) -> bool {
    let mut current = Some(of.clone());
    for _ in 0..50 {
        let Some(of) = current else { return false };
        // Nothing is known about types which are missing.
        let Some(id) = context.code.definition(&of) else { return true };
        let is_same = |a: &Type, b: &Type| {
            let a = a.substitute(of.arguments(), &method.arguments);
            a == *b || is_open(&a) || is_open(b)
        };
        let is_found = context.code.get(id).methods.iter().any(|m| {
            m.name == method.name
                && m.flags & method_flags::ACCESS == 6
                && m.parameters.len() == method.parameters.len()
                && m.parameters.iter().zip(&method.parameters).all(|(a, b)| is_same(&a.parameter_type, b))
                && is_same(&m.return_type, &method.result)
        });
        if is_found {
            return true;
        }
        current = context.code.parent(&of);
    }
    // Damaged types
    true
}

/// Removes conversions which are not needed and marks references.
fn statements(context: &Context, block: &mut Block, result: &Type) {
    let change = |target: &Type, value: &mut Expr| {
        fix_choice(context, value, target);
        if is_implicit(context, value) && context.type_of(value) == *target {
            take_cast(value);
        }
    };
    let refer = |value: &mut Expr| {
        if !matches!(value, Expr::AddressOf(_)) {
            let old = std::mem::replace(value, Expr::NULL);
            let old = match context.type_of(&old) {
                Type::Pointer(of) => Expr::Dereference(Box::new(old), (*of).clone()),
                _ => old,
            };
            *value = Expr::AddressOf(Box::new(old));
        }
    };
    let mut assign = |value: &mut Expr| {
        if let Expr::Assign(None, target, value) = value {
            let of = context.type_of(target);
            if matches!(of, Type::Reference(_)) {
                refer(value);
            } else {
                change(&of, value);
            }
        }
    };
    transform_block(block, &mut assign);
    fn returns(block: &mut Block, action: &mut dyn FnMut(&mut Stmt)) {
        for statement in block {
            action(statement);
            statement.blocks_mut(&mut |inner| returns(inner, action));
        }
    }
    returns(block, &mut |statement| {
        if let Stmt::Return(Some(value)) = statement {
            if let Type::Reference(of) = result {
                let to = Type::Pointer(of.clone());
                if matches!(context.type_of(value), Type::Pointer(_)) && context.type_of(value) != to {
                    let old = std::mem::replace(value, Expr::NULL);
                    *value = Expr::Cast(to, Box::new(old));
                }
                refer(value);
            } else {
                change(result, value);
            }
        }
    });
    transform_lists(block, &mut |list| {
        for statement in list.iter_mut() {
            if let Stmt::Switch(value, parts) = statement {
                let labels = parts.iter_mut().flat_map(|p| p.0.iter_mut().flatten());
                switch_value(context, value, labels.collect());
                let of = context.type_of(value);
                for label in parts.iter_mut().flat_map(|p| p.0.iter_mut().flatten()) {
                    let old = std::mem::replace(label, Expr::NULL);
                    *label = context.coerce(old, &of);
                }
            }
        }
        // Reading something without using it is only allowed as a part of a statement.
        list.retain(|s| !matches!(s, Stmt::Expr(value) if super::stack::is_pure(value)));
    });
}

/// Puts numbers which are added to the value of a `switch` statement into the labels, and uses the names of enumerations.
fn switch_value(context: &Context, value: &mut Expr, mut labels: Vec<&mut Expr>) {
    let offset = match value {
        Expr::Binary(BinaryOp::Subtract, _, b) => b.as_int(),
        Expr::Binary(BinaryOp::Add, _, b) => b.as_int().map(|b| -b),
        _ => None,
    };
    if let Some(offset) = offset
        && labels.iter().all(|l| l.as_int().is_some_and(|l| i32::try_from(l + offset).is_ok()))
        && let Expr::Binary(_, inner, _) = value
    {
        *value = std::mem::replace(&mut **inner, Expr::NULL);
        labels.iter_mut().for_each(|l| **l = Expr::int((l.as_int().unwrap_or(0) + offset) as i32));
    }
    if let Expr::Cast(Type::Primitive(_), inner) = value
        && context.code.enum_type(&context.type_of(inner)).is_some()
        && labels.iter().all(|l| l.as_int().is_some())
    {
        *value = std::mem::replace(&mut **inner, Expr::NULL);
    }
}

/// Marks the variables of references to something that cannot be changed.
pub fn read_only_references(context: &mut Context, method: &Method, block: &mut Block) {
    let mut found: Vec<VarId> = method
        .parameters
        .iter()
        .enumerate()
        .filter(|(_, p)| ReferenceKind::new(p.flags) == ReferenceKind::In)
        .map(|(i, _)| i as VarId)
        .collect();
    let count = found.len();
    for _ in 0..5 {
        let before = found.len();
        visit_block(block, &mut |value| {
            if let Expr::Assign(None, target, source) = value
                && let (Expr::Variable(variable), Expr::AddressOf(source)) = (&**target, &**source)
                && !found.contains(variable)
                && is_read_only(context, source, &found)
            {
                found.push(*variable);
            }
        });
        if found.len() == before {
            break;
        }
    }
    for &variable in &found[count..] {
        context.variables[variable as usize].reference = ReferenceKind::In;
    }
}

fn is_read_only(context: &Context, value: &Expr, variables: &[VarId]) -> bool {
    let returns = |method: &MethodRef| {
        method.id.is_some_and(|id| {
            let definition = &context.code.get(id.owner).methods[id.index as usize];
            ["IsReadOnlyAttribute", "InAttribute"].iter().any(|name| has_attribute(context.code, &definition.return_attributes, name))
        })
    };
    match value {
        Expr::Variable(variable) => variables.contains(variable),
        Expr::Field(target, field) => {
            let flags = field.id.map_or(0, |(owner, index)| context.code.get(owner).fields[index as usize].flags);
            flags & field_flags::READ_ONLY != 0
                || target.as_ref().is_some_and(|t| context.code.is_value_type(&context.type_of(t)) && is_read_only(context, t, variables))
        }
        Expr::Call(_, method, _) | Expr::Property(_, method, _) => returns(method),
        Expr::Dereference(inner, _) => is_read_only(context, inner, variables),
        _ => false,
    }
}

/// Whether a type was made for a field with `fixed`
fn is_buffer(context: &Context, of: &Type) -> bool {
    context.code.name_of(of).is_some_and(|(_, name)| name.ends_with(">e__FixedBuffer"))
}

/// Whether code uses pointers
pub fn is_unsafe(context: &Context, body: &MethodBody) -> bool {
    fn has_pointer(of: &Type) -> bool {
        match of {
            Type::Pointer(_) | Type::FunctionPointer => true,
            Type::Generic(generic) => generic.1.iter().any(has_pointer),
            Type::Array(t) | Type::Matrix(t, _) | Type::Reference(t) => has_pointer(t),
            _ => false,
        }
    }
    let mut result = false;
    let mut visit = |value: &Expr| {
        result |= match value {
            Expr::Variable(v) => has_pointer(&context.variable_type(*v)),
            Expr::Field(_, field) => has_pointer(&field.field_type),
            Expr::Element(target, _) => matches!(&**target, Expr::Field(_, f) if is_buffer(context, &f.field_type)),
            Expr::Property(_, method, _) | Expr::Call(_, method, _) | Expr::New(method, ..) | Expr::Delegate(_, _, method) => {
                has_pointer(&method.result) || method.parameters.iter().any(has_pointer)
            }
            Expr::SizeOf(of) => !matches!(of, Type::Primitive(_)),
            Expr::Cast(of, _) => has_pointer(of),
            Expr::StackAlloc(..) => true,
            _ => false,
        };
    };
    visit_block(&body.block, &mut visit);
    if let Some(call) = &body.constructor_call {
        call.arguments.iter().for_each(|a| visit_expression(a, &mut visit));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::il::definition_ref;

    const PUBLIC: u16 = 6;
    const PROTECTED: u16 = 4;

    fn method(name: &str, flags: u16, parameter: Option<Type>) -> Method {
        let create = |parameter_type| Parameter { name: "value".into(), flags: 0, parameter_type, default: None, attributes: Vec::new() };
        Method {
            name: name.into(),
            flags,
            implementation: 0,
            return_type: Type::VOID,
            parameters: parameter.map_or_else(Vec::new, |p| vec![create(p)]),
            generic_parameters: Vec::new(),
            attributes: Vec::new(),
            return_attributes: Vec::new(),
            overrides: Vec::new(),
            import: None,
            body: Default::default(),
        }
    }

    /// The target of `this.method(value)` after the change
    fn target(code: &Code, owner: u32, method: (u32, u32), value: Expr) -> Expr {
        let context = Context { code, owner: Type::Class(owner), variables: Vec::new(), parameters: 0 };
        let id = MethodId { owner: method.0, index: method.1 };
        let method = definition_ref(code, Type::Class(method.0), id, Vec::new());
        let arguments = if method.parameters.is_empty() { Vec::new() } else { vec![value] };
        let mut call = Expr::Call(Some(Box::new(Expr::This)), Arc::new(method), arguments);
        super::call(&context, &mut call);
        let Expr::Call(Some(target), ..) = call else { panic!("the call is gone") };
        *target
    }

    #[test]
    fn methods_of_parents_are_not_replaced_by_own_ones() {
        let mut code = Code::default();
        let virtual_flags = method_flags::VIRTUAL | method_flags::NEW_SLOT;
        let parent = vec![
            method("Add", PUBLIC | virtual_flags, Some(Type::OBJECT)),
            method("Enter", PROTECTED, Some(Type::OBJECT)),
            method("Leave", PUBLIC, Some(Type::OBJECT)),
        ];
        let own = vec![method("Add", PUBLIC, Some(Type::STRING)), method("Enter", PUBLIC, Some(Type::STRING))];
        code.types.push(TypeDef { name: "Container".into(), methods: parent, ..Default::default() });
        code.types.push(TypeDef { name: "Array".into(), parent: Some(Type::Class(0)), methods: own, ..Default::default() });
        let text = || Expr::Constant(Constant::String("a".into()));
        // The method can be overridden, so the object decides which one is called.
        assert_eq!(target(&code, 1, (0, 0), text()), Expr::Cast(Type::Class(0), Box::new(Expr::This)));
        assert_eq!(target(&code, 1, (0, 1), text()), Expr::Base);
        // Nothing else has the name, or the value does not fit.
        assert_eq!(target(&code, 1, (0, 2), text()), Expr::This);
        assert_eq!(target(&code, 1, (0, 0), Expr::Default(Type::OBJECT)), Expr::This);
        assert_eq!(target(&code, 1, (1, 0), text()), Expr::This);
    }

    #[test]
    fn structures_call_the_general_methods() {
        let mut code = Code::default();
        let own = vec![method("GetHashCode", PUBLIC | method_flags::VIRTUAL, None)];
        code.types.push(TypeDef { namespace: "System".into(), name: "ValueType".into(), methods: own.clone(), ..Default::default() });
        code.types.push(TypeDef { name: "Offset".into(), kind: Kind::Struct, methods: own, ..Default::default() });
        assert_eq!(target(&code, 1, (0, 0), Expr::NULL), Expr::Base);
        assert_eq!(target(&code, 1, (1, 0), Expr::NULL), Expr::This);
    }
}
