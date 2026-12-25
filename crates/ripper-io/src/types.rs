//! Type trees: the names, types and order of the fields of an asset.

use std::fmt::Write;
use std::sync::Arc;

/// Fields with this flag are followed by padding to a multiple of 4 bytes.
pub const ALIGN: u32 = 0x4000;
/// Fields with this flag are written on one line in YAML files.
pub const FLOW_MAPPING: u32 = 0x200000;

/// A field of an asset: its type, name and the fields it consists of.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TypeNode {
    pub type_name: Arc<str>,
    pub name: Arc<str>,
    pub byte_size: i32,
    pub version: i32,
    pub flags: u8,
    pub meta: u32,
    pub kind: TypeKind,
    pub children: Vec<Arc<TypeNode>>,
}

/// How the data of a field is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TypeKind {
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    String,
    /// Bytes whose format depends on other fields.
    Typeless,
    /// The only child is `Array`.
    Array,
    Map,
    #[default]
    Object,
}

impl TypeNode {
    /// Creates a field and finds out from its type and children how it is read.
    pub fn new(type_name: Arc<str>, name: Arc<str>, meta: u32, children: Vec<Arc<TypeNode>>) -> Self {
        let kind = Self::find_kind(&type_name, &children);
        Self { type_name, name, byte_size: -1, version: 1, flags: 0, meta, kind, children }
    }

    fn find_kind(type_name: &str, children: &[Arc<TypeNode>]) -> TypeKind {
        match type_name {
            "bool" => TypeKind::Bool,
            "SInt8" => TypeKind::I8,
            "UInt8" | "char" => TypeKind::U8,
            "SInt16" | "short" => TypeKind::I16,
            "UInt16" | "unsigned short" => TypeKind::U16,
            "SInt32" | "int" => TypeKind::I32,
            "UInt32" | "unsigned int" | "Type*" => TypeKind::U32,
            "SInt64" | "long long" => TypeKind::I64,
            "UInt64" | "unsigned long long" | "FileSize" => TypeKind::U64,
            "float" => TypeKind::F32,
            "double" => TypeKind::F64,
            "TypelessData" => TypeKind::Typeless,
            // Old versions have a class with this name for the text of an asset.
            "string" if children.len() == 1 => TypeKind::String,
            _ => match children {
                [array] if &*array.type_name == "Array" && array.children.len() == 2 => {
                    if type_name == "map" {
                        TypeKind::Map
                    } else {
                        TypeKind::Array
                    }
                }
                _ => TypeKind::Object,
            },
        }
    }

    /// The direct field with a name.
    pub fn child(&self, name: &str) -> Option<&Arc<TypeNode>> {
        self.children.iter().find(|c| &*c.name == name)
    }

    /// The type of the elements of an array or map.
    pub fn element(&self) -> Option<&Arc<TypeNode>> {
        match self.kind {
            TypeKind::Array | TypeKind::Map | TypeKind::String => self.children.first()?.children.get(1),
            _ => None,
        }
    }

    /// Whether padding follows the data.
    pub fn is_aligned(&self) -> bool {
        self.meta & ALIGN != 0
            || matches!(self.kind, TypeKind::Array | TypeKind::Map | TypeKind::String) && self.children[0].meta & ALIGN != 0
    }

    /// Whether the field refers to another asset.
    pub fn is_pointer(&self) -> bool {
        self.type_name.starts_with("PPtr<")
    }

    /// The fields as indented text.
    pub fn dump(&self) -> String {
        fn write(node: &TypeNode, level: usize, text: &mut String) {
            let _ = writeln!(text, "{:level$}{} {} // {:x}", "", node.type_name, node.name, node.meta, level = level * 2);
            for child in &node.children {
                write(child, level + 1, text);
            }
        }
        let mut text = String::new();
        write(self, 0, &mut text);
        text
    }
}

/// A field in the flat list of a serialized file.
#[derive(Clone, Debug)]
pub struct FlatNode {
    pub level: u8,
    pub type_name: Arc<str>,
    pub name: Arc<str>,
    pub byte_size: i32,
    pub version: i32,
    pub flags: u8,
    pub meta: u32,
}

/// Builds the tree of a flat list, in which the children of a field follow it and have a higher level.
pub fn build_tree(nodes: &[FlatNode]) -> Option<Arc<TypeNode>> {
    fn build(nodes: &[FlatNode], index: &mut usize) -> Arc<TypeNode> {
        let node = &nodes[*index];
        *index += 1;
        let mut children = Vec::new();
        while *index < nodes.len() && nodes[*index].level > node.level {
            children.push(build(nodes, index));
        }
        let mut result = TypeNode::new(node.type_name.clone(), node.name.clone(), node.meta, children);
        result.byte_size = node.byte_size;
        result.version = node.version;
        result.flags = node.flags;
        Arc::new(result)
    }
    (!nodes.is_empty()).then(|| build(nodes, &mut 0))
}
