//! The types of a game, no matter whether they come from .NET assemblies or from IL2CPP.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crate::ast::MethodId;

/// The position of a type in `Code`.
pub type TypeId = u32;

/// All types of a game.
#[derive(Default)]
pub struct Code {
    pub assemblies: Vec<Assembly>,
    pub types: Vec<TypeDef>,
    /// The types with a namespace and name which are not in another type.
    names: HashMap<(Arc<str>, Arc<str>), Vec<TypeId>>,
    /// Pairs of an assembly and another one which can use its internal members
    friends: OnceLock<HashSet<(u32, u32)>>,
    /// The names in the files of the game, for methods which have got another one
    former_names: HashMap<MethodId, Arc<str>>,
    /// Types which only hid what other code does, and which are not used any more
    pub needless: HashSet<TypeId>,
}

#[derive(Clone, Debug, Default)]
pub struct Assembly {
    /// Without `.dll`
    pub name: String,
    /// All types, also those in other types.
    pub types: std::ops::Range<TypeId>,
    pub attributes: Vec<Attribute>,
    /// The names of the assemblies which are used.
    pub references: Vec<String>,
    /// Whether the assembly comes with Unity, so it is not a part of the project.
    pub is_engine: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Primitive {
    Void,
    Bool,
    Char,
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
    Object,
    IntPtr,
    UIntPtr,
    TypedReference,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Primitive(Primitive),
    Class(TypeId),
    /// A type in an assembly which the game does not contain.
    Missing(Arc<MissingType>),
    Generic(Arc<(Type, Vec<Type>)>),
    Array(Arc<Type>),
    /// An array with several dimensions
    Matrix(Arc<Type>, u8),
    Pointer(Arc<Type>),
    Reference(Arc<Type>),
    /// The number of a type parameter of a class
    TypeParameter(u16),
    /// The number of a type parameter of a method
    MethodParameter(u16),
    FunctionPointer,
}

/// A type from an assembly which the game does not contain. Only its name is known.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MissingType {
    pub assembly: Arc<str>,
    pub namespace: Arc<str>,
    pub name: Arc<str>,
    /// The type which contains it
    pub parent: Option<Type>,
    pub is_value: bool,
}

/// A class, structure, interface, enumeration or delegate.
#[derive(Clone, Debug, Default)]
pub struct TypeDef {
    pub assembly: u32,
    pub namespace: Arc<str>,
    /// With the number of type parameters, for example ``List`1``
    pub name: Arc<str>,
    pub flags: u32,
    pub kind: Kind,
    pub parent: Option<Type>,
    pub interfaces: Vec<Type>,
    pub generic_parameters: Vec<GenericParameter>,
    /// The type which contains this one
    pub declaring: Option<TypeId>,
    pub nested: Vec<TypeId>,
    pub fields: Vec<Field>,
    pub methods: Vec<Method>,
    pub properties: Vec<Property>,
    pub events: Vec<Event>,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Class,
    Struct,
    Enum,
    Interface,
    Delegate,
}

#[derive(Clone, Debug, Default)]
pub struct GenericParameter {
    pub name: Arc<str>,
    pub flags: u16,
    pub constraints: Vec<Type>,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: Arc<str>,
    pub flags: u16,
    pub field_type: Type,
    pub is_volatile: bool,
    pub constant: Option<Constant>,
    /// Where the field is in structures with a fixed layout
    pub offset: Option<u32>,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug)]
pub struct Method {
    pub name: Arc<str>,
    pub flags: u16,
    pub implementation: u16,
    pub return_type: Type,
    pub parameters: Vec<Parameter>,
    pub generic_parameters: Vec<GenericParameter>,
    pub attributes: Vec<Attribute>,
    pub return_attributes: Vec<Attribute>,
    /// The methods of interfaces which it implements under another name: the interface and the name.
    pub overrides: Vec<(Type, Arc<str>)>,
    /// The library and the name of a function outside of .NET
    pub import: Option<(Arc<str>, Arc<str>)>,
    pub body: Body,
}

/// Where the code of a method is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Body {
    #[default]
    None,
    /// The offset in the file of the assembly
    Managed(u32),
    /// The address in the program
    Native(u64),
}

#[derive(Clone, Debug)]
pub struct Parameter {
    pub name: Arc<str>,
    pub flags: u16,
    pub parameter_type: Type,
    pub default: Option<Constant>,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug)]
pub struct Property {
    pub name: Arc<str>,
    pub property_type: Type,
    /// The numbers of the methods in the type
    pub getter: Option<u32>,
    pub setter: Option<u32>,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub name: Arc<str>,
    pub event_type: Type,
    pub adder: Option<u32>,
    pub remover: Option<u32>,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Constant {
    Null,
    Bool(bool),
    Char(u16),
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    String(String),
}

impl Constant {
    pub fn as_i64(&self) -> Option<i64> {
        Some(match *self {
            Self::Bool(v) => v.into(),
            Self::Char(v) | Self::U16(v) => v.into(),
            Self::I8(v) => v.into(),
            Self::U8(v) => v.into(),
            Self::I16(v) => v.into(),
            Self::I32(v) => v.into(),
            Self::U32(v) => v.into(),
            Self::I64(v) => v,
            Self::U64(v) => v as i64,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    pub attribute_type: Type,
    pub arguments: Vec<Argument>,
    /// The fields and properties which are set
    pub named: Vec<(Arc<str>, Argument)>,
    /// Old versions of IL2CPP have the arguments only in native code.
    pub is_complete: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Argument {
    Constant(Constant),
    Enum(Type, Constant),
    Type(Type),
    /// The type of the elements is `Type` if there is none.
    Array(Option<Type>, Vec<Argument>),
}

/// The bits which describe types, as in ECMA-335.
pub mod type_flags {
    pub const VISIBILITY: u32 = 7;
    pub const PUBLIC: u32 = 1;
    pub const NESTED_PUBLIC: u32 = 2;
    pub const NESTED_PRIVATE: u32 = 3;
    pub const NESTED_FAMILY: u32 = 4;
    pub const NESTED_ASSEMBLY: u32 = 5;
    pub const NESTED_FAMILY_AND_ASSEMBLY: u32 = 6;
    pub const NESTED_FAMILY_OR_ASSEMBLY: u32 = 7;
    pub const LAYOUT: u32 = 0x18;
    pub const SEQUENTIAL: u32 = 8;
    pub const EXPLICIT: u32 = 0x10;
    pub const INTERFACE: u32 = 0x20;
    pub const ABSTRACT: u32 = 0x80;
    pub const SEALED: u32 = 0x100;
    pub const SERIALIZABLE: u32 = 0x2000;
}

/// The bits which describe fields, as in ECMA-335.
pub mod field_flags {
    pub const ACCESS: u16 = 7;
    pub const PUBLIC: u16 = 6;
    pub const STATIC: u16 = 0x10;
    pub const READ_ONLY: u16 = 0x20;
    pub const CONSTANT: u16 = 0x40;
    pub const NOT_SERIALIZED: u16 = 0x80;
}

/// The bits which describe methods, as in ECMA-335.
pub mod method_flags {
    pub const ACCESS: u16 = 7;
    pub const PRIVATE: u16 = 1;
    pub const PUBLIC: u16 = 6;
    pub const STATIC: u16 = 0x10;
    pub const FINAL: u16 = 0x20;
    pub const VIRTUAL: u16 = 0x40;
    pub const NEW_SLOT: u16 = 0x100;
    pub const ABSTRACT: u16 = 0x400;
    pub const SPECIAL_NAME: u16 = 0x800;
    pub const EXTERNAL: u16 = 0x2000;
}

/// The bits which describe parameters, as in ECMA-335.
pub mod parameter_flags {
    pub const IN: u16 = 1;
    pub const OUT: u16 = 2;
    pub const OPTIONAL: u16 = 0x10;
}

/// The bits which describe type parameters, as in ECMA-335.
pub mod generic_flags {
    pub const VARIANCE: u16 = 3;
    pub const COVARIANT: u16 = 1;
    pub const CONTRAVARIANT: u16 = 2;
    pub const CLASS: u16 = 4;
    pub const STRUCT: u16 = 8;
    pub const CONSTRUCTOR: u16 = 0x10;
    /// Not a flag of .NET: `where T : unmanaged`, which IL2CPP does not store
    pub const UNMANAGED: u16 = 0x8000;
}

impl Primitive {
    /// The primitive type with a name in the namespace `System`.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "Void" => Self::Void,
            "Boolean" => Self::Bool,
            "Char" => Self::Char,
            "SByte" => Self::I8,
            "Byte" => Self::U8,
            "Int16" => Self::I16,
            "UInt16" => Self::U16,
            "Int32" => Self::I32,
            "UInt32" => Self::U32,
            "Int64" => Self::I64,
            "UInt64" => Self::U64,
            "Single" => Self::F32,
            "Double" => Self::F64,
            "String" => Self::String,
            "Object" => Self::Object,
            "IntPtr" => Self::IntPtr,
            "UIntPtr" => Self::UIntPtr,
            "TypedReference" => Self::TypedReference,
            _ => return None,
        })
    }

    pub fn system_name(self) -> &'static str {
        match self {
            Self::Void => "Void",
            Self::Bool => "Boolean",
            Self::Char => "Char",
            Self::I8 => "SByte",
            Self::U8 => "Byte",
            Self::I16 => "Int16",
            Self::U16 => "UInt16",
            Self::I32 => "Int32",
            Self::U32 => "UInt32",
            Self::I64 => "Int64",
            Self::U64 => "UInt64",
            Self::F32 => "Single",
            Self::F64 => "Double",
            Self::String => "String",
            Self::Object => "Object",
            Self::IntPtr => "IntPtr",
            Self::UIntPtr => "UIntPtr",
            Self::TypedReference => "TypedReference",
        }
    }

    /// The numbers of ECMA-335, which IL2CPP uses as well.
    pub fn from_element_type(number: u8) -> Option<Self> {
        Some(match number {
            0x01 => Self::Void,
            0x02 => Self::Bool,
            0x03 => Self::Char,
            0x04 => Self::I8,
            0x05 => Self::U8,
            0x06 => Self::I16,
            0x07 => Self::U16,
            0x08 => Self::I32,
            0x09 => Self::U32,
            0x0a => Self::I64,
            0x0b => Self::U64,
            0x0c => Self::F32,
            0x0d => Self::F64,
            0x0e => Self::String,
            0x16 => Self::TypedReference,
            0x18 => Self::IntPtr,
            0x19 => Self::UIntPtr,
            0x1c => Self::Object,
            _ => return None,
        })
    }
}

impl Type {
    pub const VOID: Type = Type::Primitive(Primitive::Void);
    pub const OBJECT: Type = Type::Primitive(Primitive::Object);
    pub const STRING: Type = Type::Primitive(Primitive::String);

    /// Replaces type parameters by types.
    pub fn substitute(&self, of_type: &[Type], of_method: &[Type]) -> Type {
        let part = |t: &Arc<Type>| Arc::new(t.substitute(of_type, of_method));
        match self {
            Type::TypeParameter(index) => of_type.get(usize::from(*index)).unwrap_or(self).clone(),
            Type::MethodParameter(index) => of_method.get(usize::from(*index)).unwrap_or(self).clone(),
            Type::Generic(generic) => {
                Type::Generic(Arc::new((generic.0.clone(), generic.1.iter().map(|t| t.substitute(of_type, of_method)).collect())))
            }
            Type::Array(element) => Type::Array(part(element)),
            Type::Matrix(element, rank) => Type::Matrix(part(element), *rank),
            Type::Pointer(element) => Type::Pointer(part(element)),
            Type::Reference(element) => Type::Reference(part(element)),
            _ => self.clone(),
        }
    }

    /// The type without type arguments
    pub fn definition(&self) -> &Type {
        match self {
            Type::Generic(generic) => &generic.0,
            _ => self,
        }
    }

    pub fn arguments(&self) -> &[Type] {
        match self {
            Type::Generic(generic) => &generic.1,
            _ => &[],
        }
    }

    pub fn has_parameters(&self) -> bool {
        match self {
            Type::TypeParameter(_) | Type::MethodParameter(_) => true,
            Type::Generic(generic) => generic.1.iter().any(Type::has_parameters),
            Type::Array(t) | Type::Matrix(t, _) | Type::Pointer(t) | Type::Reference(t) => t.has_parameters(),
            _ => false,
        }
    }
}

impl Code {
    /// Has to be called after types were added.
    pub fn index_names(&mut self) {
        self.names.clear();
        for (id, definition) in self.types.iter().enumerate() {
            if definition.declaring.is_none() {
                self.names.entry((definition.namespace.clone(), definition.name.clone())).or_default().push(id as TypeId);
            }
        }
    }

    /// Gives the methods of properties and events the names which C# expects. Tools which hide names change them on their own.
    pub fn name_accessors(&mut self) {
        for (owner, definition) in self.types.iter_mut().enumerate() {
            let methods = &mut definition.methods;
            let mut fit = |name: &mut Arc<str>, accessors: [(&str, Option<u32>); 2]| {
                let known = || accessors.iter().filter_map(|(prefix, index)| Some((*prefix, (*index)?)));
                // The name of an interface can be in front, and `get_` is behind it then.
                if name.contains('.') || known().any(|(_, index)| methods.get(index as usize).is_none_or(|m| m.name.contains('.'))) {
                    return;
                }
                // If one of the methods still has a usual name, others know it by that name. So the property gets it.
                let usual = known().find_map(|(prefix, index)| methods[index as usize].name.strip_prefix(prefix));
                if let Some(usual) = usual.filter(|usual| !usual.is_empty() && **usual != **name) {
                    *name = usual.into();
                }
                for (prefix, index) in known() {
                    let method = &mut methods[index as usize];
                    // The language has a fixed name for the new value.
                    if let Some(value) = method.parameters.last_mut().filter(|_| prefix != "get_") {
                        value.name = "value".into();
                    }
                    if method.name.strip_prefix(prefix) != Some(&**name) {
                        let former = std::mem::replace(&mut method.name, format!("{prefix}{name}").into());
                        self.former_names.insert(MethodId { owner: owner as TypeId, index }, former);
                    }
                }
            };
            definition.properties.iter_mut().for_each(|p| fit(&mut p.name, [("get_", p.getter), ("set_", p.setter)]));
            definition.events.iter_mut().for_each(|e| fit(&mut e.name, [("add_", e.adder), ("remove_", e.remover)]));
        }
    }

    /// Whether the files of the game use a name for a method
    pub fn is_called(&self, id: MethodId, name: &str) -> bool {
        let former = self.former_names.get(&id);
        **former.unwrap_or(&self.types[id.owner as usize].methods[id.index as usize].name) == *name
    }

    /// Whether an assembly gives another one access to its internal members. The attributes must be known before the first call.
    pub fn is_friend(&self, assembly: u32, other: u32) -> bool {
        self.friends().contains(&(assembly, other))
    }

    /// Pairs of an assembly and another one which can use its internal members
    pub fn friends(&self) -> &HashSet<(u32, u32)> {
        self.friends.get_or_init(|| {
            let mut result = HashSet::new();
            for (index, assembly) in self.assemblies.iter().enumerate() {
                for attribute in &assembly.attributes {
                    let is_friend = self.name_of(&attribute.attribute_type).is_some_and(|(_, name)| name == "InternalsVisibleToAttribute");
                    if let Some(Argument::Constant(Constant::String(name))) = attribute.arguments.first().filter(|_| is_friend) {
                        let name = name.split(',').next().unwrap_or_default().trim();
                        let others = self.assemblies.iter().enumerate().filter(|(_, other)| other.name == name);
                        result.extend(others.map(|(other, _)| (index as u32, other as u32)));
                    }
                }
            }
            result
        })
    }

    pub fn get(&self, id: TypeId) -> &TypeDef {
        &self.types[id as usize]
    }

    /// Finds a type in an assembly. The name of a type in another type follows after `/` or `+`.
    pub fn find(&self, assembly: Option<&str>, namespace: &str, name: &str) -> Option<TypeId> {
        let mut parts = name.split(['/', '+']);
        let key = (Arc::from(namespace), Arc::from(parts.next()?));
        let candidates = self.names.get(&key)?;
        let is_there = |&&id: &&TypeId| assembly.is_none_or(|a| self.assemblies[self.get(id).assembly as usize].name == a);
        let mut result = *candidates.iter().find(is_there)?;
        for part in parts {
            result = *self.get(result).nested.iter().find(|&&id| &*self.get(id).name == part)?;
        }
        Some(result)
    }

    pub fn assembly_name(&self, id: TypeId) -> &str {
        &self.assemblies[self.get(id).assembly as usize].name
    }

    /// The definition of a type, also of primitive types.
    pub fn definition(&self, of: &Type) -> Option<TypeId> {
        match of.definition() {
            Type::Class(id) => Some(*id),
            Type::Primitive(primitive) => self.find(None, "System", primitive.system_name()),
            _ => None,
        }
    }

    /// The namespace and name of a class.
    pub fn name_of<'a>(&'a self, of: &'a Type) -> Option<(&'a str, &'a str)> {
        match of.definition() {
            Type::Class(id) => Some((&self.get(*id).namespace, &self.get(*id).name)),
            Type::Missing(missing) => Some((&missing.namespace, &missing.name)),
            Type::Primitive(primitive) => Some(("System", primitive.system_name())),
            _ => None,
        }
    }

    /// Whether this is the type with a name, no matter which type arguments it has.
    pub fn is(&self, of: &Type, namespace: &str, name: &str) -> bool {
        self.name_of(of) == Some((namespace, name))
    }

    /// The type which a type is derived from.
    pub fn parent(&self, of: &Type) -> Option<Type> {
        let parent = self.get(self.definition(of)?).parent.as_ref()?;
        Some(parent.substitute(of.arguments(), &[]))
    }

    /// Whether a type or a type it is derived from has this name.
    pub fn inherits(&self, of: &Type, namespace: &str, name: &str) -> bool {
        let mut current = Some(of.clone());
        // The limit is for damaged files.
        for _ in 0..100 {
            let Some(t) = current else { return false };
            if self.is(&t, namespace, name) {
                return true;
            }
            current = self.parent(&t);
        }
        false
    }

    pub fn is_value_type(&self, of: &Type) -> bool {
        match of.definition() {
            Type::Primitive(p) => !matches!(p, Primitive::String | Primitive::Object | Primitive::Void),
            Type::Class(id) => matches!(self.get(*id).kind, Kind::Struct | Kind::Enum),
            Type::Missing(missing) => missing.is_value,
            _ => false,
        }
    }

    /// The type of the values of an enumeration.
    pub fn enum_type(&self, of: &Type) -> Option<Primitive> {
        let Type::Class(id) = of.definition() else { return None };
        let definition = self.get(*id);
        if definition.kind != Kind::Enum {
            return None;
        }
        let value = definition.fields.iter().find(|f| f.flags & field_flags::STATIC == 0)?;
        match value.field_type {
            Type::Primitive(primitive) => Some(primitive),
            _ => None,
        }
    }
}

pub fn has_attribute(code: &Code, attributes: &[Attribute], name: &str) -> bool {
    attributes.iter().any(|a| code.name_of(&a.attribute_type).is_some_and(|(_, n)| n == name))
}
