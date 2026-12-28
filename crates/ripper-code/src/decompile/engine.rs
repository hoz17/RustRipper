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

/// The type which code can use for objects of a type of the engine: itself or the first parent which has a public name
fn visible(context: &Context, of: &Type) -> Type {
    if can_be_named(context, of) {
        return of.clone();
    }
    match of {
        Type::Array(inner) if !context.code.is_value_type(inner) => return Type::Array(Arc::new(visible(context, inner))),
        Type::Reference(inner) => return Type::Reference(Arc::new(visible(context, inner))),
        Type::Pointer(_) => return Type::Pointer(Arc::new(Type::VOID)),
        _ => {}
    }
    let mut current = context.code.parent(of);
    while let Some(parent) = current {
        if can_be_named(context, &parent) && !context.code.is(&parent, "System", "ValueType") {
            return parent;
        }
        current = context.code.parent(&parent);
    }
    Type::OBJECT
}

/// `typeof(T)`, or a search by name for types which code cannot use
fn type_value(context: &Context, of: &Type) -> Option<Expr> {
    if can_be_named(context, of) {
        return Some(Expr::TypeOf(of.clone()));
    }
    let Type::Class(id) = of else { return None };
    let mut definition = context.code.get(*id);
    let assembly = &context.code.assemblies[definition.assembly as usize].name;
    let mut name = definition.name.to_string();
    while let Some(outer) = definition.declaring {
        definition = context.code.get(outer);
        name = format!("{}+{name}", definition.name);
    }
    if !definition.namespace.is_empty() {
        name = format!("{}.{name}", definition.namespace);
    }
    let find = helper("Find", Vec::new(), vec![Type::STRING], context.system_type("Type"));
    Some(Expr::Call(None, find, vec![text(&format!("{name}, {assembly}"))]))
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
    if !can_be_object(context, &field.field_type) {
        return None;
    }
    let of = visible(context, &field.field_type);
    let target = match object {
        Some(object) if **object == Expr::Receiver => return None,
        Some(object) if can_be_object(context, &field.owner) => (**object).clone(),
        None => type_value(context, &field.owner)?,
        _ => return None,
    };
    let get = helper("Get", vec![of.clone()], vec![Type::OBJECT, Type::STRING], of.clone());
    Some(Expr::Call(None, get, vec![target, text(&field.name)]))
}

/// `HiddenMember.Set(ref object, "name", value)`
fn set(context: &Context, object: Option<&Expr>, owner: &Type, name: &str, value: Expr) -> Option<Expr> {
    let of = context.type_of(&value);
    if !can_be_object(context, &of) || !can_be_object(context, owner) || object == Some(&Expr::Receiver) {
        return None;
    }
    // The value of a new field is that of `default`.
    let value = if matches!(value, Expr::Default(_)) && !can_be_named(context, &of) { Expr::NULL } else { value };
    let (target, to) = match object {
        Some(object) if context.code.is_value_type(owner) => {
            (Expr::AddressOf(Box::new(object.clone())), Type::Reference(Arc::new(owner.clone())))
        }
        Some(object) => (object.clone(), Type::OBJECT),
        None => (type_value(context, owner)?, Type::OBJECT),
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
    if class == "Nullable`1" && &*field.name == "value" {
        let method = method(field.owner.clone(), "GetValueOrDefault", Vec::new(), field.field_type.clone(), false);
        return Some(Expr::Call(Some(Box::new(object.clone())), method, Vec::new()));
    }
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
        ("Matrix4x4", "Internal_Inverse3DAffine" | "Internal_Transpose" | "Internal_Inverse") => {
            let mut public = (**method).clone();
            (public.name, public.id) = (public.name["Internal_".len()..].into(), None);
            // The public methods get the matrix itself.
            if let (Some(Type::Reference(inner)), Some(first)) = (public.parameters.first().cloned(), arguments.first_mut()) {
                public.parameters[0] = (*inner).clone();
                if let Expr::AddressOf(matrix) = first {
                    *first = take(matrix);
                }
            }
            *method = Arc::new(public);
            return;
        }
        ("Decimal", "Abs") => {
            if let [Expr::AddressOf(number)] = arguments.as_mut_slice() {
                let of = method.owner.clone();
                *arguments = vec![take(number)];
                *method = self::method(context.system_type("Math"), "Abs", vec![of.clone()], of, true);
            }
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
    let has_name = can_be_named(context, &method.owner);
    if has_name && is_accessible(context, id.owner, definition.flags) || &*method.name == ".ctor" || !method.arguments.is_empty() {
        return;
    }
    if target.as_deref() == Some(&Expr::Receiver) {
        return;
    }
    if !has_name && definition.flags & method_flags::VIRTUAL != 0 {
        // The public parent has the same method.
        let parent = visible(context, &method.owner);
        if let Some(owner) = code.definition(&parent)
            && let Some(index) =
                code.get(owner).methods.iter().position(|m| m.name == method.name && m.parameters.len() == definition.parameters.len())
        {
            *method = Arc::new(crate::il::definition_ref(code, parent, MethodId { owner, index: index as u32 }, Vec::new()));
            return;
        }
    }
    let is_simple = |of: &Type| can_be_object(context, of);
    // The value is enough for `in`.
    let is_value = |(index, of): (usize, &Type)| match of {
        Type::Reference(inner) => {
            is_simple(inner)
                && definition.parameters.get(index).is_some_and(|p| ReferenceKind::new(p.flags) == ReferenceKind::In)
                && !matches!(arguments.get(index), Some(Expr::Unknown(..)) | None)
        }
        _ => is_simple(of),
    };
    let is_possible = method.parameters.iter().enumerate().all(is_value)
        && (method.result == Type::VOID || is_simple(&method.result))
        && is_simple(&method.owner);
    if !is_possible {
        return;
    }
    let target = match target {
        Some(target) => match take(target) {
            Expr::AddressOf(inner) => *inner,
            other => other,
        },
        None => match type_value(context, &method.owner) {
            Some(value) => value,
            None => return,
        },
    };
    let of = if method.result == Type::VOID { Type::OBJECT } else { visible(context, &method.result) };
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
            let Stmt::Expr(Expr::Call(None, method, _)) = statement else { continue };
            if let Some(new) = exception(method) {
                *statement = Stmt::Throw(Some(new));
            } else if &*method.name == "ThrowMinMaxException" && code.is(&method.owner, "System", "Math") {
                let new = self::method(context.system_type("ArgumentException"), ".ctor", Vec::new(), Type::VOID, false);
                *statement = Stmt::Throw(Some(Expr::New(new, Vec::new(), Vec::new())));
            }
        }
    });
}

/// `object?.Hidden()` as `if (object != null)`, because the object is an argument of the helper
fn separate_conditions(context: &Context, block: &mut Block) {
    let is_hidden = |method: &MethodRef| {
        method.id.is_some_and(|id| {
            is_engine(context.code, id.owner)
                && !is_accessible(context, id.owner, context.code.get(id.owner).methods[id.index as usize].flags)
        })
    };
    transform_lists(block, &mut |list| {
        for statement in list {
            let Stmt::Expr(Expr::NullConditional(object, inner)) = statement else { continue };
            if !is_pure(object)
                || !matches!(&**inner, Expr::Call(Some(target), method, _) if **target == Expr::Receiver && is_hidden(method))
            {
                continue;
            }
            let (object, mut inner) = (take(object), take(inner));
            if let Expr::Call(Some(target), ..) = &mut inner {
                **target = object.clone();
            }
            let condition = Expr::Binary(BinaryOp::NotEqual, Box::new(object), Box::new(Expr::NULL));
            *statement = Stmt::If(condition, vec![Stmt::Expr(inner)], Vec::new());
        }
    });
}

/// The two fields of a `Nullable` which get their values one after the other
fn join_nullables(context: &Context, block: &mut Block) {
    /// The place, whether this is `hasValue`, and the value
    fn part<'e>(context: &Context, statement: &'e Stmt) -> Option<(&'e Expr, bool, &'e Expr)> {
        let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { return None };
        let Expr::Field(Some(object), field) = &**target else { return None };
        let is_flag = matches!(&*field.name, "hasValue" | "has_value");
        (context.code.is(&field.owner, "System", "Nullable`1") && (is_flag || &*field.name == "value")).then_some((object, is_flag, value))
    }
    transform_lists(block, &mut |list| {
        let mut index = 0;
        while index < list.len() {
            let Some((place, is_flag, value)) = part(context, &list[index]) else {
                index += 1;
                continue;
            };
            let next = list.get(index + 1).and_then(|s| part(context, s)).filter(|n| n.0 == place && n.1 != is_flag);
            let (flag, number) = match (is_flag, next) {
                (true, next) => (Some(value), next.map(|n| n.2)),
                (false, next) => (next.map(|n| n.2), Some(value)),
            };
            let count = 1 + usize::from(next.is_some());
            let new = match (flag, number) {
                (Some(Expr::Constant(Constant::Bool(false))), _) => Expr::NULL,
                (None | Some(Expr::Constant(Constant::Bool(true))), Some(number)) => number.clone(),
                _ => {
                    index += 1;
                    continue;
                }
            };
            let place = match place {
                Expr::AddressOf(inner) => (**inner).clone(),
                other => other.clone(),
            };
            list.splice(index..index + count, [Stmt::Expr(Expr::Assign(None, Box::new(place), Box::new(new)))]);
            index += 1;
        }
    });
}

/// `span._pointer._value` and the lists which have no elements
fn restore_values(context: &Context, value: &mut Expr) {
    let code = context.code;
    fn class<'c>(code: &'c Code, of: &'c Type) -> &'c str {
        code.name_of(of).map_or("", |(_, name)| name)
    }
    if let Expr::Field(Some(reference), field) = value
        && matches!(&*field.name, "_value" | "value")
        && let Expr::Field(Some(span), pointer) = &mut **reference
        && matches!(&*pointer.name, "_pointer" | "_reference")
        && matches!(class(code, &pointer.owner), "Span`1" | "ReadOnlySpan`1")
        && let [of] = pointer.owner.arguments()
    {
        let of = of.clone();
        let marshal = missing("mscorlib", "System.Runtime.InteropServices", "MemoryMarshal");
        let place = Type::Reference(Arc::new(of.clone()));
        let first = method(marshal, "GetReference", vec![pointer.owner.clone()], place.clone(), true);
        let mut first = Expr::AddressOf(Box::new(Expr::Call(None, first, vec![take(span)])));
        let utility = |name: &str, parameter: Type, result: Type, arguments: Vec<Type>| {
            let owner = missing("UnityEngine.CoreModule", "Unity.Collections.LowLevel.Unsafe", "UnsafeUtility");
            let found = (*method(owner, name, vec![parameter], result, true)).clone();
            Arc::new(MethodRef { arguments, is_inferred: false, ..found })
        };
        let (mut of, mut place) = (of, place);
        if matches!(of, Type::TypeParameter(_) | Type::MethodParameter(_)) {
            // The other method only takes structures.
            let byte = Type::Primitive(Primitive::U8);
            let result = Type::Reference(Arc::new(byte.clone()));
            let call = Expr::Call(None, utility("As", place, result.clone(), vec![of, byte.clone()]), vec![first]);
            (first, of, place) = (Expr::AddressOf(Box::new(call)), byte, result);
        }
        let address = utility("AddressOf", place, Type::Pointer(Arc::new(Type::VOID)), vec![of]);
        *value = Expr::Cast(Type::Primitive(Primitive::I64), Box::new(Expr::Call(None, address, vec![first])));
        return;
    }
    // The editor checks this memory, so the constructor has another parameter there.
    if let Expr::New(method, arguments, members) = value
        && native_array(code, &method.owner) == Some(NativeArray::ReadOnly)
        && arguments.len() == 2
        && members.is_empty()
        && let [of] = method.owner.arguments()
    {
        let read_only = method.owner.clone();
        let Some(id) = code.definition(&read_only).and_then(|id| code.get(id).declaring) else { return };
        let array = Type::Generic(Arc::new((Type::Class(id), vec![of.clone()])));
        let allocator = missing("UnityEngine.CoreModule", "Unity.Collections", "Allocator");
        let owner = missing("UnityEngine.CoreModule", "Unity.Collections.LowLevel.Unsafe", "NativeArrayUnsafeUtility");
        let parameters = vec![Type::Pointer(Arc::new(Type::VOID)), INT, allocator.clone()];
        let convert = (*self::method(owner, "ConvertExistingDataToNativeArray", parameters, array.clone(), true)).clone();
        let convert = MethodRef { arguments: vec![of.clone()], is_inferred: false, ..convert };
        let mut arguments = std::mem::take(arguments);
        let none = FieldRef { owner: allocator.clone(), name: "None".into(), id: None, field_type: allocator, is_static: true };
        arguments.push(Expr::Field(None, Arc::new(none)));
        let new = Expr::Call(None, Arc::new(convert), arguments);
        *value = Expr::Call(Some(Box::new(new)), self::method(array, "AsReadOnly", Vec::new(), read_only, false), Vec::new());
        return;
    }
    if let Expr::Field(None, field) = value
        && class(code, &field.owner) == "EmptyEnumerable`1"
        && let [of] = field.owner.arguments()
    {
        let result = field.field_type.clone();
        let mut empty = (*method(missing("System.Core", "System.Linq", "Enumerable"), "Empty", Vec::new(), result, true)).clone();
        (empty.arguments, empty.is_inferred) = (vec![of.clone()], false);
        *value = Expr::Call(None, Arc::new(empty), Vec::new());
    }
}

/// Everything else which only the engine can use
pub fn hide_members(context: &mut Context, block: &mut Block) {
    restore_exceptions(context, block);
    join_nullables(context, block);
    separate_conditions(context, block);
    separate_members(context, block);
    for index in context.parameters..context.variables.len() {
        let of = visible(context, &context.variables[index].var_type);
        context.variables[index].var_type = of;
    }
    let context = &*context;
    transform_block(block, &mut |value| {
        if let Expr::Field(Some(object), field) = value
            && &*field.name == "FixedElementField"
            && is_fixed_buffer(context.code, &field.owner)
        {
            *value = Expr::Element(Box::new(take(object)), vec![Expr::int(0)]);
        }
        restore_values(context, value);
        // `buffer = new Buffer { FixedElementField = x }`
        if let Expr::Assign(None, target, new) = value
            && let Expr::New(method, _, members) = &mut **new
            && is_fixed_buffer(context.code, &method.owner)
            && let [Initializer::Member(_, first)] = members.as_mut_slice()
            && matches!(**target, Expr::Field(..))
        {
            let first = take(first);
            *value = Expr::Assign(None, Box::new(Expr::Element(Box::new(take(target)), vec![Expr::int(0)])), Box::new(first));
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
        if let Expr::Cast(of, _) | Expr::As(_, of) | Expr::Is(_, of, None) = value
            && !matches!(of, Type::Pointer(_))
        {
            *of = visible(context, of);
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

    /// <summary>A type which is not public, by its full name and assembly.</summary>
    public static Type Find(string name)
    {
        return Type.GetType(name, true);
    }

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
