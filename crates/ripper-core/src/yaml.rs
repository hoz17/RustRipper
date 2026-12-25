//! Writes values in the format of the files in Unity projects.

use std::fmt::Write;

use ripper_io::types::{FLOW_MAPPING, TypeKind, TypeNode};
use ripper_io::{Pointer, Value};

/// Returns the text for a reference to an asset, such as `{fileID: 0}`. The second argument is the type of the field.
pub type WritePointer<'a> = &'a dyn Fn(Pointer, &str) -> String;

/// Writes objects in the text format of Unity. References become the numbers of files in the project.
pub struct YamlWriter<'a> {
    pub text: String,
    pointer: WritePointer<'a>,
}

/// The start of all files with assets.
pub const HEADER: &str = "%YAML 1.1\n%TAG !u! tag:unity3d.com,2011:\n";

impl<'a> YamlWriter<'a> {
    pub fn new(pointer: WritePointer<'a>) -> Self {
        Self { text: String::new(), pointer }
    }

    /// Writes an asset with its number in the file.
    pub fn document(&mut self, class_id: i32, id: i64, class_name: &str, value: &Value) {
        if self.text.is_empty() {
            self.text.push_str(HEADER);
        }
        let _ = writeln!(self.text, "--- !u!{class_id} &{id}\n{class_name}:");
        self.fields(value, 2);
    }

    /// Writes the fields of an object, each on its own line.
    pub fn fields(&mut self, value: &Value, indent: usize) {
        let Value::Object(node, values) = value else {
            return;
        };
        if node.version > 1 {
            let _ = writeln!(self.text, "{:indent$}serializedVersion: {}", "", node.version);
        }
        for (child, value) in node.children.iter().zip(values) {
            match value {
                Value::Bytes(data) if child.kind == TypeKind::Typeless => {
                    let _ = writeln!(self.text, "{:indent$}{}: {}", "", child.name, data.len());
                    self.field("_typelessdata", value, indent);
                }
                _ => self.field(&child.name, value, indent),
            }
        }
    }

    /// Writes a field and everything in it.
    pub fn field(&mut self, name: &str, value: &Value, indent: usize) {
        let _ = write!(self.text, "{:indent$}{name}:", "");
        self.value(value, indent, true);
    }

    /// Writes a value after the name of its field or, if `in_mapping` is false, after the hyphen of an element.
    fn value(&mut self, value: &Value, indent: usize, in_mapping: bool) {
        match value {
            Value::Object(node, values) => {
                if let Some(text) = self.inline_object(node, value) {
                    self.scalar(&text);
                } else if values.is_empty() {
                    self.text.push_str(" {}\n");
                } else {
                    self.nested(indent, in_mapping, |writer, indent| {
                        if &*node.type_name == "pair" && values.len() == 2 {
                            writer.pair(&values[0], &values[1], indent);
                        } else {
                            writer.fields(value, indent);
                        }
                    });
                }
            }
            Value::Array(node, items) => {
                let element = node.element();
                if let Some(size) = element.and_then(|e| integer_size(e)) {
                    let mut text = String::with_capacity(items.len() * size * 2);
                    for item in items {
                        let bytes = item.as_i64().unwrap_or_default().to_le_bytes();
                        write_hex(&mut text, &bytes[..size]);
                    }
                    self.scalar(&text);
                } else if items.is_empty() {
                    self.text.push_str(" []\n");
                } else {
                    // Lists have the same indentation as the name of their field.
                    let write = |writer: &mut Self, indent: usize| {
                        for item in items {
                            let _ = write!(writer.text, "{:indent$}-", "");
                            writer.value(item, indent, false);
                        }
                    };
                    if in_mapping {
                        self.text.push('\n');
                        write(self, indent);
                    } else {
                        self.nested(indent, false, write);
                    }
                }
            }
            Value::Map(node, entries) => {
                if entries.is_empty() {
                    self.text.push_str(" {}\n");
                    return;
                }
                let has_names = node.element().and_then(|pair| pair.children.first()).is_some_and(|key| is_scalar(key));
                if has_names {
                    self.nested(indent, in_mapping, |writer, indent| {
                        for (key, value) in entries {
                            writer.pair(key, value, indent);
                        }
                    });
                } else {
                    let write = |writer: &mut Self, indent: usize| {
                        for (key, value) in entries {
                            let _ = write!(writer.text, "{:indent$}-", "");
                            writer.nested(indent, false, |writer, indent| writer.pair(key, value, indent));
                        }
                    };
                    if in_mapping {
                        self.text.push('\n');
                        write(self, indent);
                    } else {
                        self.nested(indent, false, write);
                    }
                }
            }
            Value::Bytes(data) => {
                self.text.reserve(data.len() * 2 + 1);
                if !data.is_empty() {
                    self.text.push(' ');
                    write_hex(&mut self.text, data);
                }
                self.text.push('\n');
            }
            _ => {
                let text = scalar_text(value).unwrap_or_default();
                if text.is_empty() && !in_mapping {
                    self.text.push(' ');
                }
                self.scalar(&text);
            }
        }
    }

    fn scalar(&mut self, text: &str) {
        if !text.is_empty() {
            self.text.push(' ');
            self.text.push_str(text);
        }
        self.text.push('\n');
    }

    /// Writes the content of a field or an element with a larger indentation. The first line of an element follows its hyphen.
    fn nested(&mut self, indent: usize, in_mapping: bool, write: impl FnOnce(&mut Self, usize)) {
        if in_mapping {
            self.text.push('\n');
            write(self, indent + 2);
        } else {
            let start = self.text.len();
            write(self, indent + 2);
            // The hyphen takes the place of one space of the indentation, and one more space is needed.
            let end = (start + indent + 1).min(self.text.len());
            self.text.replace_range(start..end, "");
        }
    }

    fn pair(&mut self, key: &Value, value: &Value, indent: usize) {
        match self.key_text(key) {
            Some(key) => self.field(&key, value, indent),
            None => {
                self.field("first", key, indent);
                self.field("second", value, indent);
            }
        }
    }

    fn key_text(&self, key: &Value) -> Option<String> {
        match key {
            Value::Object(node, _) if &*node.type_name == "GUID" => self.inline_object(node, key),
            Value::Object(..) | Value::Array(..) | Value::Map(..) | Value::Bytes(_) => None,
            _ => scalar_text(key),
        }
    }

    /// The text of objects which are written on one line.
    fn inline_object(&self, node: &TypeNode, value: &Value) -> Option<String> {
        if node.is_pointer() {
            return Some(value.as_pointer().map_or_else(|| "{fileID: 0}".to_owned(), |p| (self.pointer)(p, &node.type_name)));
        }
        let Value::Object(_, values) = value else {
            return None;
        };
        match &*node.type_name {
            "GUID" => {
                return Some(guid_text(std::array::from_fn(|i| values.get(i).and_then(Value::as_i64).unwrap_or_default() as u32)));
            }
            "Hash128" if node.version > 1 => return None,
            _ => {}
        }
        if node.meta & FLOW_MAPPING == 0 || values.is_empty() {
            return None;
        }
        let mut text = String::from("{");
        if node.version > 1 {
            let _ = write!(text, "serializedVersion: {}, ", node.version);
        }
        for (index, (child, value)) in node.children.iter().zip(values).enumerate() {
            if index > 0 {
                text.push_str(", ");
            }
            let content = match value {
                Value::Object(child, _) => self.inline_object(child, value)?,
                Value::Bytes(data) => data.iter().map(|b| format!("{b:02x}")).collect(),
                _ => scalar_text(value)?,
            };
            let _ = write!(text, "{}: {content}", child.name);
        }
        text.push('}');
        Some(text)
    }
}

/// The text of a GUID in projects, which starts with the lowest digit of the numbers.
pub fn guid_text(numbers: [u32; 4]) -> String {
    numbers.iter().flat_map(|number| (0..8).map(move |i| char::from_digit(number >> (i * 4) & 15, 16).unwrap_or('0'))).collect()
}

fn write_hex(text: &mut String, data: &[u8]) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for byte in data {
        text.push(DIGITS[usize::from(byte >> 4)].into());
        text.push(DIGITS[usize::from(byte & 15)].into());
    }
}

/// The number of bytes of whole numbers. Lists of them are written as hexadecimal digits.
fn integer_size(node: &TypeNode) -> Option<usize> {
    use ripper_io::types::TypeKind::*;
    match node.kind {
        Bool | I8 | U8 => Some(1),
        I16 | U16 => Some(2),
        I32 | U32 => Some(4),
        I64 | U64 => Some(8),
        _ => None,
    }
}

fn is_scalar(node: &TypeNode) -> bool {
    use ripper_io::types::TypeKind::*;
    integer_size(node).is_some() || matches!(node.kind, F32 | F64 | String) || &*node.type_name == "GUID"
}

fn scalar_text(value: &Value) -> Option<String> {
    Some(match value {
        Value::Bool(value) => u8::from(*value).to_string(),
        Value::Int(value) => value.to_string(),
        Value::UInt(value) => value.to_string(),
        Value::Float(value) => float_text(*value),
        Value::Double(value) => number_text(format!("{value:e}"), format!("{value}"), value.abs()),
        Value::String(text) => quoted(text),
        _ => return None,
    })
}

/// The shortest text from which the same number can be read.
pub fn float_text(value: f32) -> String {
    number_text(format!("{value:e}"), format!("{value}"), value.abs().into())
}

fn number_text(exponential: String, plain: String, size: f64) -> String {
    if size.is_nan() {
        return "NaN".to_owned();
    }
    if size.is_infinite() {
        return if plain.starts_with('-') { "-Infinity" } else { "Infinity" }.to_owned();
    }
    if size == 0.0 || (1e-4..1e15).contains(&size) {
        return plain;
    }
    match exponential.split_once('e') {
        Some((digits, exponent)) if exponent.starts_with('-') => {
            format!("{digits}e-{:0>2}", &exponent[1..])
        }
        Some((digits, exponent)) => format!("{digits}e+{exponent:0>2}"),
        None => plain,
    }
}

/// Puts text into quotation marks if it would mean something else otherwise.
pub fn quoted(text: &str) -> String {
    if text.chars().any(char::is_control) {
        let mut result = String::from("\"");
        for c in text.chars() {
            match c {
                '\\' => result.push_str("\\\\"),
                '"' => result.push_str("\\\""),
                '\n' => result.push_str("\\n"),
                '\r' => result.push_str("\\r"),
                '\t' => result.push_str("\\t"),
                c if c.is_control() => {
                    let _ = write!(result, "\\x{:02X}", u32::from(c));
                }
                c => result.push(c),
            }
        }
        result.push('"');
        return result;
    }
    let needs_quotes = text.starts_with(|c: char| c.is_whitespace() || ":[]'\"*&!@#%{}?<>,`|".contains(c))
        || text.ends_with(|c: char| c == ':' || c.is_whitespace())
        || text == "-"
        || text.starts_with("- ")
        || text.contains(": ")
        || text.contains("@ ")
        || text.contains(" #");
    if needs_quotes { format!("'{}'", text.replace('\'', "''")) } else { text.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn node(type_name: &str, name: &str, version: i32, meta: u32, children: Vec<Arc<TypeNode>>) -> Arc<TypeNode> {
        let mut result = TypeNode::new(type_name.into(), name.into(), meta, children);
        result.version = version;
        Arc::new(result)
    }

    fn list(type_name: &str, name: &str, element: Arc<TypeNode>) -> Arc<TypeNode> {
        node(type_name, name, 1, 0, vec![node("Array", "Array", 1, 0, vec![node("int", "size", 1, 0, vec![]), element])])
    }

    fn write(value: &Value) -> String {
        let pointer = |p: Pointer, _: &str| format!("{{fileID: {}}}", p.path);
        let mut writer = YamlWriter::new(&pointer);
        writer.fields(value, 2);
        writer.text
    }

    #[test]
    fn lists_and_objects_are_nested() {
        let int = |name| node("int", name, 1, 0, vec![]);
        let vector = node("Vector2f", "m_Size", 1, FLOW_MAPPING, vec![node("float", "x", 1, 0, vec![]), node("float", "y", 1, 0, vec![])]);
        let item = node("Item", "data", 2, 0, vec![int("a"), vector.clone()]);
        let pair = node("pair", "data", 1, 0, vec![int("first"), int("second")]);
        let types = [
            list("vector", "m_Items", item.clone()),
            list("vector", "m_Empty", item.clone()),
            list("vector", "m_Numbers", node("UInt16", "data", 1, 0, vec![])),
            list("map", "m_Map", pair),
        ];
        let root = node("Root", "Base", 3, 0, types.to_vec());
        let object = |a| {
            Value::Object(item.clone(), vec![Value::Int(a), Value::Object(vector.clone(), vec![Value::Float(0.5), Value::Float(-1.0)])])
        };
        let value = Value::Object(
            root,
            vec![
                Value::Array(types[0].clone(), vec![object(1), object(2)]),
                Value::Array(types[1].clone(), vec![]),
                Value::Array(types[2].clone(), vec![Value::UInt(1), Value::UInt(0x1234)]),
                Value::Map(types[3].clone(), vec![(Value::Int(7), Value::Int(8))]),
            ],
        );
        let expected = "  serializedVersion: 3\n  m_Items:\n  - serializedVersion: 2\n    a: 1\n    m_Size: {x: 0.5, y: -1}\n  - serializedVersion: 2\n    a: 2\n    m_Size: {x: 0.5, y: -1}\n  m_Empty: []\n  m_Numbers: 01003412\n  m_Map:\n    7: 8\n";
        assert_eq!(write(&value), expected);
    }

    #[test]
    fn lists_in_lists_start_on_the_same_line() {
        let string = list("string", "data", node("char", "data", 1, 0, vec![]));
        let inner = list("vector", "data", string);
        let outer = list("vector", "m_Names", inner.clone());
        let names = |names: &[&str]| Value::Array(inner.clone(), names.iter().map(|&n| Value::String(n.into())).collect());
        let value = Value::Object(
            node("Root", "Base", 1, 0, vec![outer.clone()]),
            vec![Value::Array(outer, vec![names(&["a", ""]), names(&["b"])])],
        );
        assert_eq!(write(&value), "  m_Names:\n  - - a\n    - \n  - - b\n");
    }

    #[test]
    fn numbers_are_short() {
        assert_eq!(float_text(0.1), "0.1");
        assert_eq!(float_text(-0.0), "-0");
        assert_eq!(float_text(1e-7), "1e-07");
        assert_eq!(float_text(3.4028235e38), "3.4028235e+38");
        assert_eq!(float_text(65472.0), "65472");
    }

    #[test]
    fn special_text_is_quoted() {
        for plain in ["Bloom", "a:b", "UnityEngine.Object, UnityEngine", "-1", "x-y", "Tiếng Việt"] {
            assert_eq!(quoted(plain), plain);
        }
        assert_eq!(quoted("it's: x"), "'it''s: x'");
        assert_eq!(quoted("[a]"), "'[a]'");
        assert_eq!(quoted("a\nb"), "\"a\\nb\"");
        assert_eq!(quoted("ends "), "'ends '");
    }

    #[test]
    fn guids_start_with_the_lowest_digit() {
        assert_eq!(guid_text([0, 0, 0xF, 0]), "0000000000000000f000000000000000");
        assert_eq!(guid_text([0x1234_5678, 0, 0, 0]), "87654321000000000000000000000000");
    }
}
