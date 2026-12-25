//! Reads the objects of fields with the attribute `SerializeReference`, which are stored after the other fields.

use std::sync::Arc;

use ripper_io::serialized::SerializedFile;
use ripper_io::types::{TypeKind, TypeNode};
use ripper_io::{Bytes, Reader, Result, Value, bail};

use crate::game::{ScriptFields, ScriptTypes};

const REGISTRY: &str = "ManagedReferencesRegistry";

/// The number of a reference to nothing. -1 is for an object whose class is missing.
const NULL: i64 = -2;

fn node(type_name: &str, name: &str, children: Vec<Arc<TypeNode>>) -> Arc<TypeNode> {
    Arc::new(TypeNode::new(type_name.into(), name.into(), 0, children))
}

struct Source<'a> {
    data: &'a Bytes,
    types: &'a dyn ScriptTypes,
}

/// The types of the objects in files which describe their own types.
pub struct TypesOfFile<'a>(pub &'a SerializedFile);

impl ScriptTypes for TypesOfFile<'_> {
    fn fields(&self, assembly: &str, namespace: &str, class: &str) -> Option<ScriptFields> {
        let is_wanted = |name: &(String, String, String)| {
            name.0 == class && name.1 == namespace && name.2.strip_suffix(".dll").unwrap_or(&name.2) == assembly
        };
        let found = self.0.reference_types.iter().find(|t| t.reference.as_ref().is_some_and(is_wanted))?;
        Some(ScriptFields { fields: found.tree.as_ref()?.children.clone(), has_references: false })
    }
}

/// The field after the fields of a script with references. Its content depends on the data.
pub fn registry() -> Arc<TypeNode> {
    node(REGISTRY, "references", Vec::new())
}

/// Reads an asset which can have references. Returns the number of bytes which were not read as well.
pub fn read_asset(data: &Bytes, tree: &Arc<TypeNode>, big_endian: bool, types: &dyn ScriptTypes) -> Result<(Value, usize)> {
    if tree.kind != TypeKind::Object || tree.children.iter().all(|c| &*c.type_name != REGISTRY) {
        return Value::read_asset(data, tree, big_endian);
    }
    let mut reader = Reader::new(data, big_endian);
    let mut children = Vec::new();
    let mut values = Vec::new();
    for child in &tree.children {
        let value = if &*child.type_name == REGISTRY { read(&mut reader, data, types)? } else { Value::read(&mut reader, child, data)? };
        children.push(match &value {
            Value::Object(node, _) => node.clone(),
            _ => child.clone(),
        });
        values.push(value);
    }
    let tree = TypeNode::new(tree.type_name.clone(), tree.name.clone(), tree.meta, children);
    Ok((Value::Object(Arc::new(tree), values), reader.remaining()))
}

/// Returns the field `references`. The first format has no numbers for the objects, and the second is in use since Unity 2021.
fn read(reader: &mut Reader, data: &Bytes, types: &dyn ScriptTypes) -> Result<Value> {
    let source = Source { data, types };
    let version = reader.i32()?;
    let mut items = Vec::new();
    match version {
        1 => loop {
            let class = source.read_class(reader)?;
            if class[0] == "Terminus" && class[1] == "UnityEngine.DMAT" {
                break;
            }
            items.push(source.read_object(reader, items.len() as i64, class)?);
        },
        2 => {
            for _ in 0..reader.count(20)? {
                let id = reader.i64()?;
                let class = source.read_class(reader)?;
                items.push(source.read_object(reader, id, class)?);
            }
        }
        3 => {
            // The length of everything that follows
            reader.u32()?;
            let classes = (0..reader.count(12)?).map(|_| source.read_class(reader)).collect::<Result<Vec<_>>>()?;
            let records = (0..reader.count(16)?).map(|_| Ok((reader.i64()?, reader.i32()?, reader.u32()?))).collect::<Result<Vec<_>>>()?;
            for (id, class, size) in records {
                let end = reader.position() + size as usize;
                let class = usize::try_from(class).ok().and_then(|c| classes.get(c)).cloned().unwrap_or_default();
                items.push(source.read_object(reader, id, class)?);
                reader.seek(end)?;
            }
        }
        other => bail!("the format {other} of references is not supported"),
    }
    reader.align(4)?;
    let item = node("ReferencedObject", "data", Vec::new());
    let list = node("vector", "RefIds", vec![node("Array", "Array", vec![node("int", "size", Vec::new()), item])]);
    let registry = node(REGISTRY, "references", vec![node("int", "version", Vec::new()), list.clone()]);
    Ok(Value::Object(registry, vec![Value::Int(version.into()), Value::Array(list, items)]))
}

impl Source<'_> {
    fn read_class(&self, reader: &mut Reader) -> Result<[String; 3]> {
        let mut result = [const { String::new() }; 3];
        for part in &mut result {
            let count = reader.count(1)?;
            *part = String::from_utf8_lossy(reader.bytes(count)?).into_owned();
            reader.align(4)?;
        }
        Ok(result)
    }

    fn read_object(&self, reader: &mut Reader, id: i64, [class, namespace, assembly]: [String; 3]) -> Result<Value> {
        let fields = if class.is_empty() || matches!(id, NULL | -1) {
            Vec::new()
        } else {
            let assembly = assembly.strip_suffix(".dll").unwrap_or(&assembly);
            match self.types.fields(assembly, &namespace, &class) {
                // All objects are in the list of the asset, even if other objects of the list refer to them.
                Some(found) => found.fields.into_iter().filter(|f| &*f.type_name != REGISTRY).collect(),
                None => bail!("the class {namespace}.{class} was not found"),
            }
        };
        let content = node("ReferencedObjectData", "data", fields);
        let mut names = node("ReferencedManagedType", "type", ["class", "ns", "asm"].map(|n| node("string", n, Vec::new())).to_vec());
        if let Some(names) = Arc::get_mut(&mut names) {
            names.meta |= ripper_io::types::FLOW_MAPPING;
        }
        let object = node("ReferencedObject", "data", vec![node("SInt64", "rid", Vec::new()), names.clone(), content.clone()]);
        let content = Value::read(reader, &content, self.data)?;
        let names = Value::Object(names, [class, namespace, assembly].map(|s| Value::String(s.into())).to_vec());
        Ok(Value::Object(object, vec![Value::Int(id), names, content]))
    }
}
