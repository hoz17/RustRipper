//! Finds out the types of expressions and adds the conversions which C# needs.

use std::sync::Arc;

use crate::ast::*;
use crate::model::*;

/// What has to be known about a method to work with its expressions
pub struct Context<'a> {
    pub code: &'a Code,
    /// The type of `this`
    pub owner: Type,
    pub variables: Vec<Variable>,
    /// How many of the first variables are parameters
    pub parameters: usize,
}

/// The kinds of numbers for conversions: the size and whether there is a sign
fn number(primitive: Primitive) -> Option<(u8, bool)> {
    Some(match primitive {
        Primitive::I8 => (1, true),
        Primitive::U8 => (1, false),
        Primitive::I16 => (2, true),
        Primitive::U16 | Primitive::Char => (2, false),
        Primitive::I32 => (4, true),
        Primitive::U32 => (4, false),
        Primitive::I64 => (8, true),
        Primitive::U64 => (8, false),
        _ => return None,
    })
}

pub fn size_of(primitive: Primitive) -> Option<u8> {
    match primitive {
        Primitive::Bool => Some(1),
        Primitive::F32 => Some(4),
        Primitive::F64 => Some(8),
        other => number(other).map(|n| n.0),
    }
}

pub fn is_float(of: &Type) -> bool {
    matches!(of, Type::Primitive(Primitive::F32 | Primitive::F64))
}

pub fn is_bool(of: &Type) -> bool {
    *of == Type::Primitive(Primitive::Bool)
}

pub fn is_comparison(op: BinaryOp) -> bool {
    use BinaryOp::*;
    matches!(op, Less | LessOrEqual | Greater | GreaterOrEqual | Equal | NotEqual)
}

fn opposite(op: BinaryOp) -> Option<BinaryOp> {
    use BinaryOp::*;
    Some(match op {
        Less => GreaterOrEqual,
        LessOrEqual => Greater,
        Greater => LessOrEqual,
        GreaterOrEqual => Less,
        Equal => NotEqual,
        NotEqual => Equal,
        _ => return None,
    })
}

/// A number as a constant of another type. Numbers which do not fit are cut like the virtual machine does it.
pub fn convert_constant(constant: &Constant, to: Primitive) -> Option<Constant> {
    let whole = match constant {
        Constant::F32(value) => {
            return match to {
                Primitive::F64 => Some(Constant::F64((*value).into())),
                Primitive::F32 => Some(constant.clone()),
                _ => None,
            };
        }
        Constant::F64(value) => {
            return match to {
                Primitive::F32 => Some(Constant::F32(*value as f32)),
                Primitive::F64 => Some(constant.clone()),
                _ => None,
            };
        }
        _ => constant.as_i64()?,
    };
    Some(match to {
        Primitive::Bool if matches!(whole, 0 | 1) => Constant::Bool(whole != 0),
        Primitive::Char => Constant::Char(whole as u16),
        Primitive::I8 => Constant::I8(whole as i8),
        Primitive::U8 => Constant::U8(whole as u8),
        Primitive::I16 => Constant::I16(whole as i16),
        Primitive::U16 => Constant::U16(whole as u16),
        Primitive::I32 => Constant::I32(whole as i32),
        Primitive::U32 => Constant::U32(whole as u32),
        Primitive::I64 => Constant::I64(whole),
        Primitive::U64 => Constant::U64(whole as u64),
        Primitive::F32 => Constant::F32(whole as f32),
        Primitive::F64 => Constant::F64(whole as f64),
        _ => return None,
    })
}

/// The condition which is true if another one is false
pub fn negate(value: Expr) -> Expr {
    match value {
        Expr::Constant(Constant::Bool(value)) => Expr::bool(!value),
        Expr::Unary(UnaryOp::Not, inner) => *inner,
        Expr::Binary(op @ (BinaryOp::Equal | BinaryOp::NotEqual), a, b) => {
            Expr::Binary(if op == BinaryOp::Equal { BinaryOp::NotEqual } else { BinaryOp::Equal }, a, b)
        }
        Expr::Binary(op @ (BinaryOp::AndAlso | BinaryOp::OrElse), a, b) => {
            let other = if op == BinaryOp::AndAlso { BinaryOp::OrElse } else { BinaryOp::AndAlso };
            Expr::Binary(other, Box::new(negate(*a)), Box::new(negate(*b)))
        }
        other => Expr::Unary(UnaryOp::Not, Box::new(other)),
    }
}

/// The lowest bit of a number which was calculated from conditions, as a condition itself.
///
/// Compilers calculate `a || !b` as `a | ~b` if only the lowest bit is used afterwards.
pub fn lowest_bit(value: &Expr, is_condition: &dyn Fn(&Expr) -> bool) -> Option<Expr> {
    if is_condition(value) {
        return Some(value.clone());
    }
    match value {
        Expr::Conditional(condition, yes, no) => match (yes.as_int()?, no.as_int()?) {
            (1, 0) => Some((**condition).clone()),
            (0, 1) => Some(negate((**condition).clone())),
            _ => None,
        },
        Expr::Unary(UnaryOp::Complement, inner) => lowest_bit(inner, is_condition).map(negate),
        Expr::Binary(op @ (BinaryOp::And | BinaryOp::Or), a, b) => {
            let (x, y) = (lowest_bit(a, is_condition), lowest_bit(b, is_condition));
            if x.is_none() && y.is_none() {
                return None;
            }
            let test = |number: &Expr| {
                let bit = Expr::Binary(BinaryOp::And, Box::new(number.clone()), Box::new(Expr::int(1)));
                Expr::Binary(BinaryOp::NotEqual, Box::new(bit), Box::new(Expr::int(0)))
            };
            let op = if *op == BinaryOp::And { BinaryOp::AndAlso } else { BinaryOp::OrElse };
            Some(Expr::Binary(op, Box::new(x.unwrap_or_else(|| test(a))), Box::new(y.unwrap_or_else(|| test(b)))))
        }
        _ => None,
    }
}

/// The names of the methods of operators
pub const OPERATORS: [(&str, BinaryOp); 16] = [
    ("op_Addition", BinaryOp::Add),
    ("op_Subtraction", BinaryOp::Subtract),
    ("op_Multiply", BinaryOp::Multiply),
    ("op_Division", BinaryOp::Divide),
    ("op_Modulus", BinaryOp::Remainder),
    ("op_BitwiseAnd", BinaryOp::And),
    ("op_BitwiseOr", BinaryOp::Or),
    ("op_ExclusiveOr", BinaryOp::Xor),
    ("op_LeftShift", BinaryOp::ShiftLeft),
    ("op_RightShift", BinaryOp::ShiftRight),
    ("op_Equality", BinaryOp::Equal),
    ("op_Inequality", BinaryOp::NotEqual),
    ("op_LessThan", BinaryOp::Less),
    ("op_GreaterThan", BinaryOp::Greater),
    ("op_LessThanOrEqual", BinaryOp::LessOrEqual),
    ("op_GreaterThanOrEqual", BinaryOp::GreaterOrEqual),
];

/// Enumerations are changed to numbers first.
fn is_enum_shift(context: &Context, of: &Type) -> bool {
    context.code.enum_type(of).is_some() || is_bool(of)
}

impl Context<'_> {
    pub fn is_unity_object(&self, of: &Type) -> bool {
        self.code.inherits(of, "UnityEngine", "Object")
    }

    /// The type of a structure or enumeration, without that of a reference to it
    pub fn value_of_reference<'a>(&self, of: &'a Type) -> &'a Type {
        match of {
            Type::Reference(inner) | Type::Pointer(inner) => inner,
            other => other,
        }
    }

    pub fn variable_type(&self, variable: VarId) -> Type {
        self.variables.get(variable as usize).map_or(Type::OBJECT, |v| v.var_type.clone())
    }

    pub fn type_of(&self, value: &Expr) -> Type {
        let primitive = Type::Primitive;
        match value {
            Expr::Constant(constant) => match constant {
                Constant::Null => Type::OBJECT,
                Constant::Bool(_) => primitive(Primitive::Bool),
                Constant::Char(_) => primitive(Primitive::Char),
                Constant::I8(_) => primitive(Primitive::I8),
                Constant::U8(_) => primitive(Primitive::U8),
                Constant::I16(_) => primitive(Primitive::I16),
                Constant::U16(_) => primitive(Primitive::U16),
                Constant::I32(_) => primitive(Primitive::I32),
                Constant::U32(_) => primitive(Primitive::U32),
                Constant::I64(_) => primitive(Primitive::I64),
                Constant::U64(_) => primitive(Primitive::U64),
                Constant::F32(_) => primitive(Primitive::F32),
                Constant::F64(_) => primitive(Primitive::F64),
                Constant::String(_) => Type::STRING,
            },
            Expr::Enum(of, _) | Expr::Default(of) | Expr::Cast(of, _) | Expr::As(_, of) | Expr::Dereference(_, of) => of.clone(),
            Expr::Unknown(_, of, _) | Expr::Delegate(of, ..) | Expr::Await(_, of) => of.clone(),
            Expr::This => self.owner.clone(),
            Expr::Base => self.code.parent(&self.owner).unwrap_or(Type::OBJECT),
            Expr::Variable(variable) => self.variable_type(*variable),
            Expr::Field(_, field) => field.field_type.clone(),
            Expr::Property(_, method, _) => match method.result {
                Type::VOID => method.parameters.last().cloned().unwrap_or(Type::OBJECT),
                _ => method.result.clone(),
            },
            Expr::Call(_, method, _) => method.result.clone(),
            Expr::Invoke(_, method, _) => method.result.clone(),
            Expr::New(method, ..) => method.owner.clone(),
            Expr::NewArray(element, sizes, _) => match sizes.len() {
                0 | 1 => Type::Array(Arc::new(element.clone())),
                rank => Type::Matrix(Arc::new(element.clone()), rank as u8),
            },
            Expr::Element(target, _) => match self.type_of(target) {
                Type::Array(element) | Type::Matrix(element, _) | Type::Pointer(element) => (*element).clone(),
                // A buffer with a fixed size
                Type::Class(id) => match self.code.get(id).fields.first() {
                    Some(field) if &*field.name == "FixedElementField" => field.field_type.clone(),
                    _ => Type::OBJECT,
                },
                _ => Type::OBJECT,
            },
            Expr::Length(_) | Expr::SizeOf(_) => primitive(Primitive::I32),
            Expr::Unary(UnaryOp::Not, inner) => match self.type_of(inner) {
                // Structures can have their own operator.
                of if self.code.definition(&of).is_some() => of,
                _ => primitive(Primitive::Bool),
            },
            Expr::Is(..) => primitive(Primitive::Bool),
            Expr::Unary(_, inner) => self.promoted(&self.type_of(inner)),
            Expr::Binary(op, a, b) => self.binary_type(*op, a, b),
            Expr::Assign(_, target, _) | Expr::Increment(_, _, target) => self.type_of(target),
            Expr::Conditional(_, a, b) => match **a {
                Expr::Constant(Constant::Null) | Expr::Throw(_) => self.type_of(b),
                _ => self.type_of(a),
            },
            Expr::NullConditional(_, rest) => self.type_of(rest),
            Expr::Receiver => Type::OBJECT,
            Expr::TypeOf(_) => self.system_type("Type"),
            Expr::AddressOf(inner) => match self.type_of(inner) {
                // The reference in a variable
                of @ Type::Reference(_) => of,
                of => Type::Reference(Arc::new(of)),
            },
            Expr::Lambda(lambda) => lambda.delegate.clone(),
            Expr::Tuple(_) | Expr::Throw(_) => Type::OBJECT,
            Expr::Interpolated(_) => Type::STRING,
            Expr::StackAlloc(of, _) => Type::Pointer(Arc::new(of.clone())),
        }
    }

    /// The type for values of two classes, if it is not the first one
    pub fn common_type(&self, first: &Type, second: &Type) -> Option<Type> {
        let is_object = |t: &Type| self.is_reference_type(t) && !matches!(t, Type::Primitive(_));
        if *second == Type::OBJECT && is_object(first) {
            return Some(Type::OBJECT);
        }
        if !is_object(first) || !is_object(second) || super::rules::derives(self, second, first) {
            return None;
        }
        if super::rules::derives(self, first, second) {
            return Some(second.clone());
        }
        let mut parent = self.code.parent(first);
        for _ in 0..50 {
            let of = parent?;
            if of == Type::OBJECT || self.code.is(&of, "System", "Object") {
                break;
            }
            if super::rules::derives(self, second, &of) {
                return Some(of);
            }
            parent = self.code.parent(&of);
        }
        None
    }

    pub fn system_type(&self, name: &str) -> Type {
        self.code.find(None, "System", name).map_or(Type::OBJECT, Type::Class)
    }

    pub fn is_parameter(&self, variable: VarId) -> bool {
        (variable as usize) < self.parameters
    }

    pub fn add_variable(&mut self, var_type: Type) -> VarId {
        self.variables.push(Variable { name: String::new(), var_type, is_temporary: true, reference: ReferenceKind::Ref });
        self.variables.len() as VarId - 1
    }

    /// Whether a type has its own comparison of objects
    fn overloads_equality(&self, of: &Type) -> bool {
        let mut current = self.code.definition(of);
        for _ in 0..50 {
            let Some(id) = current else { return false };
            let definition = self.code.get(id);
            if definition.methods.iter().any(|m| &*m.name == "op_Equality") {
                return true;
            }
            current = definition.parent.as_ref().and_then(|p| self.code.definition(p));
        }
        false
    }

    /// The method `Invoke` of a delegate with the types at this place
    pub fn invoke_method(&self, delegate: &Type) -> Option<MethodRef> {
        let owner = self.code.definition(delegate)?;
        let index = self.code.get(owner).methods.iter().position(|m| &*m.name == "Invoke")?;
        Some(crate::il::definition_ref(self.code, delegate.clone(), MethodId { owner, index: index as u32 }, Vec::new()))
    }

    /// Small numbers become `int` when something is calculated.
    fn promoted(&self, of: &Type) -> Type {
        match of {
            Type::Primitive(p) if number(*p).is_some_and(|(size, _)| size < 4) => Type::Primitive(Primitive::I32),
            _ => of.clone(),
        }
    }

    /// The result of an operator which is a method of a structure or class
    fn operator_result(&self, op: BinaryOp, first: &Type, second: &Type) -> Option<Type> {
        let name = OPERATORS.iter().find(|(_, o)| *o == op)?.0;
        for owner in [first, second] {
            let Some(id) = self.code.definition(owner) else { continue };
            for method in self.code.get(id).methods.iter().filter(|m| &*m.name == name && m.parameters.len() == 2) {
                let types: Vec<Type> = method.parameters.iter().map(|p| p.parameter_type.substitute(owner.arguments(), &[])).collect();
                if self.value_of_reference(&types[0]) == first && self.value_of_reference(&types[1]) == second {
                    return Some(method.return_type.substitute(owner.arguments(), &[]));
                }
            }
        }
        None
    }

    pub fn binary_type(&self, op: BinaryOp, a: &Expr, b: &Expr) -> Type {
        use BinaryOp::*;
        match op {
            _ if is_comparison(op) => return Type::Primitive(Primitive::Bool),
            AndAlso | OrElse => return Type::Primitive(Primitive::Bool),
            Coalesce => {
                return match (self.type_of(a), b) {
                    // The value of `int? ?? int` is an `int`.
                    (Type::Generic(g), _) if self.code.is(&g.0, "System", "Nullable`1") => self.type_of(b),
                    (of, _) => of,
                };
            }
            _ => {}
        }
        let (first, second) = (self.type_of(a), self.type_of(b));
        if op == Add && (first == Type::STRING || second == Type::STRING) {
            return Type::STRING;
        }
        if matches!(op, ShiftLeft | ShiftRight) {
            return self.promoted(&first);
        }
        if is_bool(&first) && is_bool(&second) {
            return first;
        }
        if matches!(first, Type::Pointer(_) | Type::Reference(_)) {
            return first;
        }
        if self.code.enum_type(&first).is_some() || self.code.enum_type(&second).is_some() {
            let is_same = first == second;
            return match op {
                And | Or | Xor => first,
                Subtract if is_same => Type::Primitive(Primitive::I32),
                _ if self.code.enum_type(&first).is_some() => first,
                _ => second,
            };
        }
        let rank = |t: &Type| match t {
            Type::Primitive(Primitive::F64) => 7,
            Type::Primitive(Primitive::F32) => 6,
            Type::Primitive(Primitive::U64) => 5,
            Type::Primitive(Primitive::I64) => 4,
            Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr) => 3,
            Type::Primitive(Primitive::U32) => 2,
            Type::Primitive(_) => 1,
            // Structures with operators
            _ => 0,
        };
        let (x, y) = (rank(&first), rank(&second));
        if x == 0 || y == 0 {
            if let Some(result) = self.operator_result(op, &first, &second) {
                return result;
            }
            return if x == 0 { first } else { second };
        }
        // `int` and `uint` together become `long`, which does not happen here because the constants are converted.
        self.promoted(if x >= y { &first } else { &second })
    }

    fn is_constant_zero(value: &Expr) -> bool {
        matches!(value, Expr::Constant(c) if c.as_i64() == Some(0) && !matches!(c, Constant::Bool(_)))
    }

    pub fn is_reference_type(&self, of: &Type) -> bool {
        !self.code.is_value_type(of)
            && !matches!(of, Type::TypeParameter(_) | Type::MethodParameter(_) | Type::Pointer(_) | Type::Reference(_))
    }

    /// Changes an expression so that it can be used where a value of a type is needed.
    pub fn coerce(&self, value: Expr, to: &Type) -> Expr {
        match value {
            Expr::Conditional(condition, a, b) => {
                return Expr::Conditional(condition, Box::new(self.coerce(*a, to)), Box::new(self.coerce(*b, to)));
            }
            Expr::Constant(Constant::Null)
                if self.code.is_value_type(to) && !matches!(to, Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr))
                    || matches!(to, Type::TypeParameter(_) | Type::MethodParameter(_)) =>
            {
                return if self.code.is(to, "System", "Nullable`1") { value } else { Expr::Default(to.clone()) };
            }
            Expr::Constant(ref constant) => {
                if let Some(of) = self.code.enum_type(to) {
                    let _ = of;
                    if let Some(number) = constant.as_i64() {
                        return Expr::Enum(to.clone(), number);
                    }
                } else if let Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr) = to
                    && matches!(constant, Constant::I32(_) | Constant::Null)
                {
                    let number = Expr::int(constant.as_i64().unwrap_or(0) as i32);
                    return Expr::Cast(to.clone(), Box::new(number));
                } else if let Type::Primitive(primitive) = to
                    && let Some(converted) = convert_constant(constant, *primitive)
                    && converted.as_i64().unwrap_or(0) as u32 == constant.as_i64().unwrap_or(0) as u32
                {
                    return Expr::Constant(converted);
                }
                if constant.as_i64() == Some(0) && (self.is_reference_type(to) || matches!(to, Type::Pointer(_))) {
                    return Expr::NULL;
                }
            }
            Expr::Enum(_, number) if matches!(to, Type::Primitive(Primitive::I32)) => return Expr::int(number as i32),
            Expr::StackAlloc(..) => return self.allocate(value, to),
            // Zero as an address
            Expr::Cast(Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr), ref inner)
                if inner.as_int() == Some(0) && matches!(to, Type::Pointer(_)) =>
            {
                return Expr::NULL;
            }
            _ => {}
        }
        let from = self.type_of(&value);
        if from == *to {
            return value;
        }
        let cast = |value: Expr| Expr::Cast(to.clone(), Box::new(value));
        let integer = |t: &Type| if let Type::Primitive(p) = t { number(*p) } else { None };
        match (&from, to) {
            (Type::Primitive(Primitive::Bool), _) if integer(to).is_some() || is_float(to) => {
                let (yes, no) = (self.coerce(Expr::int(1), to), self.coerce(Expr::int(0), to));
                Expr::Conditional(Box::new(value), Box::new(yes), Box::new(no))
            }
            (_, Type::Primitive(Primitive::Bool)) if integer(&from).is_some() || self.code.enum_type(&from).is_some() => {
                let zero = self.coerce(Expr::int(0), &from);
                self.binary(BinaryOp::NotEqual, false, value, zero)
            }
            _ if self.code.enum_type(&from).is_some() && (integer(to).is_some() || is_float(to)) => cast(value),
            _ if self.code.enum_type(to).is_some() && (integer(&from).is_some() || self.code.enum_type(&from).is_some()) => cast(value),
            _ if self.code.enum_type(to).is_some() && is_bool(&from) => cast(self.coerce(value, &Type::Primitive(Primitive::I32))),
            (_, Type::Primitive(Primitive::Char)) if integer(&from).is_some() => cast(value),
            (Type::Pointer(_) | Type::Reference(_), Type::Pointer(element))
                if **element == Type::VOID && matches!(from, Type::Pointer(_)) =>
            {
                value
            }
            (Type::Pointer(_) | Type::Reference(_), Type::Pointer(_)) => self.to_pointer(value, to),
            (Type::Primitive(p), Type::Pointer(_)) if number(*p).is_some() || matches!(p, Primitive::IntPtr | Primitive::UIntPtr) => {
                self.to_pointer(value, to)
            }
            (Type::Pointer(_), Type::Primitive(p)) if number(*p).is_some() || matches!(p, Primitive::IntPtr | Primitive::UIntPtr) => {
                cast(value)
            }
            (Type::Primitive(p), Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr))
                if number(*p).is_some() || matches!(p, Primitive::IntPtr | Primitive::UIntPtr) =>
            {
                cast(value)
            }
            _ => match (integer(&from), integer(to)) {
                (Some((size, signed)), Some((to_size, to_signed))) => {
                    let is_implicit = size < to_size && (!signed || to_signed) || size == to_size && signed == to_signed;
                    if is_implicit { value } else { cast(value) }
                }
                _ if is_float(&from) && integer(to).is_some() => cast(value),
                _ if from == Type::Primitive(Primitive::F64) && *to == Type::Primitive(Primitive::F32) => cast(value),
                // Everything is an object for old compilers and for native code.
                _ if from == Type::OBJECT && *to != Type::OBJECT && *to != Type::VOID && self.can_cast(&value, to) => cast(value),
                _ => value,
            },
        }
    }

    fn can_cast(&self, value: &Expr, to: &Type) -> bool {
        !matches!(value, Expr::Constant(Constant::Null) | Expr::Tuple(_) | Expr::Throw(_) | Expr::Receiver)
            && !matches!(to, Type::Reference(_) | Type::Pointer(_) | Type::FunctionPointer)
    }

    /// `-x`, which is not possible for numbers without a sign
    pub fn negative(&self, value: Expr) -> Expr {
        let of = self.type_of(&value);
        let signed = match of {
            Type::Primitive(Primitive::U32) => Primitive::I32,
            Type::Primitive(Primitive::U64 | Primitive::UIntPtr) => Primitive::I64,
            _ => return Expr::Unary(UnaryOp::Negate, Box::new(value)),
        };
        let value = self.convert(value, signed, false);
        Expr::Cast(of, Box::new(Expr::Unary(UnaryOp::Negate, Box::new(value))))
    }

    /// Changes the type of an address.
    fn to_pointer(&self, value: Expr, to: &Type) -> Expr {
        match value {
            Expr::Cast(Type::Pointer(_) | Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr), inner)
                if matches!(self.type_of(&inner), Type::Pointer(_) | Type::Reference(_)) =>
            {
                if self.type_of(&inner) == *to {
                    *inner
                } else {
                    Expr::Cast(to.clone(), inner)
                }
            }
            Expr::Constant(Constant::Null) => value,
            other if !matches!(other, Expr::AddressOf(_) | Expr::This) && matches!(self.type_of(&other), Type::Reference(_)) => {
                Expr::Cast(to.clone(), Box::new(Expr::AddressOf(Box::new(other))))
            }
            other => Expr::Cast(to.clone(), Box::new(other)),
        }
    }

    /// An index of an array or the number of a shift
    pub fn index(&self, value: Expr) -> Expr {
        match self.code.enum_type(&self.type_of(&value)) {
            Some(underlying) => self.coerce(value, &Type::Primitive(underlying)),
            None => value,
        }
    }

    /// The number of elements in a number of bytes
    fn element_count(&self, bytes: &Expr, of: &Type) -> Option<Expr> {
        let size = if let Type::Primitive(p) = of { size_of(*p).map(i64::from) } else { None };
        if size == Some(1) {
            return Some(bytes.clone());
        }
        if let (Some(number), Some(size)) = (bytes.as_int(), size) {
            return (number % size == 0).then(|| Expr::int((number / size) as i32));
        }
        match bytes {
            Expr::Cast(Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr | Primitive::I64), inner) => self.element_count(inner, of),
            Expr::SizeOf(other) if other == of => Some(Expr::int(1)),
            Expr::Binary(BinaryOp::Multiply, a, b) => {
                let is_size = |e: &Expr| match e {
                    Expr::SizeOf(other) => other == of,
                    other => size.is_some() && other.as_int() == size,
                };
                if is_size(b) {
                    Some((**a).clone())
                } else if is_size(a) {
                    Some((**b).clone())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// References can only be compared and moved as pointers.
    fn reference_to_pointer(&self, value: Expr) -> Expr {
        match self.type_of(&value) {
            Type::Reference(of) => {
                let address = if matches!(value, Expr::AddressOf(_)) { value } else { Expr::AddressOf(Box::new(value)) };
                Expr::Cast(Type::Pointer(of), Box::new(address))
            }
            _ => value,
        }
    }

    /// Adds a number of bytes to an address.
    fn move_pointer(&self, op: BinaryOp, pointer: Expr, bytes: Expr) -> Expr {
        // Another element of the same array
        if let Expr::AddressOf(target) = &pointer
            && let Expr::Element(array, index) = &**target
            && let ([start], BinaryOp::Add) = (index.as_slice(), op)
            && let Some(count) = self.element_count(&bytes, &self.type_of(target))
        {
            let index = match (start.as_int(), count.as_int()) {
                (Some(0), _) => count,
                (Some(a), Some(b)) => Expr::int((a + b) as i32),
                _ => Expr::Binary(BinaryOp::Add, Box::new(start.clone()), Box::new(count)),
            };
            return Expr::AddressOf(Box::new(Expr::Element(array.clone(), vec![index])));
        }
        let pointer = self.reference_to_pointer(pointer);
        let of = self.type_of(&pointer);
        let Type::Pointer(element) = &of else { return Expr::Binary(op, Box::new(pointer), Box::new(bytes)) };
        if let Some(count) = self.element_count(&bytes, element) {
            return Expr::Binary(op, Box::new(pointer), Box::new(count));
        }
        let small = Type::Pointer(Arc::new(Type::Primitive(Primitive::U8)));
        Expr::Binary(op, Box::new(Expr::Cast(small, Box::new(pointer))), Box::new(bytes))
    }

    /// Converts the result of `stackalloc`, which is given as a number of bytes.
    fn allocate(&self, value: Expr, to: &Type) -> Expr {
        match (value, to) {
            (Expr::StackAlloc(Type::Primitive(Primitive::U8), size), Type::Pointer(element)) if **element != Type::VOID => {
                match self.element_count(&size, element) {
                    Some(count) => Expr::StackAlloc((**element).clone(), Box::new(count)),
                    None => Expr::StackAlloc(Type::Primitive(Primitive::U8), size),
                }
            }
            (value, _) => value,
        }
    }

    fn unsigned(of: &Type) -> Option<Type> {
        Some(Type::Primitive(match of {
            Type::Primitive(Primitive::I32 | Primitive::I16 | Primitive::I8) => Primitive::U32,
            Type::Primitive(Primitive::I64) => Primitive::U64,
            Type::Primitive(Primitive::IntPtr) => Primitive::UIntPtr,
            _ => return None,
        }))
    }

    /// Combines two values. Without signs, comparisons of floating point numbers are true if a number is not a number.
    pub fn binary(&self, op: BinaryOp, is_unsigned: bool, a: Expr, b: Expr) -> Expr {
        use BinaryOp::*;
        let (first, second) = (self.type_of(&a), self.type_of(&b));
        let make = |op, a, b| Expr::Binary(op, Box::new(a), Box::new(b));
        let is_equality = matches!(op, Equal | NotEqual);
        if is_comparison(op) {
            let is_null = |e: &Expr| matches!(e, Expr::Constant(Constant::Null));
            // Objects are compared with nothing as if they were numbers.
            if op == Greater && is_unsigned && (is_null(&b) || Self::is_constant_zero(&b)) {
                return self.binary(NotEqual, false, a, b);
            }
            if op == LessOrEqual && is_unsigned && (is_null(&b) || Self::is_constant_zero(&b)) {
                return self.binary(Equal, false, a, b);
            }
            if is_equality {
                if let (Expr::As(inner, of), true) = (&a, is_null(&b)) {
                    let is = Expr::Is(inner.clone(), of.clone(), None);
                    return if op == NotEqual { is } else { negate(is) };
                }
                if is_bool(&first)
                    && let Some(value) = b.as_int()
                {
                    return if (value != 0) == (op == Equal) { a } else { negate(a) };
                }
                if is_bool(&second)
                    && let Some(value) = a.as_int()
                {
                    return if (value != 0) == (op == Equal) { b } else { negate(b) };
                }
                let to_object = |value: Expr| match value {
                    Expr::Constant(Constant::Null) => value,
                    other => Expr::Cast(Type::OBJECT, Box::new(other)),
                };
                if is_null(&b) || Self::is_constant_zero(&b) && self.is_reference_type(&first) {
                    // The instruction compares the reference, but Unity also looks for destroyed objects.
                    let a = if self.is_unity_object(&first) { to_object(a) } else { a };
                    return make(op, a, Expr::NULL);
                }
                if self.is_reference_type(&first) && self.is_reference_type(&second) && !is_null(&a) {
                    let is_other = self.overloads_equality(&first) || self.overloads_equality(&second);
                    return if is_other { make(op, to_object(a), to_object(b)) } else { make(op, a, b) };
                }
            }
            if is_float(&first) || is_float(&second) {
                if is_unsigned
                    && op != NotEqual
                    && let Some(other) = opposite(op)
                {
                    return Expr::Unary(UnaryOp::Not, Box::new(make(other, a, b)));
                }
                return make(op, a, b);
            }
        }
        if matches!(op, AndAlso | OrElse | Coalesce) {
            return make(op, a, b);
        }
        if matches!(op, ShiftLeft | ShiftRight) && !is_enum_shift(self, &first) {
            let mask = if matches!(first, Type::Primitive(Primitive::I64 | Primitive::U64)) { 63 } else { 31 };
            let count = match b {
                Expr::Binary(And, count, limit) if limit.as_int() == Some(mask) => *count,
                other => other,
            };
            let count = self.index(count);
            let count = match (self.type_of(&count), count) {
                (_, count @ Expr::Constant(_)) => self.convert(count, Primitive::I32, false),
                (Type::Primitive(p), count) if number(p).is_some_and(|n| n.0 == 8 || n == (4, false)) => {
                    self.convert(count, Primitive::I32, false)
                }
                (_, count) => count,
            };
            let first = if is_unsigned && op == ShiftRight { Self::unsigned(&first) } else { None };
            let a = match first {
                Some(of) => self.to_unsigned(a, &of),
                None => a,
            };
            return make(op, a, count);
        }
        if matches!(op, Add | Subtract | Multiply)
            && let (Expr::Constant(Constant::I32(x)), Expr::Constant(Constant::I32(y))) = (&a, &b)
        {
            return Expr::int(match op {
                Add => x.wrapping_add(*y),
                Subtract => x.wrapping_sub(*y),
                _ => x.wrapping_mul(*y),
            });
        }
        let is_reference = |t: &Type| matches!(t, Type::Reference(_));
        if is_reference(&first) && is_reference(&second) || is_comparison(op) && (is_reference(&first) || is_reference(&second)) {
            return self.binary(op, is_unsigned, self.reference_to_pointer(a), self.reference_to_pointer(b));
        }
        if matches!(op, Subtract) && matches!((&first, &second), (Type::Pointer(_), Type::Pointer(_))) {
            // The instruction gives the number of bytes.
            let small = Type::Pointer(Arc::new(Type::Primitive(Primitive::U8)));
            return make(op, self.coerce(a, &small), self.coerce(b, &small));
        }
        if is_equality && (matches!(first, Type::Pointer(_)) || matches!(second, Type::Pointer(_))) {
            let (a, b) = if matches!(first, Type::Pointer(_)) { (a, self.coerce(b, &first)) } else { (self.coerce(a, &second), b) };
            return make(op, a, b);
        }
        if matches!(op, Add | Subtract) {
            match (&first, &second) {
                (Type::Pointer(_) | Type::Reference(_), Type::Primitive(_)) => return self.move_pointer(op, a, b),
                (Type::Primitive(_), Type::Pointer(_) | Type::Reference(_)) if op == Add => return self.move_pointer(op, b, a),
                _ => {}
            }
        }
        // Both values need the same type, if they are not numbers of different sizes.
        let is_enum = |t: &Type| self.code.enum_type(t).is_some();
        let (mut a, mut b) = (a, b);
        let is_bitwise = matches!(op, And | Or | Xor);
        if is_bool(&first) != is_bool(&second) && !matches!(op, ShiftLeft | ShiftRight) {
            let int = Type::Primitive(Primitive::I32);
            match (a.as_int(), b.as_int()) {
                (_, Some(0 | 1)) if is_bitwise => b = self.coerce(b, &first),
                (Some(0 | 1), _) if is_bitwise => a = self.coerce(a, &second),
                _ if is_bool(&first) => a = self.coerce(a, &int),
                _ => b = self.coerce(b, &int),
            }
        } else if is_bool(&first) && !is_bitwise && !is_equality {
            let int = Type::Primitive(Primitive::I32);
            (a, b) = (self.coerce(a, &int), self.coerce(b, &int));
        } else if is_enum(&first) || is_enum(&second) {
            let int = Type::Primitive(Primitive::I32);
            if is_comparison(op) || is_bitwise {
                if is_enum(&first) {
                    b = self.coerce(b, &first);
                } else {
                    a = self.coerce(a, &second);
                }
            } else if first != second || op != Subtract {
                let underlying = |t: &Type| self.code.enum_type(t).map_or(int.clone(), Type::Primitive);
                if is_enum(&first) {
                    a = self.coerce(a, &underlying(&first));
                }
                if is_enum(&second) {
                    b = self.coerce(b, &underlying(&second));
                }
            }
        } else if is_comparison(op) {
            let is_native = |t: &Type| matches!(t, Type::Primitive(Primitive::IntPtr | Primitive::UIntPtr));
            let is_char = |t: &Type| *t == Type::Primitive(Primitive::Char) || is_native(t);
            if is_char(&first) && b.as_int().is_some() {
                b = self.coerce(b, &first);
            } else if is_char(&second) && a.as_int().is_some() {
                a = self.coerce(a, &second);
            }
        }
        let (first, second) = (self.type_of(&a), self.type_of(&b));
        let needs_unsigned =
            is_unsigned && !is_equality && matches!(op, Less | LessOrEqual | Greater | GreaterOrEqual | Divide | Remainder);
        if needs_unsigned || is_unsigned && op == ShiftRight {
            if let Some(of) = Self::unsigned(&first) {
                a = self.to_unsigned(a, &of);
            }
            if let Some(of) = Self::unsigned(&second).filter(|_| op != ShiftRight) {
                b = self.to_unsigned(b, &of);
            }
        } else if !matches!(op, ShiftLeft | ShiftRight) {
            // Constants have no sign if the other value has none.
            let is_whole = |t: &Type| matches!(t, Type::Primitive(Primitive::U32 | Primitive::U64 | Primitive::I64));
            if is_whole(&first) && b.as_int().is_some() {
                b = self.coerce(b, &first);
            } else if is_whole(&second) && a.as_int().is_some() {
                a = self.coerce(a, &second);
            } else {
                // C# has no numbers for the result of `int` and `uint`, except larger ones.
                let is_unsigned = |t: &Type| matches!(t, Type::Primitive(Primitive::U32 | Primitive::U64));
                if is_unsigned(&first) != is_unsigned(&second) {
                    let (value, of) = if is_unsigned(&first) { (&mut b, &first) } else { (&mut a, &second) };
                    if let (Type::Primitive(from), Type::Primitive(to)) = (self.type_of(value), of)
                        && number(from).zip(number(*to)).is_some_and(|(f, t)| f.1 && f.0 <= t.0)
                    {
                        let old = std::mem::replace(value, Expr::NULL);
                        *value = Expr::Cast(of.clone(), Box::new(old));
                    }
                }
            }
        }
        // Subtracting is clearer than adding a negative number.
        if op == Add
            && let Expr::Constant(Constant::I32(value)) = b
            && value < 0
            && value != i32::MIN
        {
            return make(Subtract, a, Expr::int(-value));
        }
        make(op, a, b)
    }

    fn to_unsigned(&self, value: Expr, of: &Type) -> Expr {
        match (&value, of) {
            (Expr::Constant(constant), Type::Primitive(primitive)) => convert_constant(constant, *primitive).map_or(value, Expr::Constant),
            _ => Expr::Cast(of.clone(), Box::new(value)),
        }
    }

    /// A condition for a value of any type
    pub fn condition(&self, value: Expr) -> Expr {
        let of = self.type_of(&value);
        match value {
            Expr::Constant(ref constant) if constant.as_i64().is_some() => Expr::bool(constant.as_i64() != Some(0)),
            Expr::As(inner, of) => Expr::Is(inner, of, None),
            _ if is_bool(&of) => value,
            _ if self.code.enum_type(&of).is_some() => {
                let zero = Expr::Enum(of, 0);
                self.binary(BinaryOp::NotEqual, false, value, zero)
            }
            _ if matches!(of, Type::Primitive(p) if number(p).is_some() || matches!(p, Primitive::IntPtr | Primitive::UIntPtr)) => {
                self.binary(BinaryOp::NotEqual, false, value, Expr::int(0))
            }
            _ => self.binary(BinaryOp::NotEqual, false, value, Expr::NULL),
        }
    }

    /// Converts a number as an instruction does it.
    pub fn convert(&self, value: Expr, to: Primitive, is_unsigned: bool) -> Expr {
        let to_type = Type::Primitive(to);
        if let Expr::Constant(constant) = &value
            && !matches!(constant, Constant::Bool(_))
        {
            let source = match constant {
                Constant::I32(v) if is_unsigned || matches!(to, Primitive::U64) && *v >= 0 => Constant::U32(*v as u32),
                other => other.clone(),
            };
            if let Some(converted) = convert_constant(&source, to) {
                return Expr::Constant(converted);
            }
        }
        let from = self.type_of(&value);
        if from == to_type {
            return value;
        }
        if is_bool(&from) {
            return self.coerce(value, &to_type);
        }
        match (&from, to) {
            // The length of an array and small numbers are already an `int`.
            (Type::Primitive(p), Primitive::I32) if number(*p).is_some_and(|(size, _)| size < 4) => value,
            // Indexes and lengths can be of any size.
            (Type::Primitive(p), Primitive::IntPtr | Primitive::UIntPtr) if number(*p).is_some() => value,
            (Type::Pointer(_), Primitive::IntPtr | Primitive::UIntPtr | Primitive::I64 | Primitive::U64) => value,
            (Type::Reference(of), Primitive::IntPtr | Primitive::UIntPtr) => Expr::Cast(Type::Pointer(of.clone()), Box::new(value)),
            // The size before does not matter if it is made smaller again.
            _ => {
                let value = match value {
                    Expr::Cast(Type::Primitive(before), inner)
                        if number(before).zip(number(to)).is_some_and(|(a, b)| a.0 >= b.0)
                            && matches!(self.type_of(&inner), Type::Primitive(p) if number(p).is_some_and(|n| n.0 >= 4)) =>
                    {
                        *inner
                    }
                    Expr::Cast(Type::Primitive(Primitive::F64), inner) if to == Primitive::F32 => *inner,
                    other => other,
                };
                if is_unsigned
                    && is_float(&to_type)
                    && let Some(of) = Self::unsigned(&from)
                {
                    return Expr::Cast(to_type, Box::new(Expr::Cast(of, Box::new(value))));
                }
                Expr::Cast(to_type, Box::new(value))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowest_bits_are_conditions() {
        let complement = |value: Expr| Expr::Unary(UnaryOp::Complement, Box::new(value));
        let flag = || Expr::Variable(0);
        let number = || Expr::Variable(1);
        let as_number = |value: Expr| Expr::Conditional(Box::new(value), Box::new(Expr::int(1)), Box::new(Expr::int(0)));
        let bit = |value: &Expr| lowest_bit(value, &|part| *part == Expr::Variable(0));
        let or = |a: Expr, b: Expr| Expr::Binary(BinaryOp::Or, Box::new(a), Box::new(b));

        assert_eq!(bit(&flag()), Some(flag()));
        assert_eq!(bit(&number()), None);
        assert_eq!(bit(&complement(as_number(flag()))), Some(negate(flag())));
        assert_eq!(bit(&complement(number())), None);
        let Some(Expr::Binary(BinaryOp::OrElse, a, b)) = bit(&or(number(), complement(as_number(flag())))) else {
            panic!("not a condition");
        };
        assert!(matches!(*a, Expr::Binary(BinaryOp::NotEqual, ..)));
        assert_eq!(*b, negate(flag()));
        // The other bits of a number stay.
        assert_eq!(bit(&Expr::Conditional(Box::new(flag()), Box::new(Expr::int(3)), Box::new(Expr::int(0)))), None);
    }
}
