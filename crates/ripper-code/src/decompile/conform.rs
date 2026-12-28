//! The last changes for the types of C#.
//!
//! Programs treat an enumeration as its number, a reference to a structure as one to its first field, and `null` as the zero
//! of everything. C# wants a conversion at each of these places.

use std::sync::Arc;

use super::rules::converts;
use super::stack::is_pure;
use super::tree::{transform_block, transform_lists};
use super::types::Context;
use crate::ast::*;
use crate::il::{definition_ref, field_definition_ref, own_type};
use crate::model::*;

fn is_parameter(of: &Type) -> bool {
    matches!(of, Type::TypeParameter(_) | Type::MethodParameter(_))
}

fn is_zero(value: &Expr) -> bool {
    matches!(value, Expr::Constant(constant) if constant.as_i64() == Some(0) && !matches!(constant, Constant::Bool(_)))
}

/// Types which hold numbers
fn is_number(of: &Type) -> bool {
    use Primitive::*;
    matches!(of, Type::Primitive(I8 | U8 | I16 | U16 | I32 | U32 | I64 | U64 | F32 | F64 | Char))
}

fn is_native(of: &Type) -> bool {
    matches!(of, Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr))
}

fn is_pointer(of: &Type) -> bool {
    matches!(of, Type::Pointer(_) | Type::FunctionPointer)
}

fn take(value: &mut Expr) -> Expr {
    std::mem::replace(value, Expr::NULL)
}

fn cast(value: &mut Expr, to: &Type) {
    // Another conversion of the same number does not need the first one.
    let old = take(value);
    *value = Expr::Cast(to.clone(), Box::new(old));
}

struct Conform<'a> {
    context: &'a Context<'a>,
    own: &'a Method,
}

/// The name of a member of `UnsafeUtility`, which every version of Unity has
fn unsafe_utility(code: &Code, name: &str, parameter: Type, result: Type, arguments: Vec<Type>) -> Arc<MethodRef> {
    let (space, class) = ("Unity.Collections.LowLevel.Unsafe", "UnsafeUtility");
    let owner = match code.find(None, space, class) {
        Some(id) => Type::Class(id),
        None => Type::Missing(Arc::new(MissingType {
            assembly: "UnityEngine.CoreModule".into(),
            namespace: space.into(),
            name: class.into(),
            parent: None,
            is_value: false,
        })),
    };
    let parameters = vec![parameter];
    Arc::new(MethodRef { owner, name: name.into(), id: None, parameters, result, arguments, is_static: true, is_inferred: false })
}

/// `UnsafeUtility.AddressOf(ref place)`
fn address(code: &Code, place: Expr, of: Type) -> Expr {
    let parameter = Type::Reference(Arc::new(of.clone()));
    let method = unsafe_utility(code, "AddressOf", parameter, Type::Pointer(Arc::new(Type::VOID)), vec![of]);
    Expr::Call(None, method, vec![Expr::AddressOf(Box::new(place))])
}

/// Whether a place is a part of the structure to which the method belongs
fn is_in_this(value: &Expr) -> bool {
    match value {
        Expr::This => true,
        Expr::Field(Some(object), _) => is_in_this(object),
        _ => false,
    }
}

/// The definitions of a type, its parents and all interfaces
fn all_definitions(code: &Code, of: &Type) -> Vec<TypeId> {
    let mut result: Vec<TypeId> = code.definition(of).into_iter().collect();
    let mut index = 0;
    while index < result.len().min(200) {
        let definition = code.get(result[index]);
        for next in definition.parent.iter().chain(&definition.interfaces).filter_map(|t| code.definition(t)) {
            if !result.contains(&next) {
                result.push(next);
            }
        }
        index += 1;
    }
    result
}

impl Conform<'_> {
    fn kind(&self, of: &Type) -> Option<Kind> {
        match of {
            Type::Pointer(_) | Type::Reference(_) | Type::FunctionPointer | Type::TypeParameter(_) | Type::MethodParameter(_) => None,
            Type::Array(_) | Type::Matrix(..) => Some(Kind::Class),
            _ => self.context.code.definition(of).map(|id| self.context.code.get(id).kind),
        }
    }

    /// Whether one type is or can be the other one, without a look at the type arguments
    fn is_related(&self, a: &Type, b: &Type) -> bool {
        let code = self.context.code;
        if matches!((a, b), (Type::Array(_) | Type::Matrix(..), Type::Array(_) | Type::Matrix(..)))
            || *a == Type::OBJECT
            || *b == Type::OBJECT
        {
            return true;
        }
        let (first, second) = (code.definition(a), code.definition(b));
        let is_in = |id: Option<TypeId>, of: &Type| id.is_none_or(|id| all_definitions(code, of).contains(&id));
        is_in(first, b) || is_in(second, a)
    }

    /// Whether a value cannot be an object of a class at all. Callers do not pass what a method does not use, so that the last
    /// value of the register seems to be the argument.
    fn is_unrelated(&self, from: &Type, to: &Type) -> bool {
        let code = self.context.code;
        if self.kind(to) != Some(Kind::Class) || code.is(to, "System", "ValueType") || code.is(to, "System", "Enum") || is_parameter(from) {
            return false;
        }
        match self.kind(from) {
            Some(Kind::Class) => !self.is_related(from, to),
            _ => code.is_value_type(from) && *to != Type::OBJECT,
        }
    }

    /// An object for a method which does not use it
    fn receiver(&self, owner: &Type) -> Expr {
        let code = self.context.code;
        let is_static = self.own.flags & method_flags::STATIC != 0;
        let own = &self.context.owner;
        let Some(id) = code.definition(own) else { return Expr::Default(owner.clone()) };
        if !is_static && code.definition(owner).is_some_and(|o| all_definitions(code, own).contains(&o)) {
            return Expr::This;
        }
        let is_possible = |f: &Field| {
            f.field_type == *owner && f.flags & field_flags::CONSTANT == 0 && (!is_static || f.flags & field_flags::STATIC != 0)
        };
        let fields: Vec<usize> = code.get(id).fields.iter().enumerate().filter(|(_, f)| is_possible(f)).map(|(i, _)| i).collect();
        if let [index] = fields[..] {
            let field = field_definition_ref(code, own.clone(), (id, index as u32));
            let target = (!field.is_static).then(|| Box::new(Expr::This));
            return Expr::Field(target, Arc::new(field));
        }
        Expr::Unknown("an object which the method does not use".into(), owner.clone(), Vec::new())
    }

    /// Whether the constraints of a type parameter say that it has the members of a type
    fn is_satisfied(&self, parameter: &Type, to: &Type) -> bool {
        let code = self.context.code;
        let Some(id) = code.definition(to) else { return true };
        let found = match parameter {
            Type::TypeParameter(index) => {
                code.definition(&self.context.owner).and_then(|id| code.get(id).generic_parameters.get(usize::from(*index)))
            }
            Type::MethodParameter(index) => self.own.generic_parameters.get(usize::from(*index)),
            _ => None,
        };
        let is_base = *to == Type::OBJECT || code.is(to, "System", "ValueType") || code.is(to, "System", "Enum");
        is_base || found.is_none_or(|p| p.constraints.iter().any(|c| is_parameter(c) || all_definitions(code, c).contains(&id)))
    }

    /// Adapts the object of a method, property or field.
    fn target(&self, target: &mut Expr, owner: &Type) {
        match &*target {
            Expr::Delegate(of, ..) => {
                let of = of.clone();
                return cast(target, &of);
            }
            Expr::Lambda(lambda) => {
                let of = lambda.delegate.clone();
                return cast(target, &of);
            }
            Expr::This | Expr::Base | Expr::Receiver | Expr::Unknown(..) | Expr::Default(_) => return,
            _ => {}
        }
        let mut inner = &*target;
        while let Expr::AddressOf(next) | Expr::Cast(_, next) = inner {
            if matches!(inner, Expr::Cast(of, _) if of != owner) {
                break;
            }
            inner = next;
        }
        let from = self.context.type_of(inner);
        let from = self.context.value_of_reference(&from).clone();
        if from == *owner {
            return;
        }
        if self.is_unrelated(&from, owner) {
            *target = self.receiver(owner);
        } else if is_parameter(&from) && self.kind(owner).is_some() && !matches!(target, Expr::Cast(..)) && !self.is_satisfied(&from, owner)
        {
            if let Expr::AddressOf(inner) = target {
                *target = take(inner);
            }
            cast(target, &Type::OBJECT);
            cast(target, owner);
        } else if let Some(number) = self.context.code.definition(owner).map(|id| own_type(self.context.code, id))
            && is_number(&number)
            && is_number(&from)
            && number != from
            && !matches!(target, Expr::Cast(..))
        {
            if let Expr::AddressOf(inner) = target {
                *target = take(inner);
            }
            cast(target, &number);
        }
    }

    /// The method of an interface which a method with a name like `System.IDisposable.Dispose` belongs to
    fn interface_method(&self, method: &MethodRef) -> Option<MethodRef> {
        let code = self.context.code;
        if method.name.starts_with(['.', '<']) || !method.name.contains('.') {
            return None;
        }
        let id = method.id?;
        let depth = |c: char, depth: &mut i32| {
            *depth += i32::from(c == '<') - i32::from(c == '>');
            *depth
        };
        let mut level = 0;
        let start = method.name.char_indices().filter(|(_, c)| depth(*c, &mut level) == 0 && *c == '.').last()?.0;
        let (interface, name) = (&method.name[..start], &method.name[start + 1..]);
        let interface = interface.split('<').next()?.rsplit('.').next()?;
        let mut open: Vec<Type> = code.get(id.owner).interfaces.iter().map(|i| i.substitute(method.owner.arguments(), &[])).collect();
        let mut index = 0;
        while index < open.len().min(100) {
            let of = open[index].clone();
            index += 1;
            let Some(owner) = code.definition(&of) else { continue };
            let definition = code.get(owner);
            if definition.name.split('`').next() == Some(interface)
                && let Some(number) =
                    definition.methods.iter().position(|m| *m.name == *name && m.parameters.len() == method.parameters.len())
            {
                return Some(definition_ref(code, of, MethodId { owner, index: number as u32 }, method.arguments.clone()));
            }
            open.extend(definition.interfaces.iter().map(|i| i.substitute(of.arguments(), &[])));
        }
        None
    }

    /// The first class which two objects have in common
    fn common_class(&self, a: &Type, b: &Type) -> Type {
        let code = self.context.code;
        let mut current = Some(a.clone());
        for _ in 0..50 {
            let Some(of) = current else { break };
            if converts(self.context, None, b, &of) {
                return of;
            }
            current = code.parent(&of);
        }
        Type::OBJECT
    }

    /// The conversion of an object to another class or a type parameter if C# needs it
    fn object(&self, value: &mut Expr, from: &Type, to: &Type) {
        if matches!(value, Expr::Unknown(..) | Expr::Default(_) | Expr::Constant(_) | Expr::Throw(_) | Expr::Receiver)
            || *to == Type::OBJECT
        {
            return;
        }
        let is_class = |of: &Type| matches!(self.kind(of), Some(Kind::Class | Kind::Interface));
        if is_parameter(from) {
            if (is_parameter(to) || self.kind(to).is_some()) && from != to && !self.is_satisfied(from, to) {
                cast(value, &Type::OBJECT);
                cast(value, to);
            }
        } else if is_parameter(to) {
            if self.kind(from).is_some() && *from != Type::OBJECT && *from != Type::VOID {
                cast(value, &Type::OBJECT);
                cast(value, to);
            }
        } else if *from != Type::OBJECT && is_class(from) && is_class(to) && !converts(self.context, Some(value), from, to) {
            let code = self.context.code;
            let (Some(first), Some(second)) = (code.definition(from), code.definition(to)) else { return };
            // Interfaces with other type arguments can be converted without this.
            if all_definitions(code, from).contains(&second) {
                return;
            }
            let is_interface = self.kind(from) == Some(Kind::Interface) || self.kind(to) == Some(Kind::Interface);
            if is_interface || all_definitions(code, to).contains(&first) {
                cast(value, to);
            }
        }
    }

    fn is_enum(&self, of: &Type) -> bool {
        self.context.code.enum_type(of).is_some() && !matches!(of, Type::Primitive(_))
    }

    /// Whether a type parameter can only be a class
    fn is_class_parameter(&self, of: &Type) -> bool {
        let code = self.context.code;
        let parameter = match of {
            Type::TypeParameter(index) => {
                code.definition(&self.context.owner).and_then(|id| code.get(id).generic_parameters.get(usize::from(*index)))
            }
            Type::MethodParameter(index) => self.own.generic_parameters.get(usize::from(*index)),
            _ => None,
        };
        let is_class = |of: &Type| code.definition(of).is_some_and(|id| code.get(id).kind == Kind::Class) && *of != Type::OBJECT;
        parameter.is_some_and(|p| p.flags & generic_flags::CLASS != 0 || p.constraints.iter().any(is_class))
    }

    fn is_iterator(&self) -> bool {
        let name = self.context.code.name_of(&self.own.return_type).map_or("", |(_, name)| name);
        matches!(name, "IEnumerator" | "IEnumerable" | "IEnumerator`1" | "IEnumerable`1" | "IAsyncEnumerable`1" | "IAsyncEnumerator`1")
    }

    /// The type of a value as C# sees it
    fn natural(&self, value: &Expr) -> Type {
        use Primitive::*;
        let small = |of: Type| match of {
            Type::Primitive(I8 | U8 | I16 | U16 | Char) => Type::Primitive(I32),
            other => other,
        };
        match value {
            Expr::Binary(BinaryOp::Coalesce, ..) => self.context.type_of(value),
            Expr::Constant(Constant::I8(_) | Constant::U8(_) | Constant::I16(_) | Constant::U16(_)) => Type::Primitive(I32),
            Expr::Binary(..) | Expr::Unary(UnaryOp::Negate | UnaryOp::Complement, _) => small(self.context.type_of(value)),
            _ => match self.context.type_of(value) {
                Type::Reference(inner) => (*inner).clone(),
                other => other,
            },
        }
    }

    /// Adds a conversion if C# does not convert a value itself.
    fn value(&self, value: &mut Expr, to: &Type) {
        let code = self.context.code;
        if matches!(to, Type::Reference(_)) || *to == Type::VOID || matches!(value, Expr::Receiver | Expr::Throw(_)) {
            return;
        }
        let is_delegate = || code.is(to, "System", "Delegate") || code.is(to, "System", "MulticastDelegate") || *to == Type::OBJECT;
        if let Expr::Lambda(lambda) = value {
            if is_delegate() {
                let of = lambda.delegate.clone();
                cast(value, &of);
            }
            return;
        }
        if *value == Expr::NULL {
            let is_nullable = code.is(to, "System", "Nullable`1");
            if is_parameter(to) || code.is_value_type(to) && !is_nullable && !is_pointer(to) {
                *value = Expr::Default(to.clone());
            }
            return;
        }
        if let Expr::Delegate(of, ..) = value {
            if is_number(to) {
                *value = Expr::Unknown("a value which is not known".into(), to.clone(), Vec::new());
                return;
            }
            // The type of the delegate is not clear from a common type.
            if is_delegate() {
                let of = of.clone();
                cast(value, &of);
            }
            return;
        }
        // The method belongs to an object, which can only have a fixed address in a `fixed` statement.
        if let (Expr::AddressOf(inner), Type::Pointer(_)) = (&*value, to)
            && **inner == Expr::This
        {
            *value = Expr::Cast(to.clone(), Box::new(address(code, Expr::This, self.context.owner.clone())));
            return;
        }
        let from = self.natural(value);
        if from == *to && !matches!(value, Expr::Conditional(..)) {
            return;
        }
        if let Expr::Conditional(_, a, b) = value
            && (is_number(to) || self.is_enum(to) || is_pointer(to) || is_parameter(to))
        {
            self.value(a, to);
            self.value(b, to);
            return;
        }
        // Numbers in the code have the type which they need if they fit.
        if let (Expr::Constant(constant), Type::Primitive(p)) = (&*value, to)
            && !matches!(constant, Constant::Bool(_) | Constant::Char(_) | Constant::String(_))
            && let Some(number) = constant.as_i64()
        {
            let fits = match p {
                Primitive::I8 => i8::try_from(number).is_ok(),
                Primitive::U8 => u8::try_from(number).is_ok(),
                Primitive::I16 => i16::try_from(number).is_ok(),
                Primitive::U16 => u16::try_from(number).is_ok(),
                Primitive::I32 => i32::try_from(number).is_ok(),
                Primitive::U32 => u32::try_from(number).is_ok(),
                _ => false,
            };
            if fits && !matches!(constant, Constant::I64(_) | Constant::U64(_) | Constant::U32(_)) {
                return;
            }
        }
        if let Expr::Binary(BinaryOp::Coalesce, a, b) = value
            && *to != Type::OBJECT
            && self.context.is_reference_type(to)
        {
            if self.context.type_of(a) == Type::OBJECT || self.context.type_of(b) == Type::OBJECT {
                cast(value, to);
            }
            return;
        }
        let is_simple = |of: &Type| is_number(of) || self.is_enum(of) || is_native(of) || is_pointer(of);
        if is_zero(value) {
            if is_pointer(to) {
                *value = Expr::NULL;
            } else if is_parameter(to) {
                *value = Expr::Default(to.clone());
            } else if is_native(to) {
                cast(value, to);
            }
            return;
        }
        if is_parameter(to) && (from == Type::OBJECT || is_simple(&from)) {
            if from != Type::OBJECT {
                cast(value, &Type::OBJECT);
            }
            cast(value, to);
            return;
        }
        if from == Type::OBJECT && is_simple(to) && !matches!(value, Expr::Unknown(..) | Expr::Element(..) | Expr::Receiver) {
            cast(value, to);
            return;
        }
        if !is_simple(&from) || !is_simple(to) {
            return self.object(value, &from, to);
        }
        if converts(self.context, Some(value), &from, to) {
            return;
        }
        // Everything becomes a `void*` without a conversion.
        if is_pointer(&from) && matches!(to, Type::Pointer(inner) if **inner == Type::VOID) {
            return;
        }
        cast(value, to);
    }

    /// Finds the field at the start of a structure which has a type.
    fn first_field(&self, mut place: Expr, of: &Type) -> Option<Expr> {
        let code = self.context.code;
        for _ in 0..6 {
            let current = self.context.type_of(&place);
            let current = self.context.value_of_reference(&current).clone();
            if current == *of {
                return Some(place);
            }
            let id = code.definition(&current).filter(|_| !matches!(current, Type::Primitive(_)))?;
            let index = code.get(id).fields.iter().position(|f| f.flags & (field_flags::STATIC | field_flags::CONSTANT) == 0)?;
            let field = field_definition_ref(code, current, (id, index as u32));
            place = Expr::Field(Some(Box::new(place)), Arc::new(field));
        }
        None
    }

    /// A reference to a value as one to another type: `ref UnsafeUtility.As<A, B>(ref value)`
    fn reinterpret(&self, place: Expr, from: Type, to: &Type) -> Expr {
        let (parameter, result) = (Type::Reference(Arc::new(from.clone())), Type::Reference(Arc::new(to.clone())));
        let method = unsafe_utility(self.context.code, "As", parameter, result, vec![from, to.clone()]);
        Expr::Call(None, method, vec![Expr::AddressOf(Box::new(place))])
    }

    /// The argument for a parameter with `ref`, `in` or `out`
    fn reference(&self, value: &mut Expr, to: &Type) {
        let place = match &mut *value {
            Expr::AddressOf(inner) => take(inner),
            Expr::Cast(Type::Reference(_), inner) => match &mut **inner {
                Expr::AddressOf(inner) => take(inner),
                other => take(other),
            },
            Expr::Cast(..) | Expr::Unknown(..) => return,
            other => take(other),
        };
        let from = self.context.type_of(&place);
        if let Type::Pointer(target) = &from
            && from != *to
            && !matches!(to, Type::Pointer(_))
        {
            let place = Expr::Dereference(Box::new(place), (**target).clone());
            *value = Expr::AddressOf(Box::new(place));
            return;
        }
        let from = match from {
            Type::Reference(inner) => (*inner).clone(),
            other => other,
        };
        if from == *to || !is_place(&place) || from == Type::OBJECT || from.definition() == to.definition() && from.has_parameters() {
            *value = Expr::AddressOf(Box::new(place));
            return;
        }
        let is_class = |of: &Type| !is_parameter(of) && !is_pointer(of) && !self.context.code.is_value_type(of);
        if is_class(&from) && is_class(to) {
            *value = Expr::AddressOf(Box::new(place));
            return;
        }
        *value = match self.first_field(place.clone(), to) {
            Some(field) => Expr::AddressOf(Box::new(field)),
            None if place == Expr::This || is_class(&from) => Expr::AddressOf(Box::new(place)),
            None => Expr::AddressOf(Box::new(self.reinterpret(place, from, to))),
        };
    }

    fn arguments(&self, method: &MethodRef, arguments: &mut [Expr]) {
        let definition = method.id.and_then(|id| self.context.code.get(id.owner).methods.get(id.index as usize));
        // Without the arguments of the method its parameters still have the type parameters of the method.
        let has_open = method.arguments.is_empty() && definition.is_some_and(|d| !d.generic_parameters.is_empty());
        let definition = definition.filter(|_| !method.arguments.is_empty());
        for (index, (argument, to)) in arguments.iter_mut().zip(&method.parameters).enumerate() {
            // The compiler finds the type arguments with the types of the values.
            let is_open = definition.and_then(|d| d.parameters.get(index)).is_some_and(|p| is_parameter(&p.parameter_type));
            match to {
                Type::Reference(inner) => self.reference(argument, inner),
                Type::MethodParameter(_) if has_open => {}
                _ if is_open && is_number(to) && self.natural(argument) != *to => cast(argument, to),
                _ if self.is_unrelated(&self.natural(argument), to) && self.kind(&self.natural(argument)) == Some(Kind::Class) => {
                    *argument = Expr::Unknown("an argument which the method does not use".into(), to.clone(), Vec::new());
                }
                _ => self.value(argument, to),
            }
        }
    }

    /// A condition as a number, if it is used as one
    fn whole(&self, value: &mut Expr, other: &Expr) {
        let is_condition = |v: &Expr| self.context.type_of(v) == Type::Primitive(Primitive::Bool);
        if is_condition(value) && (is_condition(other) || is_number(&self.natural(other))) {
            *value = Expr::Conditional(Box::new(take(value)), Box::new(Expr::int(1)), Box::new(Expr::int(0)));
        }
    }

    /// The value of `target op= value`
    fn change(&self, op: BinaryOp, target: &Expr, value: &mut Expr) {
        let of = self.context.type_of(target);
        let of = self.context.value_of_reference(&of).clone();
        if matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight) {
            return self.whole(value, target);
        }
        let Some(primitive) = self.context.code.enum_type(&of).or(if let Type::Primitive(p) = of { Some(p) } else { None }) else { return };
        let (bits, is_signed) = match primitive {
            Primitive::U8 => (8, false),
            Primitive::U16 => (16, false),
            Primitive::U32 => (32, false),
            Primitive::I8 => (8, true),
            Primitive::I16 => (16, true),
            Primitive::I32 => (32, true),
            _ => return,
        };
        if let Expr::Constant(constant) = &*value
            && matches!(op, BinaryOp::And | BinaryOp::Or | BinaryOp::Xor)
            && let Some(number) = constant.as_i64().filter(|n| *n < 0 && !is_signed)
        {
            let number = number & ((1i64 << bits) - 1);
            *value = match self.is_enum(&of) {
                true => Expr::Enum(of, number),
                false => i32::try_from(number).map_or(Expr::Constant(Constant::U32(number as u32)), Expr::int),
            };
            return;
        }
        let is_step = self.is_enum(&of) && matches!(op, BinaryOp::Add | BinaryOp::Subtract);
        if !is_step && !matches!(self.natural(value), Type::Primitive(Primitive::F32 | Primitive::F64)) {
            self.value(value, &of);
        }
    }

    fn operator(&self, op: BinaryOp, a: &mut Expr, b: &mut Expr) {
        use BinaryOp::*;
        let long = Type::Primitive(Primitive::I64);
        let is_address = |of: &Type| is_pointer(of) || is_native(of);
        if matches!(op, And | Or | Xor) {
            // Only numbers have bits.
            for side in [&mut *a, &mut *b] {
                if is_address(&self.context.type_of(side)) {
                    cast(side, &long);
                }
            }
        }
        if matches!(op, Equal | NotEqual | Less | LessOrEqual | Greater | GreaterOrEqual) {
            let (first, second) = (self.context.type_of(a), self.context.type_of(b));
            if *a == Expr::NULL && is_number(&second) {
                *a = Expr::int(0);
            } else if *b == Expr::NULL && is_number(&first) {
                *b = Expr::int(0);
            } else if is_pointer(&first) && is_number(&second) && !is_zero(b) {
                cast(a, &long);
            } else if is_pointer(&second) && is_number(&first) && !is_zero(a) {
                cast(b, &long);
            }
        }
        let is_comparison = matches!(op, Equal | NotEqual | Less | LessOrEqual | Greater | GreaterOrEqual);
        if matches!(op, Add | Subtract | Multiply | ShiftLeft | ShiftRight) {
            self.whole(a, b);
            self.whole(b, a);
        }
        if matches!(op, Add | Subtract) {
            // Pointers only have offsets which are numbers.
            let (first, second) = (self.context.type_of(a), self.context.type_of(b));
            if is_pointer(&first) && is_native(&second) {
                cast(b, &Type::Primitive(Primitive::I64));
            } else if is_native(&first) && is_pointer(&second) {
                cast(a, &Type::Primitive(Primitive::I64));
            }
        }
        if !is_comparison && !matches!(op, And | Or | Xor) {
            return;
        }
        let (first, second) = (self.natural(a), self.natural(b));
        let is_equality = matches!(op, Equal | NotEqual) && *a != Expr::NULL && *b != Expr::NULL;
        let is_unknown = |of: &Type| is_parameter(of) && !self.is_class_parameter(of);
        if first == second && !is_zero(a) && !is_zero(b) && !(is_equality && is_unknown(&first)) {
            return;
        }
        let sides = [(&mut *a, &first, &second), (&mut *b, &second, &first)];
        for (value, own, to) in sides {
            if self.is_enum(to) && is_number(own) {
                match value.as_int() {
                    Some(0) => {}
                    Some(number) => *value = Expr::Enum(to.clone(), number),
                    None => cast(value, to),
                }
                return;
            }
            if is_native(to) && is_number(own) && is_comparison {
                cast(value, to);
                return;
            }
            if is_pointer(to) && is_comparison && is_zero(value) {
                *value = Expr::NULL;
                return;
            }
        }
        // `==` does not know whether these are objects.
        if is_equality {
            let is_mixed = is_parameter(&first) && is_parameter(&second) && first != second;
            if is_unknown(&first) || is_unknown(&second) || is_mixed {
                cast(a, &Type::OBJECT);
                cast(b, &Type::OBJECT);
                return;
            }
        }
        if self.is_enum(&first) && self.is_enum(&second) {
            cast(b, &first);
        }
        if matches!(op, Equal | NotEqual) {
            let is_plain = |of: &Type| {
                let code = self.context.code;
                code.is_value_type(of) && !code.is(of, "System", "Nullable`1") && !is_number(of) && !is_pointer(of) && !is_native(of)
            };
            if *b == Expr::NULL && is_plain(&first) {
                cast(a, &Type::OBJECT);
            } else if *a == Expr::NULL && is_plain(&second) {
                cast(b, &Type::OBJECT);
            }
        }
    }

    /// Whether two structures are compared whose type has lost its operator, because all of its uses have the code itself
    fn has_no_operator(&self, a: &Expr, b: &Expr) -> bool {
        let code = self.context.code;
        let of = self.context.type_of(a);
        let is_structure =
            self.kind(&of) == Some(Kind::Struct) && !matches!(of, Type::Primitive(_)) && !code.is(&of, "System", "Nullable`1");
        is_structure
            && self.context.type_of(b) == of
            && code.definition(&of).is_some_and(|id| !code.get(id).methods.iter().any(|m| &*m.name == "op_Equality"))
    }

    /// The type of a field or property of an object which is created
    fn member_type(&self, owner: &Type, name: &str) -> Option<Type> {
        let mut current = Some(owner.clone());
        while let Some(of) = current {
            let definition = self.context.code.get(self.context.code.definition(&of)?);
            let found = definition
                .fields
                .iter()
                .find(|f| *f.name == *name)
                .map(|f| &f.field_type)
                .or_else(|| definition.properties.iter().find(|p| *p.name == *name).map(|p| &p.property_type));
            if let Some(found) = found {
                return Some(found.substitute(of.arguments(), &[]));
            }
            current = self.context.code.parent(&of);
        }
        None
    }

    fn expression(&self, value: &mut Expr) {
        match value {
            Expr::Call(Some(target), method, arguments) if &*method.name == ".ctor" && is_place(target) && **target != Expr::This => {
                self.arguments(method, arguments);
                let target = match take(target) {
                    Expr::AddressOf(inner) => inner,
                    other => Box::new(other),
                };
                *value = Expr::Assign(None, target, Box::new(Expr::New(method.clone(), std::mem::take(arguments), Vec::new())));
            }
            Expr::Assign(Some(op), target, value) => self.change(*op, target, value),
            Expr::Assign(None, target, value) => {
                let of = self.context.type_of(target);
                match &of {
                    // A pointer which the method returns with `out`
                    Type::Reference(inner)
                        if is_pointer(inner) && matches!(&**value, Expr::AddressOf(place) if is_behind_pointer(self.context, place)) =>
                    {
                        cast(value, inner);
                    }
                    Type::Reference(inner) if !matches!(**value, Expr::AddressOf(_)) => self.value(value, inner),
                    _ => self.value(value, &of),
                }
            }
            Expr::Call(target, method, arguments) | Expr::Property(target, method, arguments) => {
                if let Some(interface) = self.interface_method(method) {
                    let object = target.take().map_or(Expr::This, |t| match *t {
                        Expr::AddressOf(inner) => *inner,
                        Expr::Base => Expr::This,
                        other => other,
                    });
                    if object != Expr::Receiver {
                        *target = Some(Box::new(Expr::Cast(interface.owner.clone(), Box::new(object))));
                        *method = Arc::new(interface);
                    } else {
                        *target = Some(Box::new(object));
                    }
                }
                if let Some(target) = target {
                    self.target(target, &method.owner);
                } else if !method.is_static
                    && method.id.is_some()
                    && !method.name.starts_with(['.', '<'])
                    && !all_definitions(self.context.code, &self.context.owner).iter().any(|d| method.id.is_some_and(|id| id.owner == *d))
                {
                    *target = Some(Box::new(self.receiver(&method.owner)));
                }
                self.arguments(method, arguments);
            }
            Expr::Invoke(target, method, arguments) => {
                self.target(target, &method.owner);
                self.arguments(method, arguments);
            }
            Expr::Field(Some(target), field) => self.target(target, &field.owner),
            Expr::NullConditional(object, inner) => {
                if let Expr::Call(Some(target), method, _) = &mut **inner
                    && **target == Expr::Receiver
                    && let Some(interface) = self.interface_method(method)
                {
                    cast(object, &interface.owner);
                    *method = Arc::new(interface);
                }
            }
            Expr::Cast(Type::Primitive(Primitive::Bool), inner) if self.kind(&self.context.type_of(inner)) == Some(Kind::Interface) => {
                let object = self.context.code.find(None, "UnityEngine", "Object").map_or(Type::OBJECT, Type::Class);
                cast(inner, &object);
            }
            Expr::Lambda(lambda) if !lambda.is_async => {
                if let Some(result) = self.context.invoke_method(&lambda.delegate).map(|m| m.result) {
                    self.block(&mut Arc::make_mut(lambda).block, &result);
                }
            }
            Expr::Conditional(_, a, b) => {
                let (first, second) = (self.context.type_of(a), self.context.type_of(b));
                if **a == Expr::NULL && is_parameter(&second) {
                    **a = Expr::Default(second);
                } else if **b == Expr::NULL && is_parameter(&first) {
                    **b = Expr::Default(first);
                }
            }
            Expr::Binary(BinaryOp::Coalesce, a, b) => {
                let (first, second) = (self.context.type_of(a), self.context.type_of(b));
                let is_known = |of: &Type| self.context.is_reference_type(of) && !is_parameter(of);
                if is_known(&first)
                    && is_known(&second)
                    && !matches!(**b, Expr::Throw(_) | Expr::Constant(Constant::Null) | Expr::Lambda(_) | Expr::Delegate(..))
                    && !converts(self.context, Some(b), &second, &first)
                    && !converts(self.context, Some(a), &first, &second)
                {
                    cast(a, &self.common_class(&first, &second));
                }
            }
            Expr::Cast(to, inner) if is_parameter(to) && !is_zero(inner) => {
                let from = self.natural(inner);
                let is_fitting = is_parameter(&from) && from == *to || from == Type::OBJECT || self.is_class_parameter(to);
                if !is_fitting && !matches!(**inner, Expr::Constant(Constant::Null) | Expr::Receiver) && !is_pointer(&from) {
                    cast(inner, &Type::OBJECT);
                }
            }
            Expr::New(method, arguments, members) => {
                self.arguments(method, arguments);
                for member in members {
                    match member {
                        Initializer::Member(name, value) => {
                            if let Some(of) = self.member_type(&method.owner, name) {
                                self.value(value, &of);
                            }
                        }
                        Initializer::Element(values) if values.len() == method.owner.arguments().len() => {
                            values.iter_mut().zip(method.owner.arguments()).for_each(|(value, of)| self.value(value, of));
                        }
                        _ => {}
                    }
                }
            }
            Expr::Cast(to, inner) if is_zero(inner) && !is_parameter(to) && !self.context.code.is_value_type(to) => {
                if !is_pointer(to) && !matches!(to, Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr) | Type::Reference(_)) {
                    **inner = Expr::NULL;
                }
            }
            Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), a, b) if self.has_no_operator(a, b) => {
                let owner = self.context.type_of(a);
                let result = Type::Primitive(Primitive::Bool);
                let (name, parameters, arguments) = ("Equals".into(), vec![Type::OBJECT], Vec::new());
                let method = MethodRef { owner, name, id: None, parameters, result, arguments, is_static: false, is_inferred: false };
                let equals = Expr::Call(Some(Box::new(take(a))), Arc::new(method), vec![take(b)]);
                *value = if *op == BinaryOp::Equal { equals } else { Expr::Unary(UnaryOp::Not, Box::new(equals)) };
            }
            Expr::Binary(op, a, b) => self.operator(*op, a, b),
            Expr::Unary(UnaryOp::Not, inner) if is_number(&self.natural(inner)) => {
                let inner = take(inner);
                *value = Expr::Binary(BinaryOp::Equal, Box::new(inner), Box::new(Expr::int(0)));
            }
            _ => {}
        }
    }

    /// A reference which a method returns. One to a part of a structure is only possible without the rules of C#.
    fn returned(&self, value: &mut Expr, of: &Type) {
        let Expr::AddressOf(place) = value else { return };
        let is_in_structure = is_in_this(place) && self.context.code.is_value_type(&self.context.owner);
        if !is_in_structure {
            if self.context.type_of(place) != *of {
                self.reference(value, of);
            }
            return;
        }
        let place = take(place);
        let from = self.context.type_of(&place);
        let code = self.context.code;
        let (parameter, result) = (Type::Pointer(Arc::new(Type::VOID)), Type::Reference(Arc::new(of.clone())));
        let method = unsafe_utility(code, "AsRef", parameter, result, vec![of.clone()]);
        *value = Expr::AddressOf(Box::new(Expr::Call(None, method, vec![address(code, place, from)])));
    }

    fn block(&self, block: &mut Block, result: &Type) {
        for statement in block {
            match statement {
                Stmt::Declare(variable, Some(value)) => self.value(value, &self.context.variable_type(*variable)),
                Stmt::Return(Some(value)) => match result {
                    Type::Reference(inner) => self.returned(value, inner),
                    _ => self.value(value, result),
                },
                Stmt::Return(None) if *result != Type::VOID && !matches!(result, Type::Reference(_)) && !self.is_iterator() => {
                    *statement = Stmt::Return(Some(Expr::Default(result.clone())));
                }
                _ => {}
            }
            if let Stmt::Try(_, catches, _) = statement {
                for exception in catches.iter_mut().filter_map(|c| c.exception.as_mut()).filter(|e| **e == Type::OBJECT) {
                    *exception = self.context.system_type("Exception");
                }
            }
            if let Stmt::LocalFunction(function) = statement
                && !function.is_async
            {
                let function = Arc::make_mut(function);
                self.block(&mut function.block, &function.result);
            }
            statement.blocks_mut(&mut |inner| self.block(inner, result));
        }
    }
}

/// Code which several generic types share only knows `object`. This is not a type which every parameter can have.
fn restore_type_arguments(context: &Context, own: &Method, block: &mut Block) {
    let code = context.code;
    let own_types = code.definition(&context.owner).map_or(&[][..], |id| &code.get(id).generic_parameters);
    let find = |parameters: &[GenericParameter], arguments: &[Type]| -> Option<Vec<Type>> {
        let mut result = arguments.to_vec();
        for (argument, parameter) in result.iter_mut().zip(parameters) {
            let Some(wanted) = parameter.constraints.first().filter(|c| *argument == Type::OBJECT && **c != Type::OBJECT) else { continue };
            // The type parameter with the same constraint is what the source code has here.
            let is_same = |p: &GenericParameter| p.constraints.first() == Some(wanted);
            *argument = match (own.generic_parameters.iter().position(is_same), own_types.iter().position(is_same)) {
                (Some(index), _) => Type::MethodParameter(index as u16),
                (None, Some(index)) => Type::TypeParameter(index as u16),
                (None, None) => wanted.substitute(&[], &[]),
            };
        }
        (result != arguments).then_some(result)
    };
    let find_type = |of: &Type| -> Option<Type> {
        let Type::Generic(generic) = of else { return None };
        let parameters = &code.get(code.definition(&generic.0)?).generic_parameters;
        Some(Type::Generic(Arc::new((generic.0.clone(), find(parameters, &generic.1)?))))
    };
    transform_block(block, &mut |value| {
        let (Expr::Call(_, method, _) | Expr::Property(_, method, _) | Expr::New(method, ..)) = value else { return };
        let Some(id) = method.id else { return };
        let owner = find_type(&method.owner);
        let arguments = find(&code.get(id.owner).methods[id.index as usize].generic_parameters, &method.arguments);
        if owner.is_some() || arguments.is_some() {
            let owner = owner.unwrap_or_else(|| method.owner.clone());
            let arguments = arguments.unwrap_or_else(|| method.arguments.clone());
            let is_inferred = method.is_inferred;
            *method = Arc::new(MethodRef { is_inferred, ..definition_ref(code, owner, id, arguments) });
        }
    });
}

/// Whether a place never moves, because a pointer leads to it
fn is_behind_pointer(context: &Context, place: &Expr) -> bool {
    match place {
        Expr::Dereference(..) => true,
        Expr::Element(target, _) => is_pointer(context.value_of_reference(&context.type_of(target))),
        Expr::Field(Some(object), field) => context.code.is_value_type(&field.owner) && is_behind_pointer(context, object),
        _ => false,
    }
}

/// Whether C# can refer to a value
fn is_place(value: &Expr) -> bool {
    match value {
        Expr::This | Expr::Variable(_) | Expr::Dereference(..) | Expr::Element(..) => true,
        Expr::Field(..) => true,
        Expr::Call(_, method, _) | Expr::Property(_, method, _) => matches!(method.result, Type::Reference(_)),
        _ => false,
    }
}

/// `new T[1][0]`, for references to places which are not known. The code cannot use it by accident, as the comment is the size.
pub fn unknown_place(reason: &str, of: &Type) -> Expr {
    let size = Expr::Unknown(reason.into(), Type::Primitive(Primitive::I32), Vec::new());
    let array = Expr::NewArray(of.clone(), vec![size], None);
    Expr::AddressOf(Box::new(Expr::Element(Box::new(array), vec![Expr::int(0)])))
}

/// Adapts the finished code of a method. The result is that of the method.
pub fn conform(context: &Context, block: &mut Block, result: &Type, own: &Method) {
    restore_type_arguments(context, own, block);
    let conform = Conform { context, own };
    transform_block(block, &mut |value| {
        if let Expr::Unknown(reason, Type::Reference(of), _) = value {
            *value = unknown_place(&reason.clone(), &of.clone());
            return;
        }
        if let Expr::Default(Type::Reference(of)) = value {
            *value = unknown_place("a reference which is not known", &of.clone());
            return;
        }
        if let Expr::AddressOf(inner) = value
            && let Expr::AddressOf(_) = **inner
        {
            *value = take(inner);
            return;
        }
        conform.expression(value);
    });
    conform.block(block, result);
    // C# calls the finalizer of the parent on its own.
    transform_lists(block, &mut |list| {
        list.retain(
            |s| !matches!(s, Stmt::Expr(Expr::Call(Some(_), method, arguments)) if &*method.name == "Finalize" && arguments.is_empty()),
        );
    });
}

/// Burst puts its own class between a method and its callers. The method itself is what the source code calls.
pub fn call_managed(context: &Context, block: &mut Block) {
    let code = context.code;
    let find = |method: &MethodRef| {
        let class = code.get(code.definition(&method.owner)?);
        let name = class.name.strip_suffix("$BurstDirectCall").filter(|_| &*method.name == "Invoke")?;
        let (name, _) = name.rsplit_once('_')?;
        let owner = class.declaring?;
        let index = code.get(owner).methods.iter().position(|m| *m.name == *name && m.parameters.len() == method.parameters.len())?;
        Some(definition_ref(code, own_type(code, owner), MethodId { owner, index: index as u32 }, Vec::new()))
    };
    transform_block(block, &mut |value| {
        if let Expr::Call(None, method, _) = value
            && let Some(managed) = find(method)
        {
            *method = Arc::new(managed);
        }
    });
}

/// The value of a property which returns a structure is a copy. `a.b.c = d` is only possible with a variable for `a.b`.
pub fn separate_copies(context: &mut Context, block: &mut Block) {
    /// The fields of properties are written as the properties.
    fn is_property(context: &Context, value: &Expr) -> bool {
        match value {
            Expr::Property(_, method, _) | Expr::Call(_, method, _) => !matches!(method.result, Type::Reference(_)),
            Expr::Field(_, field) => {
                let name = field.id.and_then(|(owner, index)| context.code.get(owner).fields.get(index as usize)).map(|f| &f.name);
                name.unwrap_or(&field.name).starts_with('<')
            }
            _ => false,
        }
    }
    fn copy<'a>(context: &Context, target: &'a mut Expr) -> Option<&'a mut Expr> {
        let mut current = target;
        loop {
            let owner = match &*current {
                Expr::Field(Some(_), field) => &field.owner,
                Expr::Property(Some(_), method, _) => &method.owner,
                _ => return None,
            };
            if !context.code.is_value_type(owner) {
                return None;
            }
            let (Expr::Field(Some(object), _) | Expr::Property(Some(object), ..)) = current else { return None };
            if is_property(context, object) {
                return Some(object);
            }
            current = object;
        }
    }
    /// The variable whose value `variable.GetValueOrDefault()` returns
    fn nullable(value: &Expr) -> Option<&Expr> {
        let (Expr::Call(Some(object), method, _) | Expr::Property(Some(object), method, _)) = value else { return None };
        matches!(&*method.name, "GetValueOrDefault" | "get_Value").then_some(match &**object {
            Expr::AddressOf(inner) => inner,
            other => other,
        })
    }
    let code = context.code;
    let has_setter = |value: &Expr| {
        let method = match value {
            Expr::Property(_, method, _) => method,
            Expr::Field(..) => return true,
            _ => return false,
        };
        if method.id.is_none() {
            let class = code.name_of(&method.owner).map_or("", |(_, name)| name);
            return matches!(class, "Bounds" | "Ray" | "GlyphPairAdjustmentRecord" | "RenderTextureDescriptor");
        }
        let Some((id, name)) = method.id.zip(method.name.strip_prefix("get_")) else { return false };
        code.get(id.owner).methods.iter().any(|m| m.name.strip_prefix("set_") == Some(name))
    };
    transform_lists(block, &mut |list| {
        let mut index = 0;
        while index < list.len() {
            let place = match &mut list[index] {
                Stmt::Expr(Expr::Assign(_, target, _) | Expr::Increment(_, _, target)) => copy(context, target),
                // `HiddenMember.Set(ref place, …)`
                Stmt::Expr(Expr::Call(None, method, arguments)) if &*method.name == "Set" && method.id.is_none() => {
                    match arguments.first_mut() {
                        Some(Expr::AddressOf(inner)) if is_property(context, inner) => Some(&mut **inner),
                        Some(Expr::AddressOf(inner)) => copy(context, inner),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(place) = place
                && (nullable(place).is_some()
                    || matches!(&*place, Expr::Property(Some(object), _, arguments) if is_pure(object) || arguments.is_empty())
                    || matches!(&*place, Expr::Field(..) | Expr::Call(..)))
            {
                let variable = context.add_variable(context.type_of(place));
                let old = std::mem::replace(place, Expr::Variable(variable));
                if let Some(place) = nullable(&old).or(has_setter(&old).then_some(&old)) {
                    let back = Expr::Assign(None, Box::new(place.clone()), Box::new(Expr::Variable(variable)));
                    list.insert(index + 1, Stmt::Expr(back));
                }
                let first = Expr::Assign(None, Box::new(Expr::Variable(variable)), Box::new(old));
                list.insert(index, Stmt::Expr(first));
                index += 1;
            }
            index += 1;
        }
    });
}
