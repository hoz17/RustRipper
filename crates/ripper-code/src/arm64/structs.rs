//! Takes values apart and puts structures together from their parts.

use std::sync::Arc;

use super::layout::{Layout, Leaf, Shape};
use super::lifter::{Lift, Lifter, gap};
use super::program::Usage;
use super::value::*;
use super::walks::is_distance;
use crate::ast::*;
use crate::decompile::flow::assignment;
use crate::model::*;

/// Bytes of a value: the offset, the size and the value
pub type Pieces = Vec<(u32, u32, Value)>;

pub fn field_path(value: &Expr, path: &[Arc<FieldRef>]) -> Expr {
    path.iter().fold(value.clone(), |inner, field| Expr::Field(Some(Box::new(inner)), field.clone()))
}

/// The value of which an expression is the part at a path
fn without_path<'e>(mut value: &'e Expr, path: &[Arc<FieldRef>]) -> Option<&'e Expr> {
    for field in path.iter().rev() {
        match value {
            Expr::Field(Some(inner), last) if last.id == field.id => value = inner,
            _ => return None,
        }
    }
    Some(value)
}

fn mask(value: i64, size: u32) -> i64 {
    if size >= 8 { value } else { value & ((1 << (size * 8)) - 1) }
}

/// The name of a field or parameter without the prefixes which some people use
fn plain_name(name: &str) -> String {
    let name = name.strip_prefix('<').and_then(|n| n.split_once('>')).map_or(name, |n| n.0);
    let name = name.strip_prefix("m_").or(name.strip_prefix("s_")).unwrap_or(name);
    name.trim_start_matches('_').to_lowercase()
}

/// A constant with the given bits
pub fn constant_of(bits: i64, of: Primitive) -> Option<Constant> {
    Some(match of {
        Primitive::Bool => Constant::Bool(bits as u8 != 0),
        Primitive::Char => Constant::Char(bits as u16),
        Primitive::I8 => Constant::I8(bits as i8),
        Primitive::U8 => Constant::U8(bits as u8),
        Primitive::I16 => Constant::I16(bits as i16),
        Primitive::U16 => Constant::U16(bits as u16),
        Primitive::I32 => Constant::I32(bits as i32),
        Primitive::U32 => Constant::U32(bits as u32),
        Primitive::I64 | Primitive::IntPtr => Constant::I64(bits),
        Primitive::U64 | Primitive::UIntPtr => Constant::U64(bits as u64),
        Primitive::F32 => Constant::F32(f32::from_bits(bits as u32)),
        Primitive::F64 => Constant::F64(f64::from_bits(bits as u64)),
        _ => return None,
    })
}

impl Lifter<'_, '_> {
    pub fn layout(&self, of: &Type) -> Option<Arc<Layout>> {
        self.program.layout(of)
    }

    pub fn size_of(&self, of: &Type) -> Option<u32> {
        self.program.size_of(of)
    }

    pub fn shape(&self, of: &Type) -> Shape {
        self.program.shape(of)
    }

    /// Some bytes of a structure. If they are one of its parts, this gives the part.
    pub fn part(&self, value: &Arc<(Expr, Type)>, offset: u32, size: u32) -> Value {
        if matches!(value.0, Expr::Default(_)) {
            return Value::ZERO;
        }
        let Some(layout) = self.layout(&value.1) else { return Value::None };
        if offset + size > layout.size {
            return Value::None;
        }
        if let Some(leaves) = &layout.leaves {
            if let Some(leaf) = leaves.iter().find(|l| l.offset == offset && u32::from(l.size) == size) {
                return Value::Expr(field_path(&value.0, &leaf.path));
            }
            let mut inside = leaves.iter().filter(|l| l.offset < offset + size && l.offset + u32::from(l.size) > offset);
            // The rest of the bytes is not used.
            if let (Some(leaf), None) = (inside.next(), inside.next())
                && size < layout.size
                && leaf.offset == offset
                && u32::from(leaf.size) < size
            {
                return Value::Parts(vec![(0, leaf.size.into(), Value::Expr(field_path(&value.0, &leaf.path)))]);
            }
        }
        if size <= 8
            && let Some(part) = self.inner_field(&value.0, &value.1, offset, size)
        {
            return Value::Expr(part);
        }
        Value::Part(value.clone(), offset, size)
    }

    /// The field at an offset of a structure, also in the structures which it contains
    fn inner_field(&self, value: &Expr, of: &Type, offset: u32, size: u32) -> Option<Expr> {
        // A `decimal` has two of its fields a second time.
        let layout = self.layout(of).filter(|_| !self.context.code.is(of, "System", "Decimal"))?;
        layout.fields.iter().find_map(|(start, field)| {
            let length = self.size_of(&field.field_type)?;
            if *start > offset || offset + size > start + length {
                return None;
            }
            let place = Expr::Field(Some(Box::new(value.clone())), field.clone());
            match self.shape(&field.field_type) {
                Shape::Struct => self.inner_field(&place, &field.field_type, offset - start, size),
                _ => (*start == offset && length == size).then_some(place),
            }
        })
    }

    /// A structure as a value
    pub fn whole(&self, value: Expr, of: &Type) -> Value {
        match self.size_of(of) {
            _ if matches!(value, Expr::Default(_)) => Value::ZERO,
            Some(size) => Value::Part(Arc::new((value, of.clone())), 0, size),
            None => Value::None,
        }
    }

    /// Some bytes of a value
    pub fn narrow(&self, value: &Value, offset: u32, size: u32) -> Value {
        match value {
            Value::Number(number) if offset >= 8 => Value::Number(if *number == 0 { 0 } else { return Value::None }),
            Value::Number(number) => Value::Number(mask(number >> (offset * 8), size)),
            Value::Expr(value) => {
                let of = self.context.type_of(value);
                let known = self.shape(&of).size().map(u32::from);
                match known {
                    Some(known) if offset == 0 && known == size => Value::Expr(value.clone()),
                    // The rest of a register is zero.
                    Some(known) if offset >= known && matches!(self.shape(&of), Shape::Integer(..) | Shape::Float(_)) => Value::ZERO,
                    Some(known) if offset == 0 && known < size => Value::Parts(vec![(0, known, Value::Expr(value.clone()))]),
                    Some(_) if offset == 0 && matches!(self.shape(&of), Shape::Integer(..)) => {
                        let to = match size {
                            1 => Primitive::U8,
                            2 => Primitive::U16,
                            4 => Primitive::I32,
                            _ => return Value::None,
                        };
                        Value::Expr(self.context.convert(value.clone(), to, false))
                    }
                    _ => Value::None,
                }
            }
            Value::Part(source, start, count) if offset + size <= *count => self.part(source, start + offset, size),
            Value::Part(source, start, count) if offset < *count => {
                Value::Parts(vec![(0, count - offset, self.part(source, start + offset, count - offset))])
            }
            Value::Parts(parts) => {
                let mut result = Vec::new();
                for (start, count, part) in parts {
                    let (from, to) = (offset.max(*start), (offset + size).min(start + count));
                    if from < to {
                        let inner =
                            if from == *start && to == start + count { part.clone() } else { self.narrow(part, from - start, to - from) };
                        if inner == Value::None {
                            return Value::None;
                        }
                        result.push((from - offset, to - from, inner));
                    }
                }
                Self::joined(result, size)
            }
            _ if offset == 0 && size == 8 => value.clone(),
            _ => Value::None,
        }
    }

    /// A value from its parts
    pub fn joined(mut parts: Pieces, size: u32) -> Value {
        if let [(0, count, _)] = parts.as_slice()
            && *count == size
        {
            return parts.remove(0).2;
        }
        if parts.is_empty() {
            return Value::None;
        }
        let covered: u32 = parts.iter().map(|p| p.1).sum();
        if covered == size && size <= 8 && parts.iter().all(|p| matches!(p.2, Value::Number(_))) {
            let bits = parts.iter().fold(0, |all, (offset, size, value)| {
                let Value::Number(number) = value else { return all };
                all | mask(*number, *size) << (offset * 8)
            });
            return Value::Number(bits);
        }
        if covered == size && parts.iter().all(|p| p.2.is_zero()) {
            return Value::ZERO;
        }
        // Bytes of the same structure which are next to each other
        if let (0, _, Value::Part(source, first, _)) = &parts[0]
            && covered == size
            && parts.iter().all(|(offset, _, value)| matches!(value, Value::Part(s, start, _) if s == source && *start == first + offset))
        {
            return Value::Part(source.clone(), *first, size);
        }
        Value::Parts(parts)
    }

    /// The bytes of a structure from its parts
    fn leaf_value(&self, pieces: &Pieces, offset: u32, size: u32) -> Value {
        for (start, count, value) in pieces {
            if *start <= offset && offset + size <= start + count {
                return self.narrow(value, offset - start, size);
            }
        }
        // Several pieces which are parts of it
        let mut inner = Vec::new();
        for (start, count, value) in pieces {
            let (from, to) = (offset.max(*start), (offset + size).min(start + count));
            if from < to {
                inner.push((from - offset, to - from, self.narrow(value, from - start, to - from)));
            }
        }
        if inner.iter().any(|p| p.2 == Value::None) { Value::None } else { Self::joined(inner, size) }
    }

    /// The structure of which the pieces are all parts, if there is one
    pub fn common_source(&self, of: &Type, layout: &Layout, pieces: &Pieces) -> Option<Expr> {
        if let [(0, _, Value::Part(source, start, _))] = pieces.as_slice() {
            if *start == 0 && source.1 == *of {
                return Some(source.0.clone());
            }
            if let Some(path) = self.path_to(&source.1, *start, of) {
                return Some(field_path(&source.0, &path));
            }
        }
        let mut result: Option<Expr> = None;
        for leaf in layout.leaves.as_ref()? {
            let Value::Expr(value) = self.leaf_value(pieces, leaf.offset, leaf.size.into()) else { return None };
            let source = without_path(self.kept_part(&value), &leaf.path)?;
            match &result {
                None if self.context.type_of(source) == *of => result = Some(source.clone()),
                Some(known) if known == source => {}
                _ => return None,
            }
        }
        result
    }

    /// The fields which lead to a part with a type
    fn path_to(&self, from: &Type, offset: u32, to: &Type) -> Option<Vec<Arc<FieldRef>>> {
        let layout = self.layout(from)?;
        for (start, field) in &layout.fields {
            if *start == offset && field.field_type == *to {
                return Some(vec![field.clone()]);
            }
            if self.shape(&field.field_type) == Shape::Struct
                && *start <= offset
                && offset < start + self.size_of(&field.field_type)?
                && let Some(mut path) = self.path_to(&field.field_type, offset - start, to)
            {
                path.insert(0, field.clone());
                return Some(path);
            }
        }
        None
    }

    /// Creates a value of any type from its bytes.
    pub fn build(&mut self, of: &Type, pieces: &Pieces) -> Lift<Expr> {
        if self.shape(of) != Shape::Struct {
            let size = self.size_of(of).ok_or_else(|| gap("a value of an unknown type"))?;
            let value = self.leaf_value(pieces, 0, size);
            return self.expect(&value, of);
        }
        let layout = self.layout(of).ok_or_else(|| gap("a structure of an unknown size"))?;
        if let Some(source) = self.common_source(of, &layout, pieces) {
            return Ok(source);
        }
        let mut is_zero = true;
        let mut is_missing = false;
        let mut end = 0;
        for (offset, field) in &layout.fields {
            let size = self.size_of(&field.field_type).ok_or_else(|| gap("a structure of an unknown size"))?;
            // Unions have several fields at the same place.
            if *offset < end {
                continue;
            }
            end = offset + size;
            let value = self.leaf_value(pieces, *offset, size);
            is_missing |= value == Value::None;
            is_zero &= value.is_zero();
        }
        if layout.fields.is_empty() || is_zero {
            return Ok(Expr::Default(of.clone()));
        }
        if is_missing {
            if let Some(value) = self.reinterpreted(of, layout.size, pieces) {
                return Ok(value);
            }
            let name = self.name_of(of);
            return Err(gap(&format!("a structure of which not everything is known: {name}")));
        }
        let mut values = Vec::new();
        let mut end = 0;
        for (offset, field) in &layout.fields {
            let size = self.size_of(&field.field_type).unwrap_or(0);
            if *offset < end {
                continue;
            }
            end = offset + size;
            let inner: Pieces = pieces
                .iter()
                .filter_map(|(start, count, value)| {
                    let (from, to) = ((*offset).max(*start), (offset + size).min(start + count));
                    (from < to).then(|| (from - offset, to - from, self.narrow(value, from - start, to - from)))
                })
                .collect();
            let is_zero = self.leaf_value(pieces, *offset, size).is_zero();
            values.push((field.clone(), is_zero, self.build(&field.field_type, &inner)?));
        }
        Ok(self.construct(of, values))
    }

    /// A structure whose bytes come from a number
    fn reinterpreted(&mut self, of: &Type, size: u32, pieces: &Pieces) -> Option<Expr> {
        let whole = self.leaf_value(pieces, 0, size);
        let integer = Type::Primitive(match size {
            1 => Primitive::U8,
            2 => Primitive::U16,
            4 => Primitive::I32,
            8 => Primitive::I64,
            _ => return None,
        });
        let source = match &whole {
            Value::Number(_) => integer,
            Value::Expr(value) => {
                Some(self.context.type_of(value)).filter(|of| matches!(self.shape(of), Shape::Integer(..) | Shape::Float(_)))?
            }
            _ => return None,
        };
        let value = self.expect(&whole, &source).ok()?;
        let variable = self.variable(source);
        self.context.variables[variable as usize].is_temporary = false;
        self.statements.push(assignment(Expr::Variable(variable), value));
        let address = Expr::AddressOf(Box::new(Expr::Variable(variable)));
        Some(Expr::Dereference(Box::new(Expr::Cast(Type::Pointer(Arc::new(of.clone())), Box::new(address))), of.clone()))
    }

    /// `new T(…)`, or `new T { … }` if there is no constructor which only sets the fields
    fn construct(&mut self, of: &Type, values: Vec<(Arc<FieldRef>, bool, Expr)>) -> Expr {
        let code = self.context.code;
        if code.is(of, "System", "Nullable`1")
            && let [(_, _, first), (_, _, second)] = values.as_slice()
        {
            let is_flag = |e: &Expr| matches!(e, Expr::Constant(Constant::Bool(true)));
            if is_flag(first) || is_flag(second) {
                let value = if is_flag(first) { second } else { first };
                let value = Expr::Cast(of.clone(), Box::new(value.clone()));
                return self.keep(value);
            }
        }
        if let Some(id) = code.definition(of) {
            let methods = &code.get(id).methods;
            for (index, method) in methods.iter().enumerate().filter(|(_, m)| &*m.name == ".ctor") {
                let count = method.parameters.len();
                if count == 0 || count > values.len() || !values[count..].iter().all(|v| v.1) {
                    continue;
                }
                let is_same = method.parameters.iter().zip(&values).all(|(parameter, (field, ..))| {
                    let (a, b) = (plain_name(&parameter.name), plain_name(&field.name));
                    parameter.parameter_type.substitute(of.arguments(), &[]) == field.field_type && (a == b || b == format!("{a}min"))
                });
                if is_same {
                    let id = MethodId { owner: id, index: index as u32 };
                    let method = crate::il::definition_ref(code, of.clone(), id, Vec::new());
                    let arguments = values.into_iter().take(count).map(|v| v.2).collect();
                    return self.keep(Expr::New(Arc::new(method), arguments, Vec::new()));
                }
            }
        }
        let method = MethodRef {
            owner: of.clone(),
            name: ".ctor".into(),
            id: None,
            arguments: Vec::new(),
            parameters: Vec::new(),
            result: Type::VOID,
            is_static: false,
            is_inferred: false,
        };
        let members = values.into_iter().filter(|v| !v.1).map(|(field, _, value)| Initializer::Member(field.name.clone(), value)).collect();
        self.keep(Expr::New(Arc::new(method), Vec::new(), members))
    }

    /// Puts a value into a new variable.
    pub fn keep(&mut self, value: Expr) -> Expr {
        let of = self.context.type_of(&value);
        self.keep_as(value, of)
    }

    /// Puts a value into a new variable of a type, so that it is only calculated once.
    pub fn keep_as(&mut self, value: Expr, of: Type) -> Expr {
        let value = self.simpler(value);
        let variable = self.variable(of);
        self.definitions.insert(variable, value.clone());
        self.statements.push(assignment(Expr::Variable(variable), value));
        Expr::Variable(variable)
    }

    /// The part of a structure which a variable was made for
    pub fn kept_part<'e>(&'e self, value: &'e Expr) -> &'e Expr {
        let Expr::Variable(variable) = value else { return value };
        let Some(definition @ Expr::Field(Some(inner), _)) = self.definitions.get(variable) else { return value };
        let mut source = &**inner;
        loop {
            // Fields of objects can change.
            if self.shape(&self.context.type_of(source)) != Shape::Struct {
                return value;
            }
            match source {
                Expr::Field(Some(inner), _) => source = inner,
                Expr::Variable(_) => return definition,
                _ => return value,
            }
        }
    }

    /// The bytes at a place in the stack
    pub fn read_stack(&self, state: &State, offset: i64, size: u32) -> Value {
        if let Some(slot) = state.stack.get(&offset).filter(|s| s.size == size) {
            return slot.value.clone();
        }
        let end = offset + i64::from(size);
        let mut parts = Vec::new();
        for (&start, slot) in state.stack.range(offset - 4096..end) {
            let stop = start + i64::from(slot.size);
            let (from, to) = (offset.max(start), end.min(stop));
            if from < to {
                let value = self.narrow(&slot.value, (from - start) as u32, (to - from) as u32);
                if value != Value::None {
                    parts.push(((from - offset) as u32, (to - from) as u32, value));
                }
            }
        }
        Self::joined(parts, size)
    }

    /// A value of a type at a place in the stack
    pub fn take_stack(&mut self, offset: i64, of: &Type) -> Lift<Expr> {
        let size = self.size_of(of).ok_or_else(|| gap("a value of an unknown size"))?;
        let value = self.read_stack(&self.state, offset, size);
        if value == Value::None {
            return Err(gap("a value in the stack which is not known"));
        }
        self.build(of, &vec![(0, size, value)])
    }

    /// Turns a value into an expression with a type.
    pub fn expect(&mut self, value: &Value, of: &Type) -> Lift<Expr> {
        let shape = self.shape(of);
        if let Value::Choice(choice) = value {
            let (condition, a, b) = (**choice).clone();
            let (a, b) = (self.expect(&a, of)?, self.expect(&b, of)?);
            return Ok(Expr::Conditional(Box::new(condition), Box::new(a), Box::new(b)));
        }
        match (shape, value) {
            (Shape::Struct, _) => {
                let size = self.size_of(of).ok_or_else(|| gap("a structure of an unknown size"))?;
                self.build(of, &vec![(0, size, value.clone())])
            }
            (_, Value::None) => Err(gap("a value which is not known")),
            (Shape::Integer(..) | Shape::Float(_), Value::Number(bits)) => {
                let primitive = match (self.context.code.enum_type(of), of) {
                    (Some(underlying), _) => {
                        let constant = constant_of(*bits, underlying).and_then(|c| c.as_i64()).ok_or_else(|| gap("a constant"))?;
                        return Ok(Expr::Enum(of.clone(), constant));
                    }
                    (None, Type::Primitive(primitive)) => *primitive,
                    _ => return Err(gap("a constant of an unknown type")),
                };
                let constant = Expr::Constant(constant_of(*bits, primitive).ok_or_else(|| gap("a constant"))?);
                Ok(match primitive {
                    Primitive::IntPtr | Primitive::UIntPtr if *bits == 0 => Expr::Default(of.clone()),
                    Primitive::IntPtr | Primitive::UIntPtr => Expr::Cast(of.clone(), Box::new(constant)),
                    _ => constant,
                })
            }
            (Shape::Object | Shape::Unknown, Value::Number(0)) => Ok(Expr::NULL),
            (Shape::Pointer, Value::Number(0)) => match of {
                Type::Reference(inner) => {
                    let pointer = Expr::Cast(Type::Pointer(inner.clone()), Box::new(Expr::NULL));
                    Ok(Expr::AddressOf(Box::new(Expr::Dereference(Box::new(pointer), (**inner).clone()))))
                }
                _ => Ok(Expr::NULL),
            },
            (Shape::Integer(..), Value::Known(Usage::Method(method))) => Ok(Expr::Delegate(Type::FunctionPointer, None, method.clone())),
            (Shape::Integer(..) | Shape::Float(_), Value::Parts(_) | Value::Part(..)) => {
                let size = shape.size().unwrap_or(0).into();
                match self.narrow(value, 0, size) {
                    inner @ (Value::Expr(_) | Value::Number(_)) => self.expect(&inner, of),
                    // Smaller values are extended with zeros.
                    Value::Parts(parts) if matches!(parts.as_slice(), [(0, _, Value::Expr(_))]) => self.expect(&parts[0].2, of),
                    Value::Parts(parts) => {
                        let number = self.join_number(&parts, size > 4)?;
                        self.expect(&Value::Expr(number), of)
                    }
                    _ => Err(gap("a number of several parts")),
                }
            }
            (Shape::Object, Value::Parts(parts)) if matches!(parts.as_slice(), [(0, 8, _)]) => self.expect(&parts[0].2, of),
            (Shape::Object, Value::Part(..)) if let inner @ Value::Expr(_) = self.narrow(value, 0, 8) => self.expect(&inner, of),
            (_, Value::Expr(value)) => self.convert_value(value, of, shape),
            (Shape::Pointer | Shape::Integer(8, _), Value::Place(place)) => Ok(match place {
                Expr::Dereference(pointer, _) => (**pointer).clone(),
                place => Expr::AddressOf(Box::new(place.clone())),
            }),
            (Shape::Pointer, Value::Address(_)) => {
                let element = match of {
                    Type::Reference(inner) | Type::Pointer(inner) => (**inner).clone(),
                    _ => return Err(gap("an address of an unknown type")),
                };
                let place = self.place(value, &element)?;
                self.expect(&Value::Place(place), of)
            }
            (Shape::Object, Value::Known(Usage::Type(of))) => Ok(Expr::TypeOf(of.clone())),
            (Shape::Object, Value::New(..)) => {
                let object = self.finish_new(value)?;
                Ok(object)
            }
            (Shape::Object, Value::Known(Usage::Text(text))) => Ok(Expr::Constant(Constant::String(text.to_string()))),
            (Shape::Integer(size, _), value) if is_distance(value) => {
                let number = self.integer_from(value, size == 8)?;
                self.convert_value(&number, of, shape)
            }
            _ => Err(gap(&format!("{} as {shape:?}", describe(value)))),
        }
    }

    fn convert_value(&mut self, value: &Expr, of: &Type, shape: Shape) -> Lift<Expr> {
        let from = self.context.type_of(value);
        if from == *of {
            return Ok(value.clone());
        }
        let actual = self.shape(&from);
        match (actual, shape) {
            (Shape::Integer(..), Shape::Integer(..)) => {
                if let (Type::Primitive(p), true) = (of, matches!(from, Type::Primitive(_)))
                    && !matches!(p, Primitive::Bool | Primitive::Char)
                    && from != Type::Primitive(Primitive::Bool)
                {
                    return Ok(self.context.convert(value.clone(), *p, matches!(actual, Shape::Integer(_, false))));
                }
                Ok(self.context.coerce(value.clone(), of))
            }
            (Shape::Float(a), Shape::Float(b)) if a == b => Ok(value.clone()),
            (Shape::Object | Shape::Unknown, Shape::Object | Shape::Unknown) => Ok(self.context.coerce(value.clone(), of)),
            (Shape::Pointer, Shape::Pointer) => Ok(value.clone()),
            (Shape::Pointer, Shape::Integer(8, _)) | (Shape::Integer(8, _), Shape::Pointer) => Ok(self.context.coerce(value.clone(), of)),
            (Shape::Float(4), Shape::Integer(4, _)) => self.reinterpret(value, "SingleToInt32Bits", of),
            (Shape::Integer(4, _), Shape::Float(4)) => self.reinterpret(value, "Int32BitsToSingle", of),
            (Shape::Float(8), Shape::Integer(8, _)) => self.reinterpret(value, "DoubleToInt64Bits", of),
            (Shape::Integer(8, _), Shape::Float(8)) => self.reinterpret(value, "Int64BitsToDouble", of),
            (Shape::Struct, _) if let Some(only) = self.only_field(value) => self.convert_value(&only, of, shape),
            _ => Err(gap(&format!("a value of the type {actual:?} as {shape:?}"))),
        }
    }

    /// The field of a structure which has only one, because registers do not show the difference
    pub fn only_field(&self, value: &Expr) -> Option<Expr> {
        let of = self.context.type_of(value);
        if self.shape(&of) != Shape::Struct {
            return None;
        }
        let size = self.size_of(&of).filter(|size| *size <= 8)?;
        self.inner_field(value, &of, 0, size)
    }

    fn reinterpret(&mut self, value: &Expr, name: &str, of: &Type) -> Lift<Expr> {
        let code = self.context.code;
        let owner = code.find(None, "System", "BitConverter").ok_or_else(|| gap("the bits of a number"))?;
        let index = code.get(owner).methods.iter().position(|m| &*m.name == name).ok_or_else(|| gap("the bits of a number"))?;
        let method = self.program.instance_method(MethodId { owner, index: index as u32 }, &[], Vec::new());
        let argument = self.context.coerce(value.clone(), &method.parameters[0]);
        let result = self.keep(Expr::Call(None, Arc::new(method), vec![argument]));
        Ok(self.context.coerce(result, of))
    }

    /// The parts which are passed in registers for floating point numbers
    pub fn leaves(&self, of: &Type) -> Vec<Leaf> {
        self.layout(of).and_then(|l| l.leaves.clone()).unwrap_or_default()
    }
}

/// What kind of value this is, for the texts about parts which could not be read
pub fn describe(value: &Value) -> &'static str {
    match value {
        Value::None => "something unknown",
        Value::Number(_) => "a number",
        Value::Expr(_) => "a value",
        Value::Part(..) => "a structure",
        Value::Parts(_) => "several values",
        Value::Stack(_) => "an address in the stack",
        Value::Place(_) | Value::Address(_) => "an address",
        Value::Literal(..) | Value::Behind(_) => "the place of a constant",
        Value::Known(Usage::Class(_)) => "a class",
        Value::Known(Usage::Type(_)) => "a type",
        Value::Known(Usage::Method(_)) => "a method",
        Value::Known(Usage::Field(_)) => "a field",
        Value::Known(Usage::Text(_)) => "a text",
        Value::Statics(_) => "static fields",
        Value::ClassOf(_) => "the class of an object",
        Value::Unwound | Value::Wrapper | Value::NewWrapper | Value::ClauseTest(_) => "an exception",
        Value::ElementOf(_) | Value::Depth(_) | Value::Parents(_) | Value::ParentAt(..) => "a part of a class",
        Value::Virtual(..) | Value::Interface(..) | Value::InterfaceMethod(..) | Value::GenericVirtual(..) => "a virtual method",
        Value::Delegate(..) => "a part of a delegate",
        Value::Generic(_) => "data for generic code",
        Value::New(..) => "an object without a constructor",
        Value::StoreCheck => "a check",
        Value::ThreadPointer | Value::Guard => "data of the thread",
        Value::DefaultClasses => "the table of classes",
        Value::Choice(_) => "one of two values",
        Value::Product(_) => "the upper half of a product",
    }
}
