//! Converts the values of a game to those of a project. Files of the editor have more fields, which are filled with defaults.

use std::sync::Arc;

use ripper_io::types::{TypeKind, TypeNode};
use ripper_io::{Pointer, Value};

/// Copies the fields of a value to a type with other fields. Fields which only the target has get default values.
pub fn convert(value: &Value, target: &Arc<TypeNode>) -> Value {
    match (value, target.kind) {
        (Value::Object(node, _), TypeKind::Object) => {
            if Arc::ptr_eq(node, target) {
                return value.clone();
            }
            let field =
                |child: &Arc<TypeNode>| value.get(&child.name).map_or_else(|| Value::default_of(child), |field| convert(field, child));
            Value::Object(target.clone(), target.children.iter().map(field).collect())
        }
        (Value::Array(node, items), TypeKind::Array) => {
            let Some(element) = target.element() else {
                return Value::default_of(target);
            };
            if node.element().is_some_and(|e| Arc::ptr_eq(e, element)) {
                return Value::Array(target.clone(), items.clone());
            }
            Value::Array(target.clone(), items.iter().map(|item| convert(item, element)).collect())
        }
        (Value::Map(node, entries), TypeKind::Map) => {
            let Some([key, value]) = target.element().map(|pair| pair.children.as_slice()) else {
                return Value::default_of(target);
            };
            if node.element().is_some_and(|pair| Arc::ptr_eq(&pair.children[0], key) && Arc::ptr_eq(&pair.children[1], value)) {
                return Value::Map(target.clone(), entries.clone());
            }
            Value::Map(target.clone(), entries.iter().map(|(k, v)| (convert(k, key), convert(v, value))).collect())
        }
        (Value::Bytes(_), TypeKind::Typeless) | (Value::String(_), TypeKind::String) => value.clone(),
        (Value::Bytes(_), TypeKind::Array) if matches!(Value::default_of(target), Value::Bytes(_)) => value.clone(),
        (Value::Bool(_) | Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Double(_), _) => number(value, target),
        _ => Value::default_of(target),
    }
}

/// Converts a number to the type of a field.
fn number(value: &Value, target: &Arc<TypeNode>) -> Value {
    let whole = value.as_i64().unwrap_or_else(|| value.as_f32().unwrap_or_default() as i64);
    match target.kind {
        TypeKind::Bool => Value::Bool(whole != 0),
        TypeKind::I8 | TypeKind::I16 | TypeKind::I32 | TypeKind::I64 => Value::Int(whole),
        TypeKind::U8 | TypeKind::U16 | TypeKind::U32 | TypeKind::U64 => Value::UInt(whole as u64),
        TypeKind::F32 => Value::Float(value.as_f32().unwrap_or_default()),
        TypeKind::F64 => Value::Double(if let Value::Double(value) = value { *value } else { value.as_f32().unwrap_or_default().into() }),
        _ => Value::default_of(target),
    }
}

/// Changes a number, a text or a reference if the value has the field. The path can lead through other fields.
pub fn set(value: &mut Value, path: &str, content: impl Into<Content>) {
    if let Some(field) = path.split('.').try_fold(value, |value, name| value.get_mut(name)) {
        fill(field, content);
    }
}

/// Changes a number, a text, a reference or a list.
pub fn fill(field: &mut Value, content: impl Into<Content>) {
    match (field, content.into()) {
        (Value::Bool(field), Content::Number(number)) => *field = number != 0.0,
        (Value::Int(field), Content::Number(number)) => *field = number as i64,
        (Value::UInt(field), Content::Number(number)) => *field = number as u64,
        (Value::Float(field), Content::Number(number)) => *field = number as f32,
        (Value::Double(field), Content::Number(number)) => *field = number,
        (Value::String(field), Content::Text(text)) => *field = text,
        (Value::Int(field), Content::Long(number)) => *field = number,
        (Value::Object(_, fields), Content::Pointer(pointer)) if fields.len() == 2 => {
            *fields = vec![Value::Int(pointer.file.into()), Value::Int(pointer.path)]
        }
        (field @ Value::Array(..), Content::Items(items)) => {
            if let Value::Array(_, old) = field {
                *old = items;
            }
        }
        _ => {}
    }
}

pub enum Content {
    Number(f64),
    Long(i64),
    Text(Arc<str>),
    Pointer(Pointer),
    Items(Vec<Value>),
}

impl From<f64> for Content {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<i32> for Content {
    fn from(value: i32) -> Self {
        Self::Number(value.into())
    }
}

impl From<i64> for Content {
    fn from(value: i64) -> Self {
        Self::Long(value)
    }
}

impl From<bool> for Content {
    fn from(value: bool) -> Self {
        Self::Number(value.into())
    }
}

impl From<&str> for Content {
    fn from(value: &str) -> Self {
        Self::Text(value.into())
    }
}

impl From<Pointer> for Content {
    fn from(value: Pointer) -> Self {
        Self::Pointer(value)
    }
}

impl From<Vec<Value>> for Content {
    fn from(value: Vec<Value>) -> Self {
        Self::Items(value)
    }
}

/// Adds the field which the points of curves only have in the editor.
pub fn add_tangent_modes(value: &mut Value) {
    match value {
        Value::Object(node, values) => {
            values.iter_mut().for_each(add_tangent_modes);
            let place = node.children.iter().position(|c| &*c.name == "outSlope");
            if let Some(place) = place.filter(|_| &*node.type_name == "Keyframe" && node.child("tangentMode").is_none()) {
                let mut complete = (**node).clone();
                complete.children.insert(place + 1, Arc::new(TypeNode::new("int".into(), "tangentMode".into(), 0, Vec::new())));
                *node = Arc::new(complete);
                values.insert(place + 1, Value::Int(0));
            }
        }
        Value::Array(_, items) => items.iter_mut().for_each(add_tangent_modes),
        _ => {}
    }
}

/// Adds an element with default values to a list and returns it.
pub fn push_default<'a>(value: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    let Value::Array(node, items) = path.split('.').try_fold(value, |value, name| value.get_mut(name))? else {
        return None;
    };
    items.push(Value::default_of(node.element()?));
    items.last_mut()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ripper_io::UnityVersion;
    use ripper_io::tpk::TypeDatabase;

    #[test]
    fn fields_of_the_editor_are_added() {
        let version = UnityVersion::new(2022, 3, 10);
        let types = TypeDatabase::get();
        let mut value = Value::default_of(&types.release_type(21, version).unwrap());
        set(&mut value, "m_Name", "Red");
        set(&mut value, "m_CustomRenderQueue", 7);
        set(&mut value, "m_Shader", Pointer { file: 1, path: 5 });
        let editor = types.editor_type(21, version).unwrap();
        let result = convert(&value, &editor);
        assert_eq!(result.str("m_Name"), "Red");
        assert_eq!(result.int("m_CustomRenderQueue"), 7);
        assert_eq!(result.pointer("m_Shader"), Pointer { file: 1, path: 5 });
        assert!(result.get("m_ModifiedSerializedProperties").is_some());
        assert!(value.get("m_ModifiedSerializedProperties").is_none());
    }
}
