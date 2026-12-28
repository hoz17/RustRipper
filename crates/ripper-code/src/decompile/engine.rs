//! Restores the use of public members of Unity and .NET.
//!
//! The compiler of IL2CPP puts the code of short methods into their callers, so a script seems to use private fields of the
//! engine. The scripts of a project can be adapted to that, but the engine cannot. Known members get their public form here,
//! and the others are read and written by name with the class `HiddenMember`, which is added to the project.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::access::{is_accessible, is_type_accessible};
use super::stack::is_pure;
use super::tree::*;
use super::types::Context;
use crate::ast::*;
use crate::model::*;

/// The name of the class, its assembly and its file
pub const HELPER: &str = "HiddenMember";

const INT: Type = Type::Primitive(Primitive::I32);

/// Private fields and the public properties which return them. IL2CPP removes the properties which are not called.
const PROPERTIES: &[(&str, &str, &str)] = &[
    ("ProfilerMarker", "m_Ptr", "Handle"),
    ("HandleRef", "_wrapper", "Wrapper"),
    ("HandleRef", "m_wrapper", "Wrapper"),
    ("HandleRef", "_handle", "Handle"),
    ("Bounds", "m_Center", "center"),
    ("Bounds", "m_Extents", "extents"),
    ("Ray", "m_Origin", "origin"),
    ("Ray", "m_Direction", "direction"),
    ("Scene", "m_Handle", "handle"),
    ("ShaderTagId", "m_Id", "id"),
    ("RenderTextureDescriptor", "_flags", "flags"),
    ("RenderTextureDescriptor", "_graphicsFormat", "graphicsFormat"),
    ("GlyphPairAdjustmentRecord", "m_FirstAdjustmentRecord", "firstAdjustmentRecord"),
    ("GlyphPairAdjustmentRecord", "m_SecondAdjustmentRecord", "secondAdjustmentRecord"),
    ("GlyphPairAdjustmentRecord", "m_FeatureLookupFlags", "featureLookupFlags"),
    ("AnimatorStateInfo", "m_Name", "shortNameHash"),
    ("AnimatorStateInfo", "m_FullPath", "fullPathHash"),
    ("AnimatorStateInfo", "m_NormalizedTime", "normalizedTime"),
    ("AnimatorStateInfo", "m_Length", "length"),
    ("AnimatorStateInfo", "m_Speed", "speed"),
    ("AnimatorStateInfo", "m_SpeedMultiplier", "speedMultiplier"),
    ("AnimatorStateInfo", "m_Tag", "tagHash"),
    ("NativeArray`1", "m_Length", "Length"),
    ("ReadOnlySpan`1", "_length", "Length"),
    ("Span`1", "_length", "Length"),
    ("List`1", "_size", "Count"),
    ("Nullable`1", "hasValue", "HasValue"),
    ("Nullable`1", "has_value", "HasValue"),
];

fn take(value: &mut Expr) -> Expr {
    std::mem::replace(value, Expr::NULL)
}

fn cast(to: Type, value: Expr) -> Expr {
    Expr::Cast(to, Box::new(value))
}

/// Whether a type comes with Unity and is not a part of the project
fn is_engine(code: &Code, id: TypeId) -> bool {
    code.assemblies.get(code.get(id).assembly as usize).is_some_and(|a| a.is_engine)
}

/// Whether code outside of the engine cannot use a field
fn is_hidden(context: &Context, field: &FieldRef) -> bool {
    field.id.is_some_and(|(owner, index)| {
        is_engine(context.code, owner) && !is_accessible(context, owner, context.code.get(owner).fields[index as usize].flags)
    })
}

/// A method or property which IL2CPP may have removed from the game
fn method(owner: Type, name: &str, parameters: Vec<Type>, result: Type, is_static: bool) -> Arc<MethodRef> {
    let name = name.into();
    Arc::new(MethodRef { owner, name, id: None, parameters, result, arguments: Vec::new(), is_static, is_inferred: true })
}

fn property(object: Expr, owner: &Type, name: &str, result: Type) -> Expr {
    Expr::Property(Some(Box::new(object)), method(owner.clone(), &format!("get_{name}"), Vec::new(), result, false), Vec::new())
}

fn missing(assembly: &str, namespace: &str, name: &str) -> Type {
    Type::Missing(Arc::new(MissingType {
        assembly: assembly.into(),
        namespace: namespace.into(),
        name: name.into(),
        parent: None,
        is_value: false,
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeArray {
    Plain,
    ReadOnly,
}

fn native_array(code: &Code, of: &Type) -> Option<NativeArray> {
    let definition = code.get(code.definition(of)?);
    let is_native_array = |t: &TypeDef| &*t.name == "NativeArray`1" && &*t.namespace == "Unity.Collections";
    if is_native_array(definition) {
        return Some(NativeArray::Plain);
    }
    (&*definition.name == "ReadOnly" && definition.declaring.is_some_and(|d| is_native_array(code.get(d)))).then_some(NativeArray::ReadOnly)
}

/// Whether a type is the enumerator of a `NativeArray`
fn is_enumerator(code: &Code, of: &Type) -> bool {
    let Some(id) = code.definition(of) else { return false };
    let definition = code.get(id);
    &*definition.name == "Enumerator" && definition.declaring.is_some_and(|d| native_array(code, &Type::Class(d)).is_some())
}

/// The public way to the memory of an array
fn buffer(kind: NativeArray, array: Expr, of: Type) -> Expr {
    let owner = missing("UnityEngine.CoreModule", "Unity.Collections.LowLevel.Unsafe", "NativeArrayUnsafeUtility");
    let name = match kind {
        NativeArray::Plain => "GetUnsafeBufferPointerWithoutChecks",
        NativeArray::ReadOnly => "GetUnsafeReadOnlyPtr",
    };
    Expr::Call(None, method(owner, name, vec![of], Type::Pointer(Arc::new(Type::VOID)), true), vec![array])
}

fn is_buffer(field: &FieldRef) -> bool {
    &*field.name == "m_Buffer"
}

/// `((T*)array.m_Buffer)[index]` as `array[index]`
fn element(context: &Context, value: &Expr) -> Option<Expr> {
    let Expr::Element(target, index) = value else { return None };
    let ([index], Expr::Cast(Type::Pointer(of), inner)) = (index.as_slice(), &**target) else { return None };
    let Expr::Field(Some(array), field) = &**inner else { return None };
    native_array(context.code, &field.owner).filter(|_| is_buffer(field))?;
    if field.owner.arguments().first() != Some(&**of) {
        return None;
    }
    let mut index = index.clone();
    if context.type_of(&index) != INT {
        index = match index {
            Expr::Cast(_, inner) if context.type_of(&inner) == INT => *inner,
            other => cast(INT, other),
        };
    }
    let getter = method(field.owner.clone(), "get_Item", vec![INT], (**of).clone(), false);
    Some(Expr::Property(Some(array.clone()), getter, vec![index]))
}

/// Replaces the enumerators of native arrays by the arrays, which is what all of their code does with them.
fn remove_enumerators(context: &mut Context, block: &mut Block) {
    let mut total: HashMap<VarId, usize> = HashMap::new();
    let mut fields: HashMap<VarId, usize> = HashMap::new();
    visit_block(block, &mut |value| match value {
        Expr::Variable(variable) => *total.entry(*variable).or_default() += 1,
        Expr::Field(Some(object), field) if matches!(&*field.name, "m_Array" | "m_Index") => {
            if let Expr::Variable(variable) = **object {
                *fields.entry(variable).or_default() += 1;
            }
        }
        _ => {}
    });
    // The variables with one value, and the variable or place for the array
    let mut arrays: HashMap<VarId, Expr> = HashMap::new();
    let mut changed = HashSet::new();
    visit_block(block, &mut |value| {
        if let Expr::Assign(_, target, _) = value
            && let Expr::Field(Some(object), _) = &**target
            && let Expr::Variable(variable) = **object
        {
            changed.insert(variable);
        }
    });
    let is_possible = |context: &Context, variable: VarId| {
        is_enumerator(context.code, &context.variable_type(variable))
            && !changed.contains(&variable)
            && total.get(&variable) == Some(&(fields.get(&variable).copied().unwrap_or(0) + 1))
    };
    transform_lists(block, &mut |list| {
        for statement in list {
            let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { continue };
            let Expr::Variable(variable) = **target else { continue };
            if !is_possible(context, variable) {
                continue;
            }
            let array = match &mut **value {
                Expr::Call(Some(object), method, _) if &*method.name == "GetEnumerator" => match take(object) {
                    Expr::AddressOf(inner) => *inner,
                    other => other,
                },
                Expr::New(_, arguments, members) if arguments.is_empty() => {
                    let array = members.iter_mut().find_map(|m| match m {
                        Initializer::Member(name, value) if &**name == "m_Array" => Some(value),
                        _ => None,
                    });
                    let Some(array) = array else { continue };
                    take(array)
                }
                _ => continue,
            };
            let of = context.type_of(&array);
            let of = context.value_of_reference(&of).clone();
            let new = context.add_variable(of);
            **target = Expr::Variable(new);
            **value = array;
            arrays.insert(variable, Expr::Variable(new));
        }
    });
    if arrays.is_empty() {
        return;
    }
    transform_block(block, &mut |value| {
        if let Expr::Field(Some(object), field) = value
            && let Expr::Variable(variable) = **object
            && let Some(array) = arrays.get(&variable)
        {
            *value = if &*field.name == "m_Array" { array.clone() } else { Expr::int(-1) };
        }
    });
}

/// The parts of `color.rgba` in the order of its bits
const COLOR_PARTS: [&str; 4] = ["r", "g", "b", "a"];

fn color_part(object: &Expr, owner: &Type, index: usize) -> Expr {
    let byte = Type::Primitive(Primitive::U8);
    let field = FieldRef { owner: owner.clone(), name: COLOR_PARTS[index].into(), id: None, field_type: byte, is_static: false };
    Expr::Field(Some(Box::new(object.clone())), Arc::new(field))
}

/// The color and the number of the part for `color.rgba`, `color.rgba >> 8`, `(uint)(color.rgba >> 16)` and so on
fn shifted_color(value: &Expr) -> Option<(&Expr, &Type, usize)> {
    match value {
        Expr::Field(Some(object), field) if &*field.name == "rgba" => Some((object, &field.owner, 0)),
        Expr::Cast(Type::Primitive(Primitive::I32 | Primitive::U32 | Primitive::I64 | Primitive::U64), inner) => shifted_color(inner),
        Expr::Binary(BinaryOp::ShiftRight, inner, count) => {
            let (object, owner, index) = shifted_color(inner)?;
            let count = usize::try_from(count.as_int()?).ok().filter(|c| c % 8 == 0)? / 8;
            (index + count < 4).then_some((object, owner, index + count))
        }
        _ => None,
    }
}

/// The color for a number: `new Color32(r, g, b, a)`
fn color(owner: &Type, value: &Expr) -> Option<Expr> {
    let byte = Type::Primitive(Primitive::U8);
    let mut inner = value;
    while let Expr::Cast(Type::Primitive(Primitive::I32 | Primitive::U32), next) = inner {
        inner = next;
    }
    if let Some((object, _, 0)) = shifted_color(inner) {
        return Some(object.clone());
    }
    let parts: Vec<Expr> = if let Some(number) = value.as_int() {
        (0..4).map(|i| Expr::int((number >> (8 * i) & 255) as i32)).collect()
    } else if is_pure(value) {
        let part = |i: i32| match i {
            0 => cast(byte.clone(), value.clone()),
            _ => cast(byte.clone(), Expr::Binary(BinaryOp::ShiftRight, Box::new(value.clone()), Box::new(Expr::int(8 * i)))),
        };
        (0..4).map(part).collect()
    } else {
        return None;
    };
    Some(Expr::New(method(owner.clone(), ".ctor", vec![byte; 4], Type::VOID, false), parts, Vec::new()))
}

fn restore_colors(value: &mut Expr) {
    if let Expr::New(method, arguments, members) = &*value
        && arguments.is_empty()
        && let [Initializer::Member(name, number)] = members.as_slice()
        && &**name == "rgba"
    {
        if let Some(new) = color(&method.owner, number) {
            *value = new;
        }
        return;
    }
    if let Expr::Assign(None, target, number) = value
        && let Expr::Field(Some(object), field) = &**target
        && &*field.name == "rgba"
    {
        if let Some(new) = color(&field.owner, number) {
            *value = Expr::Assign(None, object.clone(), Box::new(new));
        }
        return;
    }
    let part = match &*value {
        Expr::Cast(Type::Primitive(Primitive::U8), inner) => shifted_color(inner),
        Expr::Binary(BinaryOp::And, inner, mask) if mask.as_int() == Some(255) => shifted_color(inner),
        Expr::Binary(BinaryOp::ShiftRight, ..) => shifted_color(value).filter(|p| p.2 == 3),
        _ => None,
    };
    if let Some((object, owner, index)) = part {
        *value = color_part(object, owner, index);
    }
}

/// Members whose public form is known. This is done before the loops are restored, which need to see arrays.
pub fn restore_members(context: &mut Context, block: &mut Block) {
    remove_enumerators(context, block);
    let context = &*context;
    // Elements which are changed in place stay behind a pointer, because the indexer returns a copy.
    let is_place = |value: &Expr| matches!(value, Expr::Field(..) | Expr::Element(..));
    let keep = |target: &mut Expr| {
        let mut current = target;
        while let Expr::Field(Some(object), _) = current {
            current = object;
        }
        if let Expr::Element(array, _) = current
            && let Expr::Cast(_, inner) = &mut **array
            && let Expr::Field(Some(object), field) = &mut **inner
            && is_buffer(field)
            && let Some(kind) = native_array(context.code, &field.owner)
        {
            **inner = buffer(kind, take(object), field.owner.clone());
        }
    };
    transform_block(block, &mut |value| match value {
        Expr::Assign(_, target, _) if matches!(**target, Expr::Field(..)) => keep(target),
        Expr::Increment(_, _, target) | Expr::AddressOf(target) if is_place(target) => keep(target),
        Expr::Call(Some(target), _, _) | Expr::Property(Some(target), _, _) if is_place(target) => keep(target),
        _ => {}
    });
    transform_block(block, &mut |value| {
        restore_colors(value);
        if let Some(new) = element(context, value) {
            *value = new;
        }
    });
    transform_block(block, &mut |value| {
        if let Expr::Field(Some(object), field) = value
            && is_buffer(field)
            && let Some(kind) = native_array(context.code, &field.owner)
        {
            *value = buffer(kind, take(object), field.owner.clone());
        }
    });
}

/// Whether a value can be put into an `object`
fn can_be_object(context: &Context, of: &Type) -> bool {
    match of {
        Type::Pointer(_) | Type::Reference(_) | Type::FunctionPointer => false,
        Type::Primitive(Primitive::Void | Primitive::TypedReference) => false,
        _ => !context.code.definition(of).is_some_and(|id| {
            let definition = context.code.get(id);
            matches!(&*definition.name, "Span`1" | "ReadOnlySpan`1" | "ByReference`1")
                || crate::model::has_attribute(context.code, &definition.attributes, "IsByRefLikeAttribute")
        }),
    }
}

fn can_be_named(context: &Context, of: &Type) -> bool {
    match of {
        Type::Generic(generic) => can_be_named(context, &generic.0) && generic.1.iter().all(|a| can_be_named(context, a)),
        Type::Array(inner) | Type::Matrix(inner, _) => can_be_named(context, inner),
        Type::Class(id) => !is_engine(context.code, *id) || is_type_accessible(context, *id),
        _ => true,
    }
}

fn text(name: &str) -> Expr {
    Expr::Constant(Constant::String(name.into()))
}

fn helper(name: &str, arguments: Vec<Type>, parameters: Vec<Type>, result: Type) -> Arc<MethodRef> {
    let owner = missing(HELPER, "", HELPER);
    let is_inferred = arguments.is_empty();
    Arc::new(MethodRef { owner, name: name.into(), id: None, parameters, result, arguments, is_static: true, is_inferred })
}

/// `HiddenMember.Get<T>(object, "name")`
fn get(context: &Context, object: &Option<Box<Expr>>, field: &FieldRef) -> Option<Expr> {
    let of = &field.field_type;
    if !can_be_object(context, of) || !can_be_named(context, of) {
        return None;
    }
    let target = match object {
        Some(object) if can_be_object(context, &field.owner) => (**object).clone(),
        None if can_be_named(context, &field.owner) => Expr::TypeOf(field.owner.clone()),
        _ => return None,
    };
    let get = helper("Get", vec![of.clone()], vec![Type::OBJECT, Type::STRING], of.clone());
    Some(Expr::Call(None, get, vec![target, text(&field.name)]))
}

/// `HiddenMember.Set(ref object, "name", value)`
fn set(context: &Context, object: Option<&Expr>, owner: &Type, name: &str, value: Expr) -> Option<Expr> {
    let of = context.type_of(&value);
    if !can_be_object(context, &of) || !can_be_object(context, owner) {
        return None;
    }
    let (target, to) = match object {
        Some(object) if context.code.is_value_type(owner) => {
            (Expr::AddressOf(Box::new(object.clone())), Type::Reference(Arc::new(owner.clone())))
        }
        Some(object) => (object.clone(), Type::OBJECT),
        None if can_be_named(context, owner) => (Expr::TypeOf(owner.clone()), Type::OBJECT),
        None => return None,
    };
    let set = helper("Set", Vec::new(), vec![to, Type::STRING, Type::OBJECT], Type::VOID);
    Some(Expr::Call(None, set, vec![target, text(name), value]))
}

fn is_fixed_buffer(code: &Code, of: &Type) -> bool {
    code.definition(of).is_some_and(|id| code.get(id).name.ends_with("e__FixedBuffer"))
}

/// Structures with members which only the engine can set: `value = other; value.a = b;` instead of `new T { a = b, … }`
fn separate_members(context: &mut Context, block: &mut Block) {
    /// Takes the first structure of this kind out of a statement.
    fn find(context: &Context, value: &mut Expr) -> Option<Expr> {
        let mut result = None;
        value.transform(&mut |part| {
            let Expr::New(method, arguments, members) = part else { return };
            if result.is_some() || !arguments.is_empty() || !context.code.is_value_type(&method.owner) {
                return;
            }
            let is_special = members.iter().any(|m| match m {
                Initializer::Member(name, value) => {
                    member(context, &method.owner, name).is_some_and(|f| is_hidden(context, &f))
                        || matches!(value, Expr::New(m, ..) if is_fixed_buffer(context.code, &m.owner))
                }
                _ => false,
            });
            if is_special && members.iter().all(|m| matches!(m, Initializer::Member(..))) {
                result = Some(std::mem::replace(part, Expr::Receiver));
            }
        });
        result
    }
    transform_lists(block, &mut |list| {
        let mut index = 0;
        while index < list.len() {
            if !matches!(list[index], Stmt::Expr(_) | Stmt::Declare(..) | Stmt::Return(_) | Stmt::If(..) | Stmt::Throw(_)) {
                index += 1;
                continue;
            }
            let mut found = None;
            list[index].expressions_mut(&mut |value| {
                if found.is_none() {
                    found = find(context, value);
                }
            });
            let Some(Expr::New(constructor, _, members)) = found else {
                index += 1;
                continue;
            };
            let owner = constructor.owner.clone();
            let variable = context.add_variable(owner.clone());
            let mut is_replaced = false;
            list[index].expressions_mut(&mut |value| {
                value.transform(&mut |part| {
                    if *part == Expr::Receiver && !is_replaced {
                        *part = Expr::Variable(variable);
                        is_replaced = true;
                    }
                });
            });
            let new = build(context, &owner, variable, members);
            let count = new.len();
            list.splice(index..index, new);
            index += count;
        }
    });
}

/// The field with a name in a structure
fn member(context: &Context, owner: &Type, name: &str) -> Option<FieldRef> {
    let id = context.code.definition(owner)?;
    let index = context.code.get(id).fields.iter().position(|f| *f.name == *name)?;
    Some(crate::il::field_definition_ref(context.code, owner.clone(), (id, index as u32)))
}

/// The statements which create a structure in a variable
fn build(context: &Context, owner: &Type, variable: VarId, members: Vec<Initializer>) -> Vec<Stmt> {
    let target = || Expr::Variable(variable);
    let assign = |target: Expr, value: Expr| Stmt::Expr(Expr::Assign(None, Box::new(target), Box::new(value)));
    /// The object from which a member with the same name is copied
    fn origin<'e>(owner: &Type, name: &str, mut value: &'e Expr) -> Option<&'e Expr> {
        while let Expr::Cast(_, inner) = value {
            value = inner;
        }
        let plain = |n: &str| n.trim_start_matches("m_").trim_start_matches('_').to_lowercase();
        match value {
            Expr::Field(Some(object), field) if field.owner == *owner && plain(&field.name) == plain(name) => Some(object),
            Expr::Property(Some(object), getter, _) if getter.owner == *owner && plain(property_name(&getter.name)) == plain(name) => {
                Some(object)
            }
            _ => None,
        }
    }
    let members = members.into_iter().filter_map(|m| if let Initializer::Member(name, value) = m { Some((name, value)) } else { None });
    let members: Vec<(Arc<str>, Expr)> = members.collect();
    let hidden = |name: &str| member(context, owner, name).filter(|f| is_hidden(context, f));
    let base = members.iter().filter(|(name, _)| hidden(name).is_some()).find_map(|(name, value)| origin(owner, name, value)).cloned();
    let mut result = vec![assign(target(), base.clone().unwrap_or_else(|| Expr::Default(owner.clone())))];
    for (name, value) in members {
        if base.is_some() && origin(owner, &name, &value) == base.as_ref() {
            continue;
        }
        if let Expr::New(method, _, parts) = &value
            && is_fixed_buffer(context.code, &method.owner)
            && let [Initializer::Member(_, first)] = parts.as_slice()
            && let Some(field) = member(context, owner, &name)
        {
            let buffer = Expr::Field(Some(Box::new(target())), Arc::new(field));
            result.push(assign(Expr::Element(Box::new(buffer), vec![Expr::int(0)]), first.clone()));
            continue;
        }
        if hidden(&name).is_some() {
            let of = context.type_of(&value);
            result.push(match set(context, Some(&target()), owner, &name, value) {
                Some(call) => Stmt::Expr(call),
                None => Stmt::Expr(Expr::Unknown(format!("the hidden field {name}").into(), of, Vec::new())),
            });
            continue;
        }
        let place = match member(context, owner, &name) {
            Some(field) => Expr::Field(Some(Box::new(target())), Arc::new(field)),
            None => property(target(), owner, &name, context.type_of(&value)),
        };
        result.push(assign(place, value));
    }
    result
}

fn property_name(name: &str) -> &str {
    name.strip_prefix("get_").or_else(|| name.strip_prefix("set_")).unwrap_or(name)
}

/// The public property for a hidden field
fn public_property(context: &Context, object: &Expr, field: &FieldRef) -> Option<Expr> {
    let id = context.code.definition(&field.owner)?;
    let class = &*context.code.get(id).name;
    let name = PROPERTIES.iter().find(|p| p.0 == class && p.1 == &*field.name)?.2;
    Some(property(object.clone(), &field.owner, name, field.field_type.clone()))
}

fn restore_call(context: &Context, value: &mut Expr) {
    let Expr::Call(target, method, arguments) = value else { return };
    let code = context.code;
    let Some(id) = method.id.filter(|id| is_engine(code, id.owner)) else { return };
    match (&*code.get(id.owner).name, &*method.name) {
        ("List`1", "AddWithResize") => {
            let mut public = (**method).clone();
            (public.name, public.id) = ("Add".into(), None);
            *method = Arc::new(public);
            return;
        }
        ("GCHandle", "GetTarget") => {
            if let [Expr::Cast(_, handle)] = arguments.as_mut_slice() {
                let handle = take(handle);
                *value = property(handle, &method.owner.clone(), "Target", Type::OBJECT);
            }
            return;
        }
        _ => {}
    }
    let definition = &code.get(id.owner).methods[id.index as usize];
    if is_accessible(context, id.owner, definition.flags) || &*method.name == ".ctor" || !method.arguments.is_empty() {
        return;
    }
    let is_simple = |of: &Type| can_be_object(context, of);
    // The value is enough for `in`.
    let is_value = |(index, of): (usize, &Type)| match of {
        Type::Reference(inner) => {
            is_simple(inner)
                && definition.parameters.get(index).is_some_and(|p| ReferenceKind::new(p.flags) == ReferenceKind::In)
                && matches!(arguments.get(index), Some(Expr::AddressOf(_)))
        }
        _ => is_simple(of),
    };
    let is_possible = method.parameters.iter().enumerate().all(is_value)
        && (method.result == Type::VOID || is_simple(&method.result) && can_be_named(context, &method.result))
        && is_simple(&method.owner);
    if !is_possible {
        return;
    }
    let target = match target {
        Some(target) => match take(target) {
            Expr::AddressOf(inner) => *inner,
            other => other,
        },
        None if can_be_named(context, &method.owner) => Expr::TypeOf(method.owner.clone()),
        None => return,
    };
    let of = if method.result == Type::VOID { Type::OBJECT } else { method.result.clone() };
    let mut parameters = vec![Type::OBJECT, Type::STRING];
    parameters.resize(2 + arguments.len(), Type::OBJECT);
    let mut all = vec![target, text(&method.name)];
    all.extend(arguments.drain(..).map(|argument| match argument {
        Expr::AddressOf(inner) => *inner,
        other => other,
    }));
    *value = Expr::Call(None, helper("Call", vec![of.clone()], parameters, of), all);
}

/// `ThrowHelper.ThrowArgumentNullException()` of .NET as `throw new ArgumentNullException()`
fn restore_exceptions(context: &Context, block: &mut Block) {
    let code = context.code;
    let exception = |method: &MethodRef| {
        let id = method.id.filter(|id| is_engine(code, id.owner) && &*code.get(id.owner).name == "ThrowHelper")?;
        let name = code.get(id.owner).methods[id.index as usize].name.strip_prefix("Throw")?.to_owned();
        let name = name.split('_').next()?;
        let of = ["System", "System.Collections.Generic", "System.Runtime.Serialization"]
            .iter()
            .find_map(|space| code.find(None, space, name))
            .or_else(|| code.find(None, "System", "InvalidOperationException"))?;
        Some(Expr::New(self::method(Type::Class(of), ".ctor", Vec::new(), Type::VOID, false), Vec::new(), Vec::new()))
    };
    transform_lists(block, &mut |list| {
        for statement in list {
            if let Stmt::Expr(Expr::Call(None, method, _)) = statement
                && let Some(new) = exception(method)
            {
                *statement = Stmt::Throw(Some(new));
            }
        }
    });
}

/// Everything else which only the engine can use
pub fn hide_members(context: &mut Context, block: &mut Block) {
    restore_exceptions(context, block);
    separate_members(context, block);
    let context = &*context;
    transform_block(block, &mut |value| {
        if let Expr::Field(Some(object), field) = value
            && &*field.name == "FixedElementField"
            && is_fixed_buffer(context.code, &field.owner)
        {
            *value = Expr::Element(Box::new(take(object)), vec![Expr::int(0)]);
        }
    });
    // The targets come first, because the fields in them are not read.
    transform_block(block, &mut |value| {
        if let Expr::Assign(op, target, new) = value
            && let Expr::Field(object, field) = &**target
            && is_hidden(context, field)
        {
            let new = match op {
                None => (**new).clone(),
                Some(op) => match get(context, object, field) {
                    Some(old) => Expr::Binary(*op, Box::new(old), new.clone()),
                    None => return,
                },
            };
            if let Some(call) = set(context, object.as_deref(), &field.owner, &field.name, new) {
                *value = call;
            }
        }
    });
    transform_block(block, &mut |value| {
        restore_call(context, value);
        if let Expr::Field(object, field) = value
            && is_hidden(context, field)
        {
            let known = object.as_deref().and_then(|object| public_property(context, object, field));
            if let Some(new) = known.or_else(|| get(context, object, field)) {
                *value = new;
            }
        }
    });
}

/// The source of the class which reads and writes hidden members
pub const HELPER_SOURCE: &str = r#"using System;
using System.Linq;
using System.Reflection;

/// <summary>
/// Reads and writes members of Unity and .NET which are not public.
/// The original code used public members, whose own code the compiler of the game had put into it.
/// </summary>
public static class HiddenMember
{
    private const BindingFlags All = BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance | BindingFlags.Static | BindingFlags.DeclaredOnly;

    /// <summary>The value of a field or property. The target is an object, or the type for static members.</summary>
    public static T Get<T>(object target, string name)
    {
        object instance = target is Type ? null : target;
        for (Type type = target as Type ?? target.GetType(); type != null; type = type.BaseType)
        {
            FieldInfo field = type.GetField(name, All);
            if (field != null)
            {
                return (T)field.GetValue(instance);
            }
            PropertyInfo property = type.GetProperty(name, All);
            if (property != null)
            {
                return (T)property.GetValue(instance);
            }
        }
        throw new MissingFieldException(target.ToString(), name);
    }

    /// <summary>Changes a field or property of an object, or a static one of a type.</summary>
    public static void Set(object target, string name, object value)
    {
        object instance = target is Type ? null : target;
        for (Type type = target as Type ?? target.GetType(); type != null; type = type.BaseType)
        {
            FieldInfo field = type.GetField(name, All);
            if (field != null)
            {
                field.SetValue(instance, Convert(value, field.FieldType));
                return;
            }
            PropertyInfo property = type.GetProperty(name, All);
            if (property != null)
            {
                property.SetValue(instance, Convert(value, property.PropertyType));
                return;
            }
        }
        throw new MissingFieldException(target.ToString(), name);
    }

    /// <summary>Changes a field or property of a structure.</summary>
    public static void Set<T>(ref T target, string name, object value) where T : struct
    {
        object copy = target;
        Set(copy, name, value);
        target = (T)copy;
    }

    /// <summary>Calls a method of an object, or a static one of a type.</summary>
    public static T Call<T>(object target, string name, params object[] arguments)
    {
        object instance = target is Type ? null : target;
        for (Type type = target as Type ?? target.GetType(); type != null; type = type.BaseType)
        {
            MethodInfo method = type.GetMethods(All).FirstOrDefault(m => m.Name == name && Fits(m.GetParameters(), arguments));
            if (method != null)
            {
                return (T)method.Invoke(instance, arguments);
            }
        }
        throw new MissingMethodException(target.ToString(), name);
    }

    private static bool Fits(ParameterInfo[] parameters, object[] arguments)
    {
        if (parameters.Length != arguments.Length)
        {
            return false;
        }
        for (int i = 0; i < parameters.Length; i++)
        {
            Type type = parameters[i].ParameterType;
            type = type.IsByRef ? type.GetElementType() : type;
            if (arguments[i] == null ? type.IsValueType : !type.IsInstanceOfType(arguments[i]))
            {
                return false;
            }
        }
        return true;
    }

    private static object Convert(object value, Type type)
    {
        if (value == null || type.IsInstanceOfType(value))
        {
            return value;
        }
        return type.IsEnum ? Enum.ToObject(type, value) : System.Convert.ChangeType(value, type);
    }
}
"#;
