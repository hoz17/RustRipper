//! The values of assets, which are read with a type tree and can be asked for by the names of the fields.

use std::sync::Arc;

use bytes::Bytes;

use crate::types::{TypeKind, TypeNode};
use crate::{Error, Reader, Result, bail};

/// The data of an asset or of one of its fields.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f32),
    Double(f64),
    String(Arc<str>),
    /// Data without a structure, and arrays of bytes.
    Bytes(Bytes),
    Array(Arc<TypeNode>, Vec<Value>),
    Map(Arc<TypeNode>, Vec<(Value, Value)>),
    /// The values are in the order of the fields of the type.
    Object(Arc<TypeNode>, Vec<Value>),
}

/// A reference to an asset: the number of the file (0 for the same file) and the id in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pointer {
    pub file: i32,
    pub path: i64,
}

impl Pointer {
    pub fn is_null(&self) -> bool {
        self.path == 0
    }
}

static NOTHING: Value = Value::Bool(false);

impl Value {
    /// Reads the data of a field.
    pub fn read(reader: &mut Reader, node: &Arc<TypeNode>, source: &Bytes) -> Result<Value> {
        ValueReader { source }.read(reader, node)
    }

    /// Reads an asset from its data. Returns the number of bytes which were not read as well.
    pub fn read_asset(data: &Bytes, node: &Arc<TypeNode>, big_endian: bool) -> Result<(Value, usize)> {
        let mut reader = Reader::new(data, big_endian);
        let value = Self::read(&mut reader, node, data)?;
        Ok((value, reader.remaining()))
    }

    /// The value of a field if nothing is known about it: zero, empty, or an object of such values.
    pub fn default_of(node: &Arc<TypeNode>) -> Value {
        match node.kind {
            TypeKind::Bool => Value::Bool(false),
            TypeKind::I8 | TypeKind::I16 | TypeKind::I32 | TypeKind::I64 => Value::Int(0),
            TypeKind::U8 | TypeKind::U16 | TypeKind::U32 | TypeKind::U64 => Value::UInt(0),
            TypeKind::F32 => Value::Float(0.0),
            TypeKind::F64 => Value::Double(0.0),
            TypeKind::String => Value::String("".into()),
            TypeKind::Typeless => Value::Bytes(Bytes::new()),
            TypeKind::Array if node.element().is_some_and(|e| e.kind == TypeKind::U8) => Value::Bytes(Bytes::new()),
            TypeKind::Array => Value::Array(node.clone(), Vec::new()),
            TypeKind::Map => Value::Map(node.clone(), Vec::new()),
            TypeKind::Object => Value::Object(node.clone(), node.children.iter().map(Self::default_of).collect()),
        }
    }

    /// The field of an object, or `None` if it has no field with this name.
    pub fn get(&self, name: &str) -> Option<&Value> {
        match self {
            Value::Object(node, values) => node.children.iter().position(|c| &*c.name == name).and_then(|index| values.get(index)),
            _ => None,
        }
    }

    /// The direct field with a name, to change it.
    pub fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        match self {
            Value::Object(node, values) => node.children.iter().position(|c| &*c.name == name).and_then(|index| values.get_mut(index)),
            _ => None,
        }
    }

    /// Follows the names of nested fields, such as `m_StreamData.path`.
    pub fn path(&self, path: &str) -> Option<&Value> {
        path.split('.').try_fold(self, |value, name| value.get(name))
    }

    /// The value of an integer or truth value, or nothing for other values.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Bool(value) => Some((*value).into()),
            Value::Int(value) => Some(*value),
            Value::UInt(value) => Some(*value as i64),
            _ => None,
        }
    }

    /// The value of a number, also of an integer, or nothing for other values.
    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Value::Float(value) => Some(*value),
            Value::Double(value) => Some(*value as f32),
            _ => self.as_i64().map(|value| value as f32),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&Bytes> {
        match self {
            Value::Bytes(data) => Some(data),
            _ => None,
        }
    }

    /// The elements of an array, or nothing for other values.
    pub fn items(&self) -> &[Value] {
        match self {
            Value::Array(_, items) => items,
            _ => &[],
        }
    }

    /// The pairs of a map, or nothing for other values.
    pub fn entries(&self) -> &[(Value, Value)] {
        match self {
            Value::Map(_, entries) => entries,
            _ => &[],
        }
    }

    /// The reference to another asset, if the value is one.
    pub fn as_pointer(&self) -> Option<Pointer> {
        Some(Pointer { file: self.get("m_FileID")?.as_i64()? as i32, path: self.get("m_PathID")?.as_i64()? })
    }

    // Shorter forms for fields which may be missing in some versions.

    /// The nested field, or a value which has no content.
    pub fn at(&self, path: &str) -> &Value {
        self.path(path).unwrap_or(&NOTHING)
    }

    /// The integer in a nested field, or zero if it is missing.
    pub fn int(&self, path: &str) -> i64 {
        self.path(path).and_then(Value::as_i64).unwrap_or_default()
    }

    /// The number in a nested field, or zero if it is missing.
    pub fn float(&self, path: &str) -> f32 {
        self.path(path).and_then(Value::as_f32).unwrap_or_default()
    }

    /// The text in a nested field, or an empty one if it is missing.
    pub fn str(&self, path: &str) -> &str {
        self.path(path).and_then(Value::as_str).unwrap_or_default()
    }

    /// The reference in a nested field, or null if it is missing.
    pub fn pointer(&self, path: &str) -> Pointer {
        self.path(path).and_then(Value::as_pointer).unwrap_or_default()
    }

    /// Calls a function for all references to assets.
    pub fn visit_pointers(&self, visit: &mut impl FnMut(Pointer)) {
        match self {
            Value::Object(node, values) => {
                if node.is_pointer() {
                    if let Some(pointer) = self.as_pointer().filter(|p| !p.is_null()) {
                        visit(pointer);
                    }
                } else {
                    values.iter().for_each(|value| value.visit_pointers(visit));
                }
            }
            Value::Array(_, items) if matches!(items.first(), Some(Value::Object(..) | Value::Array(..) | Value::Map(..))) => {
                items.iter().for_each(|value| value.visit_pointers(visit));
            }
            Value::Map(_, entries) => {
                for (key, value) in entries {
                    key.visit_pointers(visit);
                    value.visit_pointers(visit);
                }
            }
            _ => {}
        }
    }
}

struct ValueReader<'a> {
    /// The same data as that of the reader. Large parts of it are shared, not copied.
    source: &'a Bytes,
}

impl ValueReader<'_> {
    fn read(&self, reader: &mut Reader, node: &Arc<TypeNode>) -> Result<Value> {
        let value = match node.kind {
            TypeKind::Bool => Value::Bool(reader.bool()?),
            TypeKind::I8 => Value::Int(reader.i8()?.into()),
            TypeKind::U8 => Value::UInt(reader.u8()?.into()),
            TypeKind::I16 => Value::Int(reader.i16()?.into()),
            TypeKind::U16 => Value::UInt(reader.u16()?.into()),
            TypeKind::I32 => Value::Int(reader.i32()?.into()),
            TypeKind::U32 => Value::UInt(reader.u32()?.into()),
            TypeKind::I64 => Value::Int(reader.i64()?),
            TypeKind::U64 => Value::UInt(reader.u64()?),
            TypeKind::F32 => Value::Float(reader.f32()?),
            TypeKind::F64 => Value::Double(reader.f64()?),
            TypeKind::String => {
                let count = reader.count(1)?;
                Value::String(String::from_utf8_lossy(reader.bytes(count)?).into())
            }
            TypeKind::Typeless => {
                let bytes = self.read_bytes(reader)?;
                // The padding belongs to the field, not to its parent.
                reader.align(4)?;
                Value::Bytes(bytes)
            }
            TypeKind::Array => {
                let element = &node.children[0].children[1];
                if element.kind == TypeKind::U8 {
                    Value::Bytes(self.read_bytes(reader)?)
                } else {
                    let count = reader.count(minimum_size(element))?;
                    let items = (0..count).map(|_| self.read(reader, element)).collect::<Result<_>>().map_err(|e| e.within(&node.name))?;
                    Value::Array(node.clone(), items)
                }
            }
            TypeKind::Map => {
                let pair = &node.children[0].children[1];
                let [key, value] = pair.children.as_slice() else {
                    bail!("the map {} has no pairs", node.name);
                };
                let count = reader.count(minimum_size(pair))?;
                let entries = (0..count)
                    .map(|_| {
                        let entry = (self.read(reader, key)?, self.read(reader, value)?);
                        if pair.is_aligned() {
                            reader.align(4)?;
                        }
                        Ok(entry)
                    })
                    .collect::<Result<_>>()
                    .map_err(|e: Error| e.within(&node.name))?;
                Value::Map(node.clone(), entries)
            }
            TypeKind::Object => {
                let values =
                    node.children.iter().map(|child| self.read(reader, child)).collect::<Result<_>>().map_err(|e| e.within(&node.name))?;
                Value::Object(node.clone(), values)
            }
        };
        if node.is_aligned() {
            reader.align(4)?;
        }
        Ok(value)
    }

    fn read_bytes(&self, reader: &mut Reader) -> Result<Bytes> {
        let count = reader.count(1)?;
        let start = reader.position();
        reader.bytes(count)?;
        Ok(self.source.slice(start..start + count))
    }
}

/// The least number of bytes a value can have, to check the lengths of arrays.
fn minimum_size(node: &TypeNode) -> usize {
    match node.kind {
        TypeKind::Bool | TypeKind::I8 | TypeKind::U8 => 1,
        TypeKind::I16 | TypeKind::U16 => 2,
        TypeKind::I32 | TypeKind::U32 | TypeKind::F32 | TypeKind::String | TypeKind::Typeless | TypeKind::Array | TypeKind::Map => 4,
        TypeKind::I64 | TypeKind::U64 | TypeKind::F64 => 8,
        TypeKind::Object => node.children.iter().map(|c| minimum_size(c)).sum(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ALIGN;

    fn field(type_name: &str, name: &str, meta: u32, children: Vec<Arc<TypeNode>>) -> Arc<TypeNode> {
        Arc::new(TypeNode::new(type_name.into(), name.into(), meta, children))
    }

    fn array(type_name: &str, name: &str, meta: u32, element: Arc<TypeNode>) -> Arc<TypeNode> {
        field(type_name, name, 0, vec![field("Array", "Array", meta, vec![field("int", "size", 0, vec![]), element])])
    }

    fn sample() -> Arc<TypeNode> {
        field(
            "Sample",
            "Base",
            0,
            vec![
                array("string", "m_Name", ALIGN, field("char", "data", 0, vec![])),
                field("bool", "m_Flag", ALIGN, vec![]),
                array("vector", "m_Data", ALIGN, field("UInt8", "data", 0, vec![])),
                field("PPtr<Texture>", "m_Texture", 0, vec![field("int", "m_FileID", 0, vec![]), field("SInt64", "m_PathID", 0, vec![])]),
            ],
        )
    }

    #[test]
    fn padding_follows_aligned_fields() {
        let data: Bytes =
            vec![3, 0, 0, 0, b'a', b'b', b'c', 0, 1, 0, 0, 0, 1, 0, 0, 0, 7, 0, 0, 0, 2, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0].into();
        let (value, rest) = Value::read_asset(&data, &sample(), false).unwrap();
        assert_eq!(rest, 0);
        assert_eq!(value.str("m_Name"), "abc");
        assert_eq!(value.int("m_Flag"), 1);
        assert_eq!(value.at("m_Data").as_bytes().unwrap()[..], [7]);
        assert_eq!(value.pointer("m_Texture"), Pointer { file: 2, path: 9 });
        let mut pointers = Vec::new();
        value.visit_pointers(&mut |p| pointers.push(p));
        assert_eq!(pointers.len(), 1);
    }

    #[test]
    fn wrong_lengths_name_the_field() {
        let error = Value::read_asset(&Bytes::from_static(&[255, 255, 0, 0, 1]), &sample(), false).unwrap_err();
        assert!(error.to_string().contains("Base"), "{error}");
    }
}
