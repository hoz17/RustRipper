//! Reads and writes fields, elements, variables and the tables of the program.

use std::sync::Arc;

use super::decoder::*;
use super::layout::Shape;
use super::lifter::{Lift, Lifter, Pending, gap};
use super::program::{HEADER, Usage, class};
use super::structs::{Pieces, describe};
use super::value::*;
use super::walks::is_distance;
use crate::ast::*;
use crate::decompile::flow::assignment;
use crate::model::*;

pub const ARRAY_LENGTH: i64 = 0x18;
pub const ARRAY_DATA: i64 = 0x20;
const STRING_LENGTH: i64 = 0x10;
const STRING_DATA: i64 = 0x14;
/// Bits which are set if a class has a static constructor
const CLASS_BITS: [i64; 3] = [0x132, 0x133, 0x135];
const CLASS_DEPTH: i64 = 0x130;
const CLASS_PARENTS: i64 = 0xc8;
const GUARD: i64 = 0x28;
mod method {
    pub const CODE: i64 = 0x8;
    pub const CLASS: i64 = 0x20;
    pub const GENERIC_DATA: i64 = 0x38;
    pub const SLOT: i64 = 0x50;
}
/// Structures which are larger are not read as a whole.
const MAX_WHOLE: u32 = 64;

/// Some bytes of a variable, field or element
#[derive(Clone, Debug)]
pub struct Region {
    pub place: Expr,
    pub of: Type,
    pub offset: u32,
}

/// What two places have in common if they can be the same
#[derive(PartialEq)]
enum Root<'e> {
    Field(Option<(TypeId, u32)>),
    Elements,
    Variable(&'e Expr),
    Anything,
}

fn root<'e>(lifter: &Lifter, place: &'e Expr) -> Root<'e> {
    match place {
        Expr::Field(Some(object), field) => {
            if lifter.context.code.is_value_type(&lifter.context.type_of(object)) {
                root(lifter, object)
            } else {
                Root::Field(field.id)
            }
        }
        Expr::Field(None, field) => Root::Field(field.id),
        Expr::Element(..) => Root::Elements,
        Expr::Variable(_) => Root::Variable(place),
        _ => Root::Anything,
    }
}

impl Lifter<'_, '_> {
    /// Whether a change of one place can change the other
    fn may_be_same(&self, a: &Expr, b: &Expr) -> bool {
        let (a, b) = (root(self, a), root(self, b));
        a == Root::Anything || b == Root::Anything || a == b
    }

    /// Runs an instruction which reads the memory.
    pub fn load(&mut self, op: &Op) -> Lift<()> {
        let &Op::Load { size, signed, d, second, base, place } = op else { return Ok(()) };
        let (address, after) = self.address_of(base, place)?;
        self.is_float = d >= V0;
        let first = self.load_bytes(&address, size.into(), signed)?;
        let next = match second {
            Some(_) => Some(self.load_bytes(&address.moved(size.into()), size.into(), signed)?),
            None => None,
        };
        self.state.set(d, first);
        if let (Some(second), Some(value)) = (second, next) {
            self.state.set(second, value);
        }
        if let Some(after) = after {
            self.state.set(base, after);
        }
        Ok(())
    }

    /// Runs an instruction which writes the memory.
    pub fn store(&mut self, op: &Op) -> Lift<()> {
        let &Op::Store { size, d, second, base, place } = op else { return Ok(()) };
        let (address, after) = self.address_of(base, place)?;
        self.is_float = d >= V0;
        let first = self.state.get(d).clone();
        let next = second.map(|s| self.state.get(s).clone());
        self.store_bytes(&address, size.into(), first)?;
        if let Some(next) = next {
            self.store_bytes(&address.moved(size.into()), size.into(), next)?;
        }
        if let Some(after) = after {
            self.state.set(base, after);
        }
        Ok(())
    }

    /// The address of an access, and the new value of the register if it is changed
    fn address_of(&mut self, base: Reg, place: Place) -> Lift<(Value, Option<Value>)> {
        let start = self.state.get(base).clone();
        Ok(match place {
            Place::Offset(offset) => (start.moved(offset), None),
            Place::Before(offset) => (start.moved(offset), Some(start.moved(offset))),
            Place::After(offset) => (start.clone(), Some(start.moved(offset))),
            Place::Index(index) => {
                let index = self.operand(index, true)?;
                (self.add(&start, &index)?, None)
            }
        })
    }

    /// Adds a number to an address.
    pub fn add(&mut self, a: &Value, b: &Value) -> Lift<Value> {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => return Ok(Value::Number(x.wrapping_add(*y))),
            (a, Value::Number(by)) if !matches!(a, Value::Expr(e) if self.is_number(e)) => return Ok(a.moved(*by)),
            (Value::Number(by), b) if !matches!(b, Value::Expr(e) if self.is_number(e)) => return Ok(b.moved(*by)),
            _ => {}
        }
        if (is_distance(a) || is_distance(b))
            && let Some(sum) = self.add_distance(a, b)?
        {
            return Ok(sum);
        }
        let (address, number) = match (a, b) {
            (Value::Expr(e), _) if self.is_number(e) => (b, a),
            _ => (a, b),
        };
        let Value::Expr(number) = number else { return Err(gap("the sum of two addresses")) };
        if !self.is_number(number) {
            return Err(gap("the sum of two addresses"));
        }
        if *address == Value::None {
            return Err(gap("an address which is not known"));
        }
        let (base, offset, index) = address.location();
        let (number, scale, more) = self.factors(number);
        let index = match index {
            None => (number, scale),
            Some((first, other)) if other == scale => {
                let sum = self.context.binary(BinaryOp::Add, false, first, number);
                (self.keep(sum), scale)
            }
            Some(_) => return Err(gap("an address with several indexes")),
        };
        Ok(Value::Address(Box::new(Address { base, offset: offset + more, index: Some(index) })))
    }

    /// Something behind a pointer whose type says nothing about it, or behind a number
    fn raw_region(&mut self, address: &Value, size: u32) -> Lift<Option<Region>> {
        let (base, offset, index) = address.location();
        let pointer = match base {
            Value::Expr(pointer) => pointer,
            Value::Place(Expr::Dereference(pointer, Type::VOID)) => *pointer,
            _ => return Ok(None),
        };
        let of = self.context.type_of(&pointer);
        let is_raw = matches!(self.shape(&of), Shape::Integer(8, _)) || of == Type::Pointer(Arc::new(Type::VOID));
        let element = Type::Primitive(match (size, self.is_float) {
            (4, true) => Primitive::F32,
            (8, true) => Primitive::F64,
            (1, _) => Primitive::U8,
            (2, _) => Primitive::U16,
            (4, _) => Primitive::I32,
            (8, _) => Primitive::I64,
            _ => return Ok(None),
        });
        if !is_raw {
            return Ok(None);
        }
        let cast = |of: &Type, value: Expr| Expr::Cast(Type::Pointer(Arc::new(of.clone())), Box::new(value));
        let size = i64::from(size);
        let stride = index.as_ref().map_or(0, |i| i.1);
        let place = if offset == 0 && index.is_none() {
            Expr::Dereference(Box::new(cast(&element, pointer)), element.clone())
        } else if offset % size == 0 && stride % size == 0 {
            let (index, _) = self.element_index(offset, index, size)?;
            Expr::Element(Box::new(cast(&element, pointer)), vec![index])
        } else {
            let (index, _) = self.element_index(offset, index, 1)?;
            let bytes = cast(&Type::Primitive(Primitive::U8), pointer);
            let sum = Expr::Binary(BinaryOp::Add, Box::new(bytes), Box::new(index));
            Expr::Dereference(Box::new(cast(&element, sum)), element.clone())
        };
        Ok(Some(Region { place, of: element, offset: 0 }))
    }

    pub fn is_number(&self, value: &Expr) -> bool {
        matches!(self.shape(&self.context.type_of(value)), Shape::Integer(..))
    }

    /// A number as `a * scale + offset`
    pub fn factors(&self, value: &Expr) -> (Expr, i64, i64) {
        let mut value = value.clone();
        let (mut scale, mut offset) = (1, 0);
        for _ in 0..8 {
            let inner = match &value {
                Expr::Cast(Type::Primitive(Primitive::I64 | Primitive::U64 | Primitive::U32 | Primitive::I32), inner)
                    if self.is_number(inner) =>
                {
                    (**inner).clone()
                }
                Expr::Variable(variable) => match self.definitions.get(variable) {
                    Some(Expr::Binary(BinaryOp::Multiply, a, b)) if b.as_int().is_some_and(|b| b > 0) => {
                        scale *= b.as_int().unwrap_or(1);
                        (**a).clone()
                    }
                    Some(Expr::Binary(BinaryOp::ShiftLeft, a, b)) if b.as_int().is_some_and(|b| (0..16).contains(&b)) => {
                        scale <<= b.as_int().unwrap_or(0);
                        (**a).clone()
                    }
                    Some(Expr::Binary(op @ (BinaryOp::Add | BinaryOp::Subtract), a, b)) if scale > 1 && b.as_int().is_some() => {
                        let more = b.as_int().unwrap_or(0) * scale;
                        offset += if *op == BinaryOp::Add { more } else { -more };
                        (**a).clone()
                    }
                    Some(Expr::Cast(Type::Primitive(Primitive::I64 | Primitive::U64), inner)) if self.is_number(inner) => (**inner).clone(),
                    _ => break,
                },
                _ => break,
            };
            value = inner;
        }
        (value, scale, offset)
    }

    /// The variable, field or element at an address, and which of its bytes
    pub fn region(&mut self, address: &Value) -> Lift<Region> {
        let (base, offset, index) = address.location();
        match &base {
            Value::Expr(object) => {
                let mut of = self.context.type_of(object);
                let mut object = object.clone();
                if let Some((_, known)) = self.state.facts.iter().find(|(value, _)| *value == object) {
                    if self.context.code.is_value_type(known) {
                        let known = known.clone();
                        let place = Expr::Cast(known.clone(), Box::new(object));
                        return Ok(Region { place, of: known, offset: distance(offset - i64::from(HEADER))? });
                    }
                    if !matches!(of, Type::Array(_)) || matches!(known, Type::Array(_)) {
                        of = known.clone();
                        object = Expr::Cast(of.clone(), Box::new(object));
                    }
                }
                if let Type::Array(element) = &of {
                    let size = i64::from(self.size_of(element).ok_or_else(|| gap("an array of an unknown type"))?);
                    let (index, rest) = self.element_index(offset - ARRAY_DATA, index, size)?;
                    let place = Expr::Element(Box::new(object), vec![index]);
                    return Ok(Region { place, of: (**element).clone(), offset: rest });
                }
                if index.is_some() {
                    return Err(gap(&format!("an index in {}", self.name_of(&of))));
                }
                // Compilers join the code for classes which have their fields at the same places.
                if distance(offset).is_ok_and(|offset| self.program.field_at(&of, offset).is_none())
                    && let Some((_, block)) = self.state.lost.iter().find(|(lost, _)| *lost == object)
                {
                    self.mixed.insert(self.flow.code[self.flow.blocks[*block].start].address);
                }
                let offset = distance(offset)?;
                let (start, field) =
                    self.program.field_at(&of, offset).ok_or_else(|| gap(&format!("no field at 0x{offset:x} of {}", self.name_of(&of))))?;
                Ok(Region { of: field.field_type.clone(), place: Expr::Field(Some(Box::new(object)), field), offset: offset - start })
            }
            Value::Place(place) => {
                let of = self.context.type_of(place);
                let size = i64::from(self.size_of(&of).ok_or_else(|| gap("a reference to an unknown type"))?);
                if index.is_some() || offset < 0 || offset >= size {
                    let (index, rest) = self.element_index(offset, index, size)?;
                    let place = match place {
                        Expr::Dereference(pointer, _) if matches!(self.context.type_of(pointer), Type::Pointer(_)) => {
                            Expr::Element(pointer.clone(), vec![index])
                        }
                        Expr::Element(array, first) if first.len() == 1 => {
                            let index = self.context.binary(BinaryOp::Add, false, first[0].clone(), index);
                            Expr::Element(array.clone(), vec![index])
                        }
                        _ => return Err(gap("an index of a reference")),
                    };
                    return Ok(Region { place, of, offset: rest });
                }
                Ok(Region { place: place.clone(), of, offset: offset as u32 })
            }
            Value::Statics(of) => {
                if index.is_some() {
                    return Err(gap("an index of static fields"));
                }
                let offset = distance(offset)?;
                let (start, field) = self
                    .program
                    .static_field_at(of, offset)
                    .ok_or_else(|| gap(&format!("no static field at 0x{offset:x} of {}", self.name_of(of))))?;
                Ok(Region { of: field.field_type.clone(), place: Expr::Field(None, field), offset: offset - start })
            }
            Value::None => Err(gap("an address which is not known")),
            other => Err(gap(&format!("an access through {}", describe(other)))),
        }
    }

    pub fn name_of(&self, of: &Type) -> String {
        match self.context.code.name_of(of) {
            Some((namespace, name)) if !namespace.is_empty() => format!("{namespace}.{name}"),
            Some((_, name)) => name.to_owned(),
            None => format!("{of:?}").chars().take(40).collect(),
        }
    }

    fn element_index(&mut self, offset: i64, index: Option<(Expr, i64)>, size: i64) -> Lift<(Expr, u32)> {
        let (number, rest) = (offset.div_euclid(size), offset.rem_euclid(size) as u32);
        let index = match index {
            None => Expr::int(i32::try_from(number).map_err(|_| gap("an index which is too large"))?),
            Some((value, scale)) if scale % size == 0 => {
                let value = self.context.index(value);
                let value = if scale == size {
                    value
                } else {
                    self.context.binary(BinaryOp::Multiply, false, value, Expr::int((scale / size) as i32))
                };
                match number {
                    0 => value,
                    number => self.context.binary(BinaryOp::Add, false, value, Expr::int(number as i32)),
                }
            }
            Some((value, scale)) => {
                if scale == 1 {
                    self.count_elements(&value, size);
                }
                return Err(gap(&format!("an index of {scale} bytes for elements of {size}")));
            }
        };
        Ok((index, rest))
    }

    /// Goes into the fields of a structure, if they contain all of the bytes.
    fn enter_fields(&self, mut region: Region, size: u32, is_small: bool) -> Region {
        for _ in 0..12 {
            if self.shape(&region.of) != Shape::Struct {
                break;
            }
            let Some(layout) = self.layout(&region.of) else { break };
            if is_small && layout.size <= MAX_WHOLE && layout.leaves.is_some() {
                break;
            }
            let found = layout.fields.iter().find_map(|(start, field)| {
                let length = self.size_of(&field.field_type)?;
                (*start <= region.offset && region.offset + size <= start + length).then(|| (*start, field.clone()))
            });
            let Some((start, field)) = found else { break };
            region = Region {
                of: field.field_type.clone(),
                place: Expr::Field(Some(Box::new(region.place)), field),
                offset: region.offset - start,
            };
        }
        region
    }

    /// The variable, field or element with a type at an address
    pub fn place(&mut self, address: &Value, of: &Type) -> Lift<Expr> {
        if let Value::Place(place) = address
            && self.context.type_of(place) == *of
        {
            return Ok(place.clone());
        }
        let mut region = self.region(address)?;
        for _ in 0..12 {
            if region.offset == 0 && (region.of == *of || self.shape(&region.of) != Shape::Struct) {
                break;
            }
            let Some(layout) = self.layout(&region.of) else { break };
            let found = layout.fields.iter().rev().find(|(start, _)| *start <= region.offset).cloned();
            let Some((start, field)) = found else { break };
            region = Region {
                of: field.field_type.clone(),
                place: Expr::Field(Some(Box::new(region.place)), field),
                offset: region.offset - start,
            };
        }
        let (actual, wanted) = (self.shape(&region.of), self.shape(of));
        if region.offset != 0 || region.of != *of && (actual != wanted || actual == Shape::Struct) {
            return Err(gap(&format!("a reference to {} in {}", self.name_of(of), self.name_of(&region.of))));
        }
        Ok(region.place)
    }

    pub fn load_bytes(&mut self, address: &Value, size: u32, signed: Option<bool>) -> Lift<Value> {
        let value = match address {
            Value::Stack(offset) => {
                let value = self.read_stack(&self.state, *offset, size);
                // The old values of registers are restored at the end.
                if value == Value::None {
                    return Ok(value);
                }
                self.keep_part(value)
            }
            Value::Number(address) => self.load_global(*address as u64, size)?,
            Value::Choice(choice) if size == 8 => {
                let (condition, a, b) = (**choice).clone();
                let (a, b) = (self.load_bytes(&a, size, signed)?, self.load_bytes(&b, size, signed)?);
                self.choose(condition, a, b)?
            }
            _ if let Some((condition, a, b)) = self.two_places(address) => {
                let (a, b) = (self.load_bytes(&a, size, None)?, self.load_bytes(&b, size, None)?);
                self.choose(condition, a, b)?
            }
            _ => match self.load_runtime(address, size)? {
                Some(value) => return Ok(value),
                None => self.load_memory(address, size)?,
            },
        };
        Ok(self.extend(value, size, signed))
    }

    /// The two addresses if a condition decides between two fields of an object: `is_first ? a.x : a.y`.
    fn two_places(&self, address: &Value) -> Option<(Expr, Value, Value)> {
        let (base, offset, Some((index, scale))) = address.location() else { return None };
        match &base {
            Value::Expr(object) if !matches!(self.known_type(object), Type::Array(_)) => {}
            Value::Statics(_) => {}
            _ => return None,
        }
        let mut index = &index;
        let (condition, a, b) = loop {
            index = match index {
                Expr::Cast(Type::Primitive(_), inner) => inner,
                Expr::Variable(variable) => self.definitions.get(variable)?,
                Expr::Conditional(condition, a, b) => break (condition, a.as_int()?, b.as_int()?),
                _ => return None,
            };
        };
        Some(((**condition).clone(), base.moved(offset + a * scale), base.moved(offset + b * scale)))
    }

    /// Objects in structures are kept in variables, because they are often used several times.
    fn keep_part(&mut self, value: Value) -> Value {
        match value {
            Value::Expr(part @ Expr::Field(..)) if self.shape(&self.context.type_of(&part)) == Shape::Object => {
                Value::Expr(self.keep(part))
            }
            other => other,
        }
    }

    /// Changes a small number like the processor does it when it is loaded.
    fn extend(&mut self, value: Value, size: u32, signed: Option<bool>) -> Value {
        match value {
            Value::Number(number) if size < 8 => {
                let unused = 64 - size * 8;
                let extended = number << unused >> unused;
                Value::Number(match signed {
                    None => number,
                    Some(true) => extended,
                    Some(false) => i64::from(extended as i32 as u32),
                })
            }
            Value::Expr(value) if size <= 2 => {
                let of = self.context.type_of(&value);
                let Shape::Integer(actual, has_sign) = self.shape(&of) else { return Value::Expr(value) };
                if u32::from(actual) != size || has_sign == signed.is_some() {
                    return Value::Expr(value);
                }
                let to = match (size, signed.is_some()) {
                    (1, true) => Primitive::I8,
                    (1, false) => Primitive::U8,
                    (_, true) => Primitive::I16,
                    (_, false) => Primitive::U16,
                };
                Value::Expr(self.context.convert(value, to, false))
            }
            Value::Expr(value) if signed == Some(true) && size == 4 => Value::Expr(self.context.convert(value, Primitive::I64, false)),
            other => other,
        }
    }

    fn load_global(&mut self, address: u64, size: u32) -> Lift<Value> {
        let program = self.program;
        if size == 8 {
            if let Some(usage) = program.usage(address) {
                return Ok(self.usage_value(usage));
            }
            if let Some((place, usage)) = program.usage_behind(address) {
                return Ok(Value::Literal(place, usage));
            }
            if program.helpers.default_classes.is_some_and(|table| program.il2cpp.binary.u64(address) == Ok(table)) {
                return Ok(Value::DefaultClasses);
            }
        }
        // Whether the metadata for a method was loaded
        if size == 1 {
            return Ok(Value::Number(1));
        }
        let bytes = program.il2cpp.binary.bytes(address, size as usize).map_err(|_| gap("a global variable"))?;
        let word = |bytes: &[u8]| {
            let mut all = [0; 8];
            all[..bytes.len()].copy_from_slice(bytes);
            Value::Number(i64::from_le_bytes(all))
        };
        if size <= 8 {
            return Ok(word(&bytes));
        }
        let parts = bytes.chunks(4).enumerate().map(|(i, b)| (i as u32 * 4, 4, word(b))).collect();
        Ok(Self::joined(parts, size))
    }

    /// What a register contains after an entry of the metadata was loaded.
    pub fn usage_value(&self, usage: Usage) -> Value {
        match usage {
            Usage::Text(text) => Value::text(&text),
            other => Value::Known(other),
        }
    }

    /// Reads the tables which describe classes and methods. Gives nothing for everything else.
    fn load_runtime(&mut self, address: &Value, size: u32) -> Lift<Option<Value>> {
        let (base, offset, index) = address.location();
        let unknown = |name: &str| Err(gap(&format!("{name} at 0x{offset:x}")));
        if index.is_some() {
            return Ok(None);
        }
        Ok(Some(match &base {
            Value::Literal(_, usage) if offset == 0 && size == 8 => self.usage_value(usage.clone()),
            Value::Behind(text) if offset == 0 && size == 8 => Value::Expr(text.clone()),
            Value::DefaultClasses => match super::helpers::default_type(self.context.code, offset) {
                Some(of) => Value::Known(Usage::Class(of)),
                None => return unknown("an unknown class in the table"),
            },
            Value::ThreadPointer if offset == GUARD => Value::Guard,
            Value::Known(Usage::Class(of)) => match offset {
                class::STATIC_FIELDS => Value::Statics(of.clone()),
                class::GENERIC_DATA => Value::Generic(GenericSource::Class(of.clone())),
                class::ELEMENT => Value::ElementOf(Box::new(base.clone())),
                CLASS_DEPTH if size == 1 => Value::Depth(Box::new(base.clone())),
                CLASS_PARENTS => Value::Parents(Box::new(base.clone())),
                _ if class::IS_READY.contains(&offset) => Value::Number(1),
                _ if CLASS_BITS.contains(&offset) => Value::Number(0xff),
                _ => return unknown("a part of a class"),
            },
            Value::Known(Usage::Method(of)) => match offset {
                method::CODE => base.clone(),
                method::CLASS => Value::Known(Usage::Class(of.owner.clone())),
                method::GENERIC_DATA => Value::Generic(GenericSource::Method(of.clone())),
                method::SLOT => Value::Number(of.id.and_then(|id| self.program.slot(id)).map_or(0xffff, i64::from)),
                _ => return unknown("a part of a method"),
            },
            Value::Generic(source) if offset >= 0 && offset % 8 == 0 => {
                let index = (offset / 8) as u32;
                let found = match source {
                    GenericSource::Class(of) => {
                        let id = self.context.code.definition(of).ok_or_else(|| gap("data for generic code"))?;
                        self.program.generic_value(id, None, index, of.arguments(), &[])
                    }
                    GenericSource::Method(of) => {
                        let id = of.id.ok_or_else(|| gap("data for generic code"))?;
                        self.program.generic_value(id.owner, Some(id.index), index, of.owner.arguments(), &of.arguments)
                    }
                };
                self.usage_value(found.ok_or_else(|| gap("an unknown entry of the data for generic code"))?)
            }
            Value::Wrapper if offset == 0 && size == 8 => Value::Expr(Expr::Variable(self.exception())),
            Value::ClassOf(object) => {
                let row = offset - self.program.vtable;
                match offset {
                    class::ELEMENT => Value::ElementOf(Box::new(base.clone())),
                    class::GENERIC_DATA if *object == Expr::This && !self.context.owner.arguments().is_empty() => {
                        Value::Generic(GenericSource::Class(self.context.owner.clone()))
                    }
                    CLASS_DEPTH if size == 1 => Value::Depth(Box::new(base.clone())),
                    CLASS_PARENTS => Value::Parents(Box::new(base.clone())),
                    // Without interfaces, the function which finds the method is called.
                    _ if offset == self.program.helpers.interface_count && size == 2 => Value::ZERO,
                    _ if row >= 0 && size == 8 => Value::Virtual(object.clone(), (row / 16) as u16, row % 16 == 8),
                    _ => return unknown("a part of the class of an object"),
                }
            }
            Value::ParentAt(..) if offset == -8 => base.clone(),
            Value::ParentAt(..) | Value::Parents(_) => return Err(gap("the classes from which a class is derived")),
            Value::Interface(object, of, slot) if size == 8 && matches!(offset, 0 | 8) => {
                Value::InterfaceMethod(object.clone(), of.clone(), *slot, offset == 8)
            }
            Value::GenericVirtual(object, method, false) if offset == method::CODE => {
                Value::GenericVirtual(object.clone(), method.clone(), true)
            }
            Value::Expr(object) => {
                let of = self.context.type_of(object);
                if !matches!(self.shape(&of), Shape::Object | Shape::Unknown) {
                    return Ok(None);
                }
                if offset == 0 && size == 8 {
                    return Ok(Some(Value::ClassOf(object.clone())));
                }
                match &of {
                    Type::Array(_) if offset == ARRAY_LENGTH => {
                        let length = self.keep(Expr::Length(Box::new(object.clone())));
                        return Ok(Some(Value::Expr(length)));
                    }
                    _ if of == Type::STRING && offset == STRING_LENGTH && size == 4 => {
                        let method = self.find_method(&of, "get_Length", 0).ok_or_else(|| gap("the length of a text"))?;
                        let length = self.keep(Expr::Property(Some(Box::new(object.clone())), method, Vec::new()));
                        return Ok(Some(Value::Expr(length)));
                    }
                    _ => {}
                }
                if self.context.code.inherits(&of, "System", "MulticastDelegate") || self.context.code.is(&of, "System", "Delegate") {
                    let name = self.program.field_at(&of, distance(offset)?).map(|(_, f)| f.name.clone());
                    match name.as_deref() {
                        Some("invoke_impl") => return Ok(Some(Value::Delegate(object.clone(), DelegatePart::Code))),
                        Some("method_code") => return Ok(Some(Value::Delegate(object.clone(), DelegatePart::Target))),
                        Some("method") => return Ok(Some(Value::Delegate(object.clone(), DelegatePart::Method))),
                        _ => {}
                    }
                }
                return Ok(None);
            }
            _ => return Ok(None),
        }))
    }

    pub fn find_method(&self, of: &Type, name: &str, count: usize) -> Option<Arc<MethodRef>> {
        let id = self.context.code.definition(of)?;
        let methods = &self.context.code.get(id).methods;
        let index = methods.iter().position(|m| &*m.name == name && m.parameters.len() == count)?;
        let id = MethodId { owner: id, index: index as u32 };
        Some(Arc::new(self.program.instance_method(id, of.arguments(), Vec::new())))
    }

    fn load_memory(&mut self, address: &Value, size: u32) -> Lift<Value> {
        let (base, offset, index) = address.location();
        // The characters of a text
        if let (Value::Expr(text), Some((position, 2)), 2) = (&base, &index, size)
            && self.context.type_of(text) == Type::STRING
        {
            let get = self.find_method(&Type::STRING, "get_Chars", 1).ok_or_else(|| gap("a character of a text"))?;
            let (position, _) = self.element_index(offset - STRING_DATA, Some((position.clone(), 2)), 2)?;
            return Ok(Value::Expr(self.keep(Expr::Property(Some(Box::new(text.clone())), get, vec![position]))));
        }
        if let Some(region) = self.raw_region(address, size)? {
            return self.load_region(region, size);
        }
        let mut parts: Pieces = Vec::new();
        let mut done = 0;
        while done < size {
            let region = match self.region(&address.moved(done.into())) {
                Ok(region) => region,
                // Bytes between two fields
                Err(_) if done > 0 => {
                    done += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let total = self.size_of(&region.of).ok_or_else(|| gap("a field of an unknown type"))?;
            let count = total.checked_sub(region.offset).filter(|c| *c > 0).ok_or_else(|| gap("bytes behind a value"))?.min(size - done);
            let value = self.load_region(region, count)?;
            parts.push((done, count, value));
            done += count;
        }
        Ok(Self::joined(parts, size))
    }

    fn load_region(&mut self, region: Region, size: u32) -> Lift<Value> {
        let region = self.enter_fields(region, size, true);
        if self.pending.as_ref().is_some_and(|p| self.may_be_same(&p.place, &region.place)) {
            self.flush();
        }
        if self.shape(&region.of) == Shape::Struct {
            let whole = match self.wholes.iter().find(|(place, _)| *place == region.place) {
                Some((_, whole)) => whole.clone(),
                None => {
                    let whole = self.keep_as(region.place.clone(), region.of.clone());
                    self.wholes.push((region.place.clone(), whole.clone()));
                    whole
                }
            };
            let value = self.part(&Arc::new((whole, region.of.clone())), region.offset, size);
            return if value == Value::None { Err(gap("a part of a structure")) } else { Ok(value) };
        }
        let value = Value::Expr(self.keep_as(region.place, region.of.clone()));
        let value = match self.shape(&region.of) {
            Shape::Pointer => {
                let Value::Expr(inner) = &value else { return Ok(value) };
                self.pointer(inner.clone(), &region.of)
            }
            _ => value,
        };
        match self.narrow(&value, region.offset, size) {
            Value::None => Err(gap("a part of a number")),
            value => Ok(value),
        }
    }

    pub fn store_bytes(&mut self, address: &Value, size: u32, value: Value) -> Lift<()> {
        match address {
            Value::NewWrapper => return Ok(()),
            Value::Stack(offset) => {
                self.write_stack(*offset, size, value);
                return Ok(());
            }
            // Whether the metadata for a method was loaded, and functions of the engine
            Value::Number(_) if size == 1 || matches!(value, Value::Known(_)) => return Ok(()),
            Value::Number(_) => return Err(gap("a change of a global variable")),
            _ => {}
        }
        let (base, offset, index) = address.location();
        // The list of the exceptions which are handled at the moment, with their count as the index
        if let (Value::Stack(_), Some(_), Value::Expr(exception)) = (&base, &index, &value)
            && self.context.code.inherits(&self.context.type_of(exception), "System", "Exception")
        {
            return Ok(());
        }
        if let Value::New(..) = base {
            let object = self.finish_new(&base)?;
            let address = Value::Expr(object).moved(offset);
            if index.is_some() {
                return Err(gap("an index of a new object"));
            }
            return self.store_bytes(&address, size, value);
        }
        if let Some(region) = self.raw_region(address, size)? {
            return self.store_region(region, size, value);
        }
        let mut done = 0;
        while done < size {
            let region = match self.region(&address.moved(done.into())) {
                Ok(region) => region,
                Err(_) if done > 0 => {
                    done += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let total = self.size_of(&region.of).ok_or_else(|| gap("a field of an unknown type"))?;
            let count = total.checked_sub(region.offset).filter(|c| *c > 0).ok_or_else(|| gap("bytes behind a value"))?.min(size - done);
            let part = if done == 0 && count == size { value.clone() } else { self.narrow(&value, done, count) };
            if part == Value::None {
                return Err(gap("a stored value which is not known"));
            }
            self.store_region(region, count, part)?;
            done += count;
        }
        Ok(())
    }

    fn store_region(&mut self, region: Region, size: u32, value: Value) -> Lift<()> {
        let region = self.enter_fields(region, size, true);
        let region = if self.shape(&region.of) == Shape::Struct && self.layout(&region.of).is_some_and(|l| l.leaves.is_none()) {
            self.enter_fields(region, size, false)
        } else {
            region
        };
        self.wholes = std::mem::take(&mut self.wholes).into_iter().filter(|(place, _)| !self.may_be_same(place, &region.place)).collect();
        if self.shape(&region.of) != Shape::Struct {
            self.flush();
            let total = self.size_of(&region.of).unwrap_or(0);
            if region.offset != 0 || size != total {
                return Err(gap("a change of a part of a number"));
            }
            let value = self.expect(&value, &region.of)?;
            self.statements.push(assignment(region.place, value));
            return Ok(());
        }
        if self.pending.as_ref().is_some_and(|p| p.place != region.place) {
            self.flush();
        }
        let pending = self.pending.get_or_insert_with(|| Pending { place: region.place, of: region.of.clone(), pieces: Vec::new() });
        let (start, end) = (region.offset, region.offset + size);
        let is_free = pending.pieces.iter().all(|(o, s, _)| *o >= end || o + s <= start);
        if !is_free {
            let (place, of) = (pending.place.clone(), pending.of.clone());
            self.flush();
            self.pending = Some(Pending { place, of, pieces: Vec::new() });
        }
        let Some(pending) = &mut self.pending else { return Ok(()) };
        pending.pieces.push((start, size, value));
        let covered: u32 = pending.pieces.iter().map(|p| p.1).sum();
        if Some(covered) == self.size_of(&region.of) {
            self.flush();
        }
        Ok(())
    }

    /// Writes the values which were stored in a structure.
    pub fn flush(&mut self) {
        let Some(Pending { place, of, mut pieces }) = self.pending.take() else { return };
        pieces.sort_by_key(|p| p.0);
        let Some(layout) = self.layout(&of) else { return };
        let is_covered = |offset: u32, size: u32| {
            let end = offset + size;
            let covered: u32 = pieces.iter().map(|(o, s, _)| end.min(o + s).saturating_sub(offset.max(*o))).sum();
            covered >= size
        };
        let is_complete = match &layout.leaves {
            Some(leaves) => leaves.iter().all(|l| is_covered(l.offset, l.size.into())),
            None => is_covered(0, layout.size),
        };
        if is_complete && place != Expr::This {
            match self.build(&of, &pieces) {
                Ok(value) => {
                    self.statements.push(assignment(place, value));
                    return;
                }
                Err(error) => {
                    self.gaps.push((self.address, error.0.clone()));
                    self.statements.push(Stmt::Expr(Expr::Unknown(error.0.into(), Type::VOID, Vec::new())));
                    return;
                }
            }
        }
        for (offset, field) in &layout.fields {
            let Some(size) = self.size_of(&field.field_type) else { continue };
            let inner: Pieces = pieces
                .iter()
                .filter_map(|(start, count, value)| {
                    let (from, to) = ((*offset).max(*start), (offset + size).min(start + count));
                    (from < to).then(|| (from - offset, to - from, self.narrow(value, from - start, to - from)))
                })
                .collect();
            if inner.is_empty() {
                continue;
            }
            let target = Expr::Field(Some(Box::new(place.clone())), field.clone());
            if self.shape(&field.field_type) == Shape::Struct && !is_covered(*offset, size) {
                self.pending = Some(Pending { place: target, of: field.field_type.clone(), pieces: inner });
                self.flush();
                continue;
            }
            let value = match self.build(&field.field_type, &inner) {
                Ok(value) => value,
                Err(error) => {
                    self.gaps.push((self.address, error.0.clone()));
                    Expr::Unknown(error.0.into(), field.field_type.clone(), Vec::new())
                }
            };
            self.statements.push(assignment(target, value));
        }
    }

    /// Replaces bytes in the stack.
    pub fn write_stack(&mut self, offset: i64, size: u32, value: Value) {
        let end = offset + i64::from(size);
        let old: Vec<(i64, Slot)> = self
            .state
            .stack
            .range(offset - 4096..end)
            .filter(|(start, slot)| *start + i64::from(slot.size) > offset)
            .map(|(start, slot)| (*start, slot.clone()))
            .collect();
        for (start, slot) in old {
            self.state.stack.remove(&start);
            let stop = start + i64::from(slot.size);
            for (from, to) in [(start, offset), (end, stop)] {
                if from >= to {
                    continue;
                }
                let value = self.narrow(&slot.value, (from - start) as u32, (to - from) as u32);
                if value != Value::None {
                    self.state.stack.insert(from, Slot { size: (to - from) as u32, value });
                }
            }
        }
        if value == Value::None {
            return;
        }
        // Only the lowest bytes of a register are stored.
        let value = match self.narrow(&value, 0, size) {
            Value::None => value,
            value => value,
        };
        self.state.stack.insert(offset, Slot { size, value });
    }
}

fn distance(offset: i64) -> Lift<u32> {
    u32::try_from(offset).map_err(|_| gap("an address in front of an object"))
}
