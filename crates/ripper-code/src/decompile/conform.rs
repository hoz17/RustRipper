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

impl Conform<'_> {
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
        if matches!(to, Type::Reference(_)) || *to == Type::VOID || matches!(value, Expr::Receiver | Expr::Lambda(_) | Expr::Throw(_)) {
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
            // The type of the delegate is not clear from a common type.
            if code.is(to, "System", "Delegate") || code.is(to, "System", "MulticastDelegate") || *to == Type::OBJECT {
                let of = of.clone();
                cast(value, &of);
            }
            return;
        }
        let from = self.natural(value);
        if from == *to {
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
        if !is_simple(&from) || !is_simple(to) || converts(self.context, Some(value), &from, to) {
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
        let code = self.context.code;
        let (space, name) = ("Unity.Collections.LowLevel.Unsafe", "UnsafeUtility");
        let owner = match code.find(None, space, name) {
            Some(id) => Type::Class(id),
            None => Type::Missing(Arc::new(MissingType {
                assembly: "UnityEngine.CoreModule".into(),
                namespace: space.into(),
                name: name.into(),
                parent: None,
                is_value: false,
            })),
        };
        let method = MethodRef {
            owner,
            name: "As".into(),
            id: None,
            parameters: vec![Type::Reference(Arc::new(from.clone()))],
            result: Type::Reference(Arc::new(to.clone())),
            arguments: vec![from, to.clone()],
            is_static: true,
            is_inferred: false,
        };
        Expr::Call(None, Arc::new(method), vec![Expr::AddressOf(Box::new(place))])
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
        let definition = method.id.filter(|_| !method.arguments.is_empty()).map(|id| self.context.code.get(id.owner));
        let definition = definition.zip(method.id).and_then(|(owner, id)| owner.methods.get(id.index as usize));
        for (index, (argument, to)) in arguments.iter_mut().zip(&method.parameters).enumerate() {
            // The compiler finds the type arguments with the types of the values.
            let is_open = definition.and_then(|d| d.parameters.get(index)).is_some_and(|p| is_parameter(&p.parameter_type));
            match to {
                Type::Reference(inner) => self.reference(argument, inner),
                _ if is_open && is_number(to) && self.natural(argument) != *to => cast(argument, to),
                _ => self.value(argument, to),
            }
        }
    }

    fn operator(&self, op: BinaryOp, a: &mut Expr, b: &mut Expr) {
        use BinaryOp::*;
        let is_comparison = matches!(op, Equal | NotEqual | Less | LessOrEqual | Greater | GreaterOrEqual);
        if !is_comparison && !matches!(op, And | Or | Xor) {
            return;
        }
        let (first, second) = (self.natural(a), self.natural(b));
        if first == second && !is_zero(a) && !is_zero(b) {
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
        if matches!(op, Equal | NotEqual) && *a != Expr::NULL && *b != Expr::NULL {
            let is_unknown = |of: &Type| is_parameter(of) && !self.is_class_parameter(of);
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
            Expr::Assign(None, target, value) => {
                let of = self.context.type_of(target);
                match &of {
                    Type::Reference(inner) if !matches!(**value, Expr::AddressOf(_)) => self.value(value, inner),
                    _ => self.value(value, &of),
                }
            }
            Expr::Call(_, method, arguments) | Expr::Invoke(_, method, arguments) | Expr::Property(_, method, arguments) => {
                self.arguments(method, arguments);
            }
            Expr::New(method, arguments, members) => {
                self.arguments(method, arguments);
                for member in members {
                    if let Initializer::Member(name, value) = member
                        && let Some(of) = self.member_type(&method.owner, name)
                    {
                        self.value(value, &of);
                    }
                }
            }
            Expr::Cast(to, inner) if is_zero(inner) && !is_parameter(to) && !self.context.code.is_value_type(to) => {
                if !is_pointer(to) && !matches!(to, Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr) | Type::Reference(_)) {
                    **inner = Expr::NULL;
                }
            }
            Expr::Binary(op, a, b) => self.operator(*op, a, b),
            Expr::Unary(UnaryOp::Not, inner) if is_number(&self.natural(inner)) => {
                let inner = take(inner);
                *value = Expr::Binary(BinaryOp::Equal, Box::new(inner), Box::new(Expr::int(0)));
            }
            _ => {}
        }
    }

    fn block(&self, block: &mut Block, result: &Type) {
        for statement in block {
            match statement {
                Stmt::Declare(variable, Some(value)) => self.value(value, &self.context.variable_type(*variable)),
                Stmt::Return(Some(value)) => self.value(value, result),
                _ => {}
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
            match &**object {
                Expr::Property(Some(_), method, _) | Expr::Call(_, method, _) if !matches!(method.result, Type::Reference(_)) => {
                    return Some(object);
                }
                _ => current = object,
            }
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
        let Expr::Property(_, method, _) = value else { return false };
        let Some((id, name)) = method.id.zip(method.name.strip_prefix("get_")) else { return false };
        code.get(id.owner).methods.iter().any(|m| m.name.strip_prefix("set_") == Some(name))
    };
    transform_lists(block, &mut |list| {
        let mut index = 0;
        while index < list.len() {
            if let Stmt::Expr(Expr::Assign(_, target, _) | Expr::Increment(_, _, target)) = &mut list[index]
                && let Some(place) = copy(context, target)
                && (nullable(place).is_some()
                    || matches!(&*place, Expr::Property(Some(object), _, arguments) if is_pure(object) || arguments.is_empty()))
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
