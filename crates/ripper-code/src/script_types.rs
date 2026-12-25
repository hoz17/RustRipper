//! Finds out which fields of a script Unity stores, and in which format.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use ripper_core::{ScriptFields, ScriptTypes};
use ripper_io::UnityVersion;
use ripper_io::tpk::TypeDatabase;
use ripper_io::types::{ALIGN, FLOW_MAPPING, TypeNode};

use crate::model::*;

/// The types of the engine whose data has its own format.
const ENGINE_TYPES: [(&str, &str); 22] = [
    ("GUID", "GUID"),
    ("Hash128", "Hash128"),
    ("Vector2", "Vector2f"),
    ("Vector2Int", "int2_storage"),
    ("Vector3", "Vector3f"),
    ("Vector3Int", "int3_storage"),
    ("Vector4", "Vector4f"),
    ("Rect", "Rectf"),
    ("Bounds", "AABB"),
    ("BoundsInt", "BoundsInt"),
    ("Quaternion", "Quaternionf"),
    ("Matrix4x4", "Matrix4x4f"),
    ("Color", "ColorRGBA"),
    ("Color32", "ColorRGBA"),
    ("LayerMask", "BitField"),
    ("RenderingLayerMask", "RenderingLayerMask"),
    ("AnimationCurve", "AnimationCurve"),
    ("Gradient", "Gradient"),
    ("RectOffset", "RectOffset"),
    ("GUIStyle", "GUIStyle"),
    ("PropertyName", "PropertyName"),
    ("SphericalHarmonicsL2", "SphericalHarmonicsL2"),
];

/// Types without the attribute `Serializable` which are stored anyway, with all of their fields.
const SERIALIZABLE_VALUES: [&str; 14] = [
    "Vector3",
    "Vector2",
    "Vector4",
    "Rect",
    "RectInt",
    "Quaternion",
    "Matrix4x4",
    "Color",
    "Color32",
    "LayerMask",
    "Bounds",
    "BoundsInt",
    "Vector3Int",
    "Vector2Int",
];

const ENGINE: &str = "UnityEngine";

/// A field which is stored
#[derive(Clone, Debug)]
struct Stored {
    name: Arc<str>,
    kind: StoredKind,
    /// How many arrays or lists are around the values
    depth: u32,
}

#[derive(Clone, Debug)]
enum StoredKind {
    Primitive(Primitive),
    /// A reference to an object of the engine
    Pointer,
    Engine(&'static str),
    Object(Type),
    /// A field with the attribute `SerializeReference`
    Reference,
}

/// Creates type trees for scripts from their code. Release builds do not store them.
pub struct ScriptTypeFinder {
    code: Arc<Code>,
    version: UnityVersion,
    engine: OnceLock<HashMap<&'static str, Arc<TypeNode>>>,
    fields: Mutex<HashMap<Type, Arc<Vec<Stored>>>>,
}

fn node(type_name: &str, name: &str, meta: u32, children: Vec<Arc<TypeNode>>) -> Arc<TypeNode> {
    Arc::new(TypeNode::new(type_name.into(), name.into(), meta, children))
}

fn array(name: &str, element: Arc<TypeNode>) -> Arc<TypeNode> {
    node("vector", name, ALIGN, vec![node("Array", "Array", ALIGN, vec![node("int", "size", 0, Vec::new()), element])])
}

fn string(name: &str) -> Arc<TypeNode> {
    let content = vec![node("int", "size", 0, Vec::new()), node("char", "data", 0, Vec::new())];
    node("string", name, 0, vec![node("Array", "Array", ALIGN, content)])
}

/// The same field with another name
fn rename(source: &TypeNode, name: &str, meta: u32) -> Arc<TypeNode> {
    Arc::new(TypeNode { name: name.into(), meta: source.meta & FLOW_MAPPING | meta, ..source.clone() })
}

fn find_node(node: &Arc<TypeNode>, is_wanted: &dyn Fn(&TypeNode) -> bool) -> Option<Arc<TypeNode>> {
    if is_wanted(node) {
        return Some(node.clone());
    }
    node.children.iter().find_map(|child| find_node(child, is_wanted))
}

impl ScriptTypeFinder {
    pub fn new(code: Arc<Code>, version: UnityVersion) -> Self {
        Self { code, version, engine: OnceLock::new(), fields: Mutex::default() }
    }

    /// The formats of the types of the engine. Other classes of the engine have fields with them.
    fn engine_types(&self) -> &HashMap<&'static str, Arc<TypeNode>> {
        self.engine.get_or_init(|| {
            let database = TypeDatabase::get();
            let mut ids: Vec<i32> = database.class_ids().collect();
            ids.sort_unstable();
            let trees: Vec<_> = ids.iter().filter_map(|&id| database.release_type(id, self.version)).collect();
            let find = |is_wanted: &dyn Fn(&TypeNode) -> bool| trees.iter().find_map(|tree| find_node(tree, is_wanted));
            let number = |name: &str| node("int", name, 0, Vec::new());
            let vector = |name: &str, parts: &[&str]| node("int_storage", name, FLOW_MAPPING, parts.iter().map(|p| number(p)).collect());
            let pointer = || pointer(self.version, "data");
            let color = find(&|n| &*n.type_name == "ColorRGBA" && n.children.len() == 4);
            let offset = |name: &str| node("RectOffset", name, 0, ["m_Left", "m_Right", "m_Top", "m_Bottom"].map(number).to_vec());
            let mut result = HashMap::new();
            for (name, type_name) in ENGINE_TYPES {
                let found = match name {
                    "Vector2Int" => Some(vector("data", &["x", "y"])),
                    "Vector3Int" => Some(vector("data", &["x", "y", "z"])),
                    "BoundsInt" => {
                        Some(node("BoundsInt", "data", 0, vec![vector("m_Position", &["x", "y", "z"]), vector("m_Size", &["x", "y", "z"])]))
                    }
                    "RectOffset" => Some(offset("data")),
                    "PropertyName" => Some(string("data")),
                    // Its only field is private and has no attribute.
                    "RenderingLayerMask" => Some(node(type_name, "data", 0, vec![node("unsigned int", "m_Bits", 0, Vec::new())])),
                    "Color" => color.clone(),
                    "Color32" => {
                        let mut value =
                            TypeNode::new("ColorRGBA".into(), "data".into(), 0, vec![node("unsigned int", "rgba", 0, Vec::new())]);
                        value.version = 2;
                        Some(Arc::new(value))
                    }
                    "AnimationCurve" => find(&|n| {
                        let value = || n.child("m_Curve")?.element()?.child("value").cloned();
                        &*n.type_name == type_name && value().is_some_and(|v| &*v.type_name == "float")
                    }),
                    "GUIStyle" => color.as_ref().map(|color| {
                        let state = |name: &str| {
                            node("GUIStyleState", name, 0, vec![rename(&pointer(), "m_Background", 0), rename(color, "m_TextColor", 0)])
                        };
                        let bit = |name: &str, meta: u32| node("bool", name, meta, Vec::new());
                        let float = |name: &str| node("float", name, 0, Vec::new());
                        let mut children = vec![string("m_Name")];
                        children.extend(
                            ["m_Normal", "m_Hover", "m_Active", "m_Focused", "m_OnNormal", "m_OnHover", "m_OnActive", "m_OnFocused"]
                                .map(state),
                        );
                        children.extend(["m_Border", "m_Margin", "m_Padding", "m_Overflow"].map(offset));
                        children.push(rename(&pointer(), "m_Font", 0));
                        children.extend(["m_FontSize", "m_FontStyle", "m_Alignment"].map(number));
                        children.extend([bit("m_WordWrap", 0), bit("m_RichText", ALIGN)]);
                        children.extend(["m_TextClipping", "m_ImagePosition"].map(number));
                        children.push(node("Vector2f", "m_ContentOffset", FLOW_MAPPING, vec![float("x"), float("y")]));
                        children.extend([float("m_FixedWidth"), float("m_FixedHeight")]);
                        children.extend([bit("m_StretchWidth", 0), bit("m_StretchHeight", ALIGN)]);
                        node("GUIStyle", "data", 0, children)
                    }),
                    _ => find(&|n| &*n.type_name == type_name),
                };
                if let Some(found) = found {
                    result.insert(name, found);
                }
            }
            result
        })
    }

    fn is_since(&self, major: u16, minor: u16) -> bool {
        self.version >= UnityVersion::new(major, minor, 0)
    }

    fn is_collection<'a>(&self, of: &'a Type) -> Option<&'a Type> {
        match of {
            Type::Array(element) => Some(element),
            Type::Generic(generic) if self.code.is(&generic.0, "System.Collections.Generic", "List`1") => generic.1.first(),
            _ => None,
        }
    }

    fn is_dictionary(&self, of: &Type) -> bool {
        self.code.is(of, "System.Collections.Generic", "Dictionary`2")
    }

    fn is_unity_object(&self, of: &Type) -> bool {
        self.code.inherits(of, ENGINE, "Object")
    }

    fn is_stored_primitive(&self, primitive: Primitive) -> bool {
        use Primitive::*;
        match primitive {
            Bool | U8 | I32 | F32 | F64 | String => true,
            I8 | I16 | U16 | U32 => self.is_since(5, 0),
            Char | I64 | U64 => self.is_since(2017, 1),
            _ => false,
        }
    }

    /// Whether a class or structure of a script can be stored as a part of another object.
    fn is_serializable(&self, of: &Type) -> bool {
        let Type::Class(id) = of.definition() else { return false };
        let definition = self.code.get(*id);
        let (namespace, name) = (&*definition.namespace, &*definition.name);
        if namespace == ENGINE && name == "ExposedReference`1" {
            return true;
        }
        if of.has_parameters() || definition.kind == Kind::Enum || namespace == "System" || namespace.starts_with("System.") {
            return false;
        }
        if namespace == ENGINE && matches!(name, "MonoBehaviour" | "ScriptableObject") {
            return false;
        }
        if namespace == ENGINE && SERIALIZABLE_VALUES.contains(&name) {
            return true;
        }
        definition.flags & type_flags::SERIALIZABLE != 0
            && definition.flags & type_flags::ABSTRACT == 0
            && definition.kind != Kind::Interface
            && !has_attribute(&self.code, &definition.attributes, "CompilerGeneratedAttribute")
            && (self.is_since(2020, 1) || of.arguments().is_empty())
            && (definition.kind != Kind::Struct || self.is_since(4, 5))
    }

    /// Finds out how a value is stored, if it can be.
    fn find_kind(&self, of: &Type) -> Option<StoredKind> {
        match of {
            Type::Primitive(primitive) => self.is_stored_primitive(*primitive).then_some(StoredKind::Primitive(*primitive)),
            Type::Class(_) | Type::Generic(_) => {
                if let Some(primitive) = self.code.enum_type(of) {
                    return self.is_stored_primitive(primitive).then_some(StoredKind::Primitive(primitive));
                }
                if self.is_dictionary(of) || self.code.inherits(of, "System", "Delegate") {
                    return None;
                }
                let (namespace, name) = self.code.name_of(of)?;
                let is_engine = namespace == ENGINE || namespace == "UnityEngine.Rendering" && name == "SphericalHarmonicsL2";
                if let Some((name, _)) = ENGINE_TYPES.iter().find(|(n, _)| is_engine && *n == name) {
                    return Some(StoredKind::Engine(name));
                }
                if self.is_unity_object(of) || namespace == ENGINE && name == "LazyLoadReference`1" {
                    return Some(StoredKind::Pointer);
                }
                self.is_serializable(of).then(|| StoredKind::Object(of.clone()))
            }
            _ => None,
        }
    }

    fn find_field(&self, owner: &Type, field: &Field) -> Option<Stored> {
        use field_flags::*;
        if field.flags & (STATIC | READ_ONLY | CONSTANT | NOT_SERIALIZED) != 0 {
            return None;
        }
        let has = |name: &str| has_attribute(&self.code, &field.attributes, name);
        let is_reference = has("SerializeReference");
        let has_public_fields = || self.code.name_of(owner).is_some_and(|(s, n)| s == ENGINE && SERIALIZABLE_VALUES.contains(&n));
        if field.flags & ACCESS != PUBLIC && !is_reference && !has("SerializeField") && !has_public_fields() {
            return None;
        }
        let field_type = field.field_type.substitute(owner.arguments(), &[]);
        let mut element = &field_type;
        let mut depth = 0;
        if has("FixedBufferAttribute") {
            let id = self.code.definition(element)?;
            let first = self.code.get(id).fields.first()?;
            return Some(Stored { name: field.name.clone(), kind: self.find_kind(&first.field_type)?, depth: 1 });
        }
        if let Some(inner) = self.is_collection(element) {
            (element, depth) = (inner, 1);
            // Only one level is stored.
            if self.is_collection(element).is_some() && !is_reference {
                return None;
            }
        }
        let mut core = element;
        while let Some(inner) = self.is_collection(core) {
            core = inner;
            depth += 1;
        }
        let kind = if is_reference && !self.is_unity_object(core) {
            if self.is_dictionary(core) || matches!(core, Type::Missing(_) | Type::Pointer(_) | Type::Matrix(..)) {
                return None;
            }
            StoredKind::Reference
        } else {
            self.find_kind(element)?
        };
        Some(Stored { name: field.name.clone(), kind, depth })
    }

    /// All stored fields of a type and of the types it is derived from, including those which lead back to the type.
    fn find_fields(&self, of: &Type) -> Arc<Vec<Stored>> {
        if let Some(fields) = self.fields.lock().unwrap().get(of) {
            return fields.clone();
        }
        let mut result = Vec::new();
        if let Some(parent) = self.code.parent(of).filter(|p| p != of) {
            result.extend(self.find_fields(&parent).iter().cloned());
        }
        if let Type::Class(id) = of.definition() {
            result.extend(self.code.get(*id).fields.iter().filter_map(|field| self.find_field(of, field)));
        }
        let result = Arc::new(result);
        self.fields.lock().unwrap().insert(of.clone(), result.clone());
        result
    }

    /// Whether an object of one type contains an object of another type. Such fields are not stored if they contain themselves.
    fn contains(&self, outer: &Type, inner: &Type) -> bool {
        let mut seen = HashSet::new();
        let mut open = vec![outer.clone()];
        while let Some(current) = open.pop() {
            if current == *inner {
                return true;
            }
            if seen.insert(current.clone()) {
                open.extend(self.find_fields(&current).iter().filter_map(|f| match &f.kind {
                    StoredKind::Object(t) => Some(t.clone()),
                    _ => None,
                }));
            }
        }
        false
    }

    fn nodes(&self, of: &Type, depth: u32, has_references: &mut bool) -> Vec<Arc<TypeNode>> {
        let limit = if self.is_since(2020, 2) { 10 } else { 7 };
        let mut result = Vec::new();
        for field in self.find_fields(of).iter() {
            if depth > limit && (field.depth > 0 || matches!(field.kind, StoredKind::Object(_))) {
                continue;
            }
            // The items of arrays have no padding.
            let name = if field.depth > 0 { "data" } else { &*field.name };
            let meta = if field.depth > 0 { 0 } else { ALIGN };
            let mut value = match &field.kind {
                StoredKind::Primitive(Primitive::String) => rename(&string(name), name, meta),
                StoredKind::Primitive(primitive) => node(primitive_name(*primitive), name, meta, Vec::new()),
                StoredKind::Pointer => rename(&pointer(self.version, name), name, meta),
                StoredKind::Engine(engine) => match self.engine_types().get(engine) {
                    Some(found) => rename(found, name, meta | found.meta & ALIGN),
                    None => continue,
                },
                StoredKind::Reference => {
                    *has_references = true;
                    let (id, kind) = if self.is_since(2021, 2) { ("rid", "SInt64") } else { ("id", "int") };
                    node("managedReference", name, meta, vec![node(kind, id, 0, Vec::new())])
                }
                StoredKind::Object(inner) => {
                    if self.contains(inner, of) {
                        continue;
                    }
                    let type_name = self.code.name_of(inner).map_or("Object", |(_, name)| name);
                    node(type_name, name, meta, self.nodes(inner, depth + 1, has_references))
                }
            };
            for level in (0..field.depth).rev() {
                value = array(if level == 0 { &field.name } else { "data" }, value);
            }
            result.push(value);
        }
        result
    }
}

fn pointer(version: UnityVersion, name: &str) -> Arc<TypeNode> {
    let number = if version >= UnityVersion::new(5, 0, 0) { "SInt64" } else { "int" };
    node("PPtr<Object>", name, 0, vec![node("int", "m_FileID", 0, Vec::new()), node(number, "m_PathID", 0, Vec::new())])
}

fn primitive_name(primitive: Primitive) -> &'static str {
    match primitive {
        Primitive::Bool | Primitive::U8 => "UInt8",
        Primitive::Char | Primitive::U16 => "UInt16",
        Primitive::I8 => "SInt8",
        Primitive::I16 => "SInt16",
        Primitive::U32 => "unsigned int",
        Primitive::I64 => "SInt64",
        Primitive::U64 => "UInt64",
        Primitive::F32 => "float",
        Primitive::F64 => "double",
        _ => "int",
    }
}

impl ScriptTypes for ScriptTypeFinder {
    fn fields(&self, assembly: &str, namespace: &str, class: &str) -> Option<ScriptFields> {
        let id = self.code.find(Some(assembly), namespace, class).or_else(|| self.code.find(None, namespace, class))?;
        let mut has_references = false;
        let fields = self.nodes(&Type::Class(id), 0, &mut has_references);
        Some(ScriptFields { fields, has_references })
    }
}
