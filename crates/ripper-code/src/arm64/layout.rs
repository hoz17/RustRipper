//! Where the fields of objects and structures are in the memory, and how values are passed to functions.

use std::sync::Arc;

use super::program::{HEADER, Program};
use crate::ast::FieldRef;
use crate::model::*;

/// How a value looks like for the processor
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Void,
    /// The size and whether there is a sign
    Integer(u8, bool),
    Float(u8),
    Object,
    /// Pointers and references to variables
    Pointer,
    Struct,
    Unknown,
}

impl Shape {
    /// The size of everything except structures
    pub fn size(self) -> Option<u8> {
        match self {
            Self::Integer(size, _) | Self::Float(size) => Some(size),
            Self::Object | Self::Pointer => Some(8),
            _ => None,
        }
    }
}

/// A part of a structure which is not a structure
#[derive(Clone, Debug, PartialEq)]
pub struct Leaf {
    pub offset: u32,
    pub size: u8,
    pub shape: Shape,
    /// The fields which lead to it
    pub path: Vec<Arc<FieldRef>>,
}

impl Leaf {
    pub fn field(&self) -> &FieldRef {
        self.path.last().expect("a part has a field")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Passing {
    /// Each part has its own register for floating point numbers.
    Floats(u8),
    /// One or two general registers
    Registers,
    /// The address of a copy
    Address,
}

/// The places of the fields of a type.
#[derive(Clone, Debug)]
pub struct Layout {
    /// The size of a value, or the end of the fields of an object with its header
    pub size: u32,
    pub alignment: u32,
    /// The own fields, sorted by their offsets
    pub fields: Vec<(u32, Arc<FieldRef>)>,
    pub statics: Vec<(u32, Arc<FieldRef>)>,
    /// The parts of a structure, if none is at the same place as another one
    pub leaves: Option<Vec<Leaf>>,
}

impl Layout {
    /// How a structure is given to a function: in registers or by its address.
    pub fn passing(&self) -> Passing {
        if let Some(leaves) = &self.leaves
            && let Some(Leaf { shape: Shape::Float(size), .. }) = leaves.first()
            && leaves.len() <= 4
            && self.size == leaves.len() as u32 * u32::from(*size)
            && leaves.iter().enumerate().all(|(i, l)| l.shape == Shape::Float(*size) && l.offset == i as u32 * u32::from(*size))
        {
            return Passing::Floats(*size);
        }
        if self.size <= 16 { Passing::Registers } else { Passing::Address }
    }
}

const MAX_DEPTH: u32 = 64;

fn align(value: u32, alignment: u32) -> u32 {
    value.div_ceil(alignment) * alignment
}

impl Program {
    pub fn shape(&self, of: &Type) -> Shape {
        match of {
            Type::Primitive(primitive) => match primitive {
                Primitive::Void => Shape::Void,
                Primitive::Bool | Primitive::U8 => Shape::Integer(1, false),
                Primitive::I8 => Shape::Integer(1, true),
                Primitive::Char | Primitive::U16 => Shape::Integer(2, false),
                Primitive::I16 => Shape::Integer(2, true),
                Primitive::I32 => Shape::Integer(4, true),
                Primitive::U32 => Shape::Integer(4, false),
                Primitive::I64 | Primitive::IntPtr => Shape::Integer(8, true),
                Primitive::U64 | Primitive::UIntPtr => Shape::Integer(8, false),
                Primitive::F32 => Shape::Float(4),
                Primitive::F64 => Shape::Float(8),
                Primitive::String | Primitive::Object => Shape::Object,
                Primitive::TypedReference => Shape::Struct,
            },
            Type::Class(_) | Type::Generic(_) => match self.code.enum_type(of) {
                Some(underlying) => self.shape(&Type::Primitive(underlying)),
                None if self.code.is_value_type(of) => Shape::Struct,
                None => Shape::Object,
            },
            Type::Array(_) | Type::Matrix(..) => Shape::Object,
            Type::Pointer(_) | Type::Reference(_) | Type::FunctionPointer => Shape::Pointer,
            // Generic code is that for reference types.
            Type::TypeParameter(_) | Type::MethodParameter(_) => Shape::Object,
            Type::Missing(_) => Shape::Unknown,
        }
    }

    pub fn size_of(&self, of: &Type) -> Option<u32> {
        match self.shape(of) {
            Shape::Struct => self.layout(of).map(|l| l.size),
            other => other.size().map(u32::from),
        }
    }

    pub fn layout(&self, of: &Type) -> Option<Arc<Layout>> {
        self.layout_at(of, 0, true)
    }

    /// Static fields can have the type in which they are, so their sizes are found without the static fields of
    /// that type. Such incomplete layouts are not kept, because other threads would use them.
    fn layout_at(&self, of: &Type, depth: u32, is_full: bool) -> Option<Arc<Layout>> {
        if let Some(known) = self.layouts.read().ok()?.get(of) {
            return known.clone();
        }
        if depth > MAX_DEPTH {
            return None;
        }
        let result = self.find_layout(of, depth, is_full).map(Arc::new);
        if is_full {
            self.layouts.write().ok()?.insert(of.clone(), result.clone());
        }
        result
    }

    fn measure(&self, of: &Type, depth: u32, is_full: bool) -> Option<(u32, u32)> {
        match self.shape(of) {
            Shape::Struct => self.layout_at(of, depth + 1, is_full).map(|l| (l.size, l.alignment)),
            other => other.size().map(|s| (s.into(), s.into())),
        }
    }

    fn find_layout(&self, of: &Type, depth: u32, is_full: bool) -> Option<Layout> {
        let id = self.code.definition(of)?;
        let definition = self.code.get(id);
        let is_value = self.code.is_value_type(of);
        if !matches!(definition.kind, Kind::Struct | Kind::Class | Kind::Delegate | Kind::Enum | Kind::Interface) {
            return None;
        }
        let is_generic = !of.arguments().is_empty();
        if is_generic != !definition.generic_parameters.is_empty() {
            return None;
        }
        let start = match self.code.parent(of) {
            _ if is_value => 0,
            None => HEADER,
            Some(parent) if parent == Type::OBJECT => HEADER,
            // The offsets of types without type arguments are known anyway.
            Some(parent) => self.layout_at(&parent, depth + 1, is_full).map(|l| l.size).or((!is_generic).then_some(HEADER))?,
        };
        let is_explicit = definition.flags & type_flags::EXPLICIT != 0;
        if is_generic && is_explicit {
            return None;
        }
        let mut result = Layout { size: start, alignment: 1, fields: Vec::new(), statics: Vec::new(), leaves: None };
        let mut static_end = 0;
        for (index, field) in definition.fields.iter().enumerate() {
            if field.flags & field_flags::CONSTANT != 0 {
                continue;
            }
            let reference = Arc::new(self.field(of, id, index as u32)?);
            let is_static = reference.is_static;
            if is_static && !is_full {
                continue;
            }
            let measure = match is_static {
                true if !is_generic => None,
                _ => self.measure(&reference.field_type, depth, is_full && !is_static),
            };
            let offset = if is_generic {
                // The offsets follow from the sizes of the types.
                if is_static && has_attribute(&self.code, &field.attributes, "ThreadStaticAttribute") {
                    continue;
                }
                let (size, alignment) = measure?;
                let end = if is_static { &mut static_end } else { &mut result.size };
                let offset = align(*end, alignment);
                *end = offset + size;
                offset
            } else {
                let offset = self.field_offset(id, index as u32)?;
                // Fields which each thread has on its own are somewhere else.
                let Ok(offset) = u32::try_from(offset) else { continue };
                if is_value && !is_static { offset.checked_sub(HEADER)? } else { offset }
            };
            if is_static {
                result.statics.push((offset, reference));
                continue;
            }
            if let Some((size, alignment)) = measure {
                result.alignment = result.alignment.max(alignment);
                if !is_generic {
                    result.size = result.size.max(offset + size);
                }
            }
            result.fields.push((offset, reference));
        }
        result.fields.sort_by_key(|(offset, _)| *offset);
        if is_value {
            result.size = if is_generic {
                align(result.size, result.alignment).max(1)
            } else {
                self.object_size(id)?.checked_sub(HEADER).filter(|s| *s > 0)?
            };
            result.leaves = self.find_leaves(&result, depth, is_full);
        }
        Some(result)
    }

    fn find_leaves(&self, layout: &Layout, depth: u32, is_full: bool) -> Option<Vec<Leaf>> {
        let mut result: Vec<Leaf> = Vec::new();
        for (offset, field) in &layout.fields {
            match self.shape(&field.field_type) {
                Shape::Struct => {
                    let inner = self.layout_at(&field.field_type, depth + 1, is_full)?;
                    for leaf in inner.leaves.as_ref()? {
                        let path = std::iter::once(field.clone()).chain(leaf.path.iter().cloned()).collect();
                        result.push(Leaf { offset: offset + leaf.offset, path, ..*leaf });
                    }
                }
                shape => result.push(Leaf { offset: *offset, size: shape.size()?, shape, path: vec![field.clone()] }),
            }
        }
        // `decimal` has two of its fields a second time.
        if result.iter().any(|l| l.size == 8) && result.first().is_some_and(|l| self.code.is(&l.path[0].owner, "System", "Decimal")) {
            result.retain(|l| l.size == 4);
        }
        // Some fields are at the same place as others.
        result.sort_by_key(|l| l.offset);
        let mut end = 0;
        result.retain(|leaf| {
            let is_free = leaf.offset >= end;
            if is_free {
                end = leaf.offset + u32::from(leaf.size);
            }
            is_free
        });
        (end <= layout.size).then_some(result)
    }

    /// The field of an object at an offset, also one of the classes it is derived from: its place and the field
    pub fn field_at(&self, of: &Type, offset: u32) -> Option<(u32, Arc<FieldRef>)> {
        let mut current = of.clone();
        for _ in 0..50 {
            if let Some(layout) = self.layout(&current)
                && let Some(found) = self.find_field(&layout.fields, offset)
            {
                return Some(found);
            }
            current = self.code.parent(&current)?;
        }
        None
    }

    /// The static field at a distance from the start of the static fields.
    pub fn static_field_at(&self, of: &Type, offset: u32) -> Option<(u32, Arc<FieldRef>)> {
        self.find_field(&self.layout(of)?.statics, offset)
    }

    fn find_field(&self, fields: &[(u32, Arc<FieldRef>)], offset: u32) -> Option<(u32, Arc<FieldRef>)> {
        let is_there = |(start, field): &&(u32, Arc<FieldRef>)| {
            *start == offset || *start < offset && self.size_of(&field.field_type).is_some_and(|s| offset < start + s)
        };
        fields.iter().rev().find(is_there).cloned()
    }
}
