//! Finds the shortest names with which types can be written at a place in the source code.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use crate::model::*;

/// The types and namespaces of a game by name
pub struct NameIndex {
    types: HashMap<Arc<str>, Vec<TypeId>>,
    namespaces: HashSet<Arc<str>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Meaning {
    Type(TypeId),
    Namespace,
    /// A type parameter or several types
    Other,
    Nothing,
}

const KEYWORDS: &str = " abstract as base bool break byte case catch char checked class const continue decimal default delegate do double \
    else enum event explicit extern false finally fixed float for foreach goto if implicit in int interface internal is lock long \
    namespace new null object operator out override params private protected public readonly ref return sbyte sealed short sizeof \
    stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using virtual void volatile while ";

/// The public types of .NET and the engine in a line for each namespace, from the example `type_names`. Builds do not contain
/// the types which the game does not use, but the project does.
const PUBLIC_TYPES: &str = include_str!("../data/type_names.txt");

/// The same for packages
const PACKAGE_TYPES: &str =
    "UnityEngine.UI: Button Dropdown Graphic Image InputField Mask Outline Scrollbar Selectable Shadow Slider Text Toggle";

/// The namespaces which have a public type with a name
fn public_namespaces(name: &str) -> &'static [&'static str] {
    static NAMES: LazyLock<HashMap<&str, Vec<&str>>> = LazyLock::new(|| {
        let mut result: HashMap<&str, Vec<&str>> = HashMap::new();
        for (namespace, names) in PUBLIC_TYPES.lines().chain([PACKAGE_TYPES]).filter_map(|line| line.split_once(": ")) {
            names.split_ascii_whitespace().for_each(|name| result.entry(name).or_default().push(namespace));
        }
        result
    });
    NAMES.get(name).map_or(&[], Vec::as_slice)
}

/// Makes a name which is allowed in C#. Compilers and tools which hide names create others.
pub fn identifier(name: &str) -> String {
    let is_start = |c: char| c == '_' || c.is_alphabetic();
    // `_ = value` would mean a type with the name `_` everywhere in the project.
    if name.is_empty() {
        return "__".to_owned();
    }
    if name.contains([' ', '\0']) {
        return format!("_{}", name.replace([' ', '\0'], "_"));
    }
    if name.starts_with(is_start) && name.chars().all(|c| is_start(c) || c.is_numeric()) {
        let is_keyword = name.is_ascii() && KEYWORDS.split_ascii_whitespace().any(|k| k == name);
        return if is_keyword { format!("@{name}") } else { name.to_owned() };
    }
    let mut result: String = name.chars().map(|c| if is_start(c) || c.is_numeric() { c } else { '_' }).collect();
    if !result.starts_with(is_start) || result == "_" {
        result.insert(0, '_');
    }
    // Names which only differ in the characters which are not allowed have to stay different.
    if name.contains(|c: char| !c.is_ascii()) {
        let hash = name.chars().fold(0x811C_9DC5u32, |hash, c| (hash ^ c as u32).wrapping_mul(0x0100_0193));
        result = format!("{}_{hash:08X}", result.trim_end_matches('_'));
    }
    result
}

/// The names of the parameters of a method. Tools which hide names can give several parameters the same name.
pub fn parameter_names(method: &Method) -> Vec<String> {
    let mut result: Vec<String> = Vec::with_capacity(method.parameters.len());
    for (index, parameter) in method.parameters.iter().enumerate() {
        let mut name = if parameter.name.is_empty() { format!("p{index}") } else { parameter.name.to_string() };
        while result.contains(&name) {
            name = format!("{name}{index}");
        }
        result.push(name);
    }
    result
}

/// The name of a type without the number of type parameters
pub fn short_name(name: &str) -> &str {
    match name.split('`').next().unwrap_or(name) {
        // The same as for other names which would become `_`
        "_" => "__",
        short => short,
    }
}

/// How many type parameters a type has without those of the types around it
pub fn own_parameter_count(name: &str) -> usize {
    name.split_once('`').and_then(|(_, count)| count.parse().ok()).unwrap_or(0)
}

/// Whether a name was made by the compiler
pub fn is_generated_name(name: &str) -> bool {
    // Burst puts the code of a method into a second one and calls it through a type for the method.
    let is_burst = || ["$BurstManaged", "$BurstDirectCall", "$PostfixBurstDelegate"].iter().any(|end| name.ends_with(end));
    name.starts_with('<') || is_burst() || name.contains("$<") || name.starts_with("__StaticArrayInitTypeSize") || name.starts_with("CS$")
}

impl NameIndex {
    pub fn new(code: &Code) -> Self {
        let mut types: HashMap<Arc<str>, Vec<TypeId>> = HashMap::new();
        let mut namespaces = HashSet::new();
        for (id, definition) in code.types.iter().enumerate().filter(|(_, t)| t.declaring.is_none()) {
            types.entry(definition.name.clone()).or_default().push(id as TypeId);
            let mut namespace = &*definition.namespace;
            while !namespace.is_empty() && namespaces.insert(namespace.into()) {
                namespace = namespace.rsplit_once('.').map_or("", |(outer, _)| outer);
            }
        }
        Self { types, namespaces }
    }
}

/// A place in a source file
pub struct Scope<'a> {
    pub code: &'a Code,
    index: &'a NameIndex,
    assembly: u32,
    namespace: Arc<str>,
    /// The types around the place
    pub types: Vec<TypeId>,
    /// Whether the place is before the members of the last type. Its nested types have no short names there.
    pub is_head: bool,
    /// Whether the next name needs its namespace because something else has the same name
    is_hidden: bool,
    /// The type parameters of the methods around the place
    pub method_parameters: Vec<Arc<str>>,
    /// The namespaces at the top of the file
    pub usings: BTreeSet<Arc<str>>,
}

impl<'a> Scope<'a> {
    pub fn new(code: &'a Code, index: &'a NameIndex, file_type: TypeId) -> Self {
        let definition = code.get(file_type);
        Self {
            code,
            index,
            assembly: definition.assembly,
            namespace: definition.namespace.clone(),
            types: Vec::new(),
            is_head: false,
            is_hidden: false,
            method_parameters: Vec::new(),
            usings: BTreeSet::new(),
        }
    }

    fn is_visible(&self, id: TypeId) -> bool {
        let definition = self.code.get(id);
        definition.assembly == self.assembly
            || self.code.is_friend(definition.assembly, self.assembly)
            || definition.flags & type_flags::VISIBILITY == type_flags::PUBLIC && self.is_referenced(definition.assembly)
    }

    fn is_referenced(&self, assembly: u32) -> bool {
        let name = &self.code.assemblies[assembly as usize].name;
        let own = &self.code.assemblies[self.assembly as usize];
        let references = &own.references;
        // Scripts without an assembly definition can use all others of the project, also those which the build does not mention.
        if own.name.starts_with("Assembly-CSharp") && !name.starts_with("Assembly-CSharp") {
            return true;
        }
        // Projects can use all parts of the engine.
        references.is_empty() || references.contains(name) || ["UnityEngine", "System", "mscorlib"].iter().any(|n| name.starts_with(n))
    }

    /// What a name with the number of type parameters means.
    fn find(&self, name: &str) -> Meaning {
        let is_generic = name.contains('`');
        for (place, &id) in self.types.iter().enumerate().rev() {
            if !is_generic && self.code.get(id).generic_parameters.iter().any(|p| &*p.name == name) {
                return Meaning::Other;
            }
            let mut current = Some(id).filter(|_| !self.is_head || place + 1 < self.types.len());
            for _ in 0..100 {
                let Some(owner) = current else { break };
                let definition = self.code.get(owner);
                if let Some(&nested) = definition.nested.iter().find(|&&n| *self.code.get(n).name == *name) {
                    return Meaning::Type(nested);
                }
                current = definition.parent.as_ref().and_then(|p| self.code.definition(p));
            }
        }
        if !is_generic && self.method_parameters.iter().any(|p| **p == *name) {
            return Meaning::Other;
        }
        let candidates = self.index.types.get(name).map_or(&[][..], Vec::as_slice);
        let in_namespace = |namespace: &str| {
            let mut found = candidates.iter().filter(|&&id| *self.code.get(id).namespace == *namespace && self.is_visible(id));
            let first = found.next()?;
            // A type of the same assembly is used if there are several.
            Some(found.chain([first]).copied().find(|&id| self.code.get(id).assembly == self.assembly).unwrap_or(*first))
        };
        let mut namespace = &*self.namespace;
        loop {
            if let Some(id) = in_namespace(namespace) {
                return Meaning::Type(id);
            }
            let is_namespace = !is_generic
                && if namespace.is_empty() {
                    self.index.namespaces.contains(name)
                } else {
                    self.index.namespaces.contains(format!("{namespace}.{name}").as_str())
                };
            if is_namespace {
                return Meaning::Namespace;
            }
            if namespace.is_empty() {
                break;
            }
            namespace = namespace.rsplit_once('.').map_or("", |(outer, _)| outer);
        }
        let mut result = Meaning::Nothing;
        for &id in candidates {
            if self.usings.contains(&self.code.get(id).namespace) && self.is_visible(id) {
                result = match result {
                    Meaning::Nothing => Meaning::Type(id),
                    // The same type in several assemblies
                    Meaning::Type(other) if self.code.get(other).namespace == self.code.get(id).namespace => result,
                    _ => return Meaning::Other,
                };
            }
        }
        // Builds do not contain types which the game does not use, but the project of the editor does.
        // The libraries in a build can also have an internal type with the same name.
        let is_missing = |namespace: &str| !candidates.iter().any(|&id| *self.code.get(id).namespace == *namespace && self.is_visible(id));
        let is_elsewhere = public_namespaces(name).iter().any(|namespace| self.usings.contains(*namespace) && is_missing(namespace));
        if is_elsewhere && matches!(result, Meaning::Type(_)) { Meaning::Other } else { result }
    }

    /// Adds the name of a type in front of one of its members to a text.
    pub fn write_target(&mut self, text: &mut String, of: &Type) {
        self.is_hidden = self.hides(of);
        self.write(text, of);
        self.is_hidden = false;
    }

    /// Whether a type around the place has a member with the same name as a type
    fn hides(&self, of: &Type) -> bool {
        let Type::Class(mut id) = *of.definition() else { return false };
        while let Some(outer) = self.code.get(id).declaring {
            if self.types.contains(&outer) {
                break;
            }
            id = outer;
        }
        let name = short_name(&self.code.get(id).name);
        for &place in &self.types {
            let mut current = Some(place);
            for _ in 0..100 {
                let Some(owner) = current else { break };
                let definition = self.code.get(owner);
                // A member can have the name of its own type.
                let is_other = |t: &Type| *t.definition() != *of.definition();
                if definition.methods.iter().any(|m| *m.name == *name)
                    || definition.fields.iter().any(|f| *f.name == *name && is_other(&f.field_type))
                    || definition.properties.iter().any(|p| *p.name == *name && is_other(&p.property_type))
                {
                    return true;
                }
                current = definition.parent.as_ref().and_then(|p| self.code.definition(p));
            }
        }
        false
    }

    /// Adds the name of a type to a text.
    pub fn write(&mut self, text: &mut String, of: &Type) {
        match of {
            Type::Primitive(primitive) => {
                let name = keyword(*primitive);
                if matches!(primitive, Primitive::IntPtr | Primitive::UIntPtr | Primitive::TypedReference) {
                    self.usings.insert("System".into());
                }
                text.push_str(name);
            }
            Type::Class(_) | Type::Missing(_) => self.write_class(text, of, &[]),
            Type::Generic(generic) => {
                let (definition, arguments) = &**generic;
                match self.code.name_of(definition) {
                    Some(("System", "Nullable`1")) if arguments.len() == 1 => {
                        self.write(text, &arguments[0]);
                        text.push('?');
                    }
                    Some(("System", name)) if name.starts_with("ValueTuple`") && (2..8).contains(&arguments.len()) => {
                        text.push('(');
                        self.write_list(text, arguments);
                        text.push(')');
                    }
                    _ => self.write_class(text, definition, arguments),
                }
            }
            Type::Array(_) | Type::Matrix(..) => {
                let mut ranks = String::new();
                let mut inner = of;
                loop {
                    match inner {
                        Type::Array(element) => {
                            ranks.push_str("[]");
                            inner = element;
                        }
                        Type::Matrix(element, rank) => {
                            ranks.push('[');
                            ranks.extend((1..*rank).map(|_| ','));
                            ranks.push(']');
                            inner = element;
                        }
                        _ => break,
                    }
                }
                self.write(text, inner);
                text.push_str(&ranks);
            }
            Type::Pointer(element) => {
                self.write(text, element);
                text.push('*');
            }
            Type::Reference(element) => {
                text.push_str("ref ");
                self.write(text, element);
            }
            Type::TypeParameter(index) => {
                let parameter = self.types.last().and_then(|&t| self.code.get(t).generic_parameters.get(usize::from(*index)));
                text.push_str(&parameter.map_or_else(|| format!("T{index}"), |p| identifier(&p.name)));
            }
            Type::MethodParameter(index) => {
                let parameter = self.method_parameters.get(usize::from(*index));
                text.push_str(&parameter.map_or_else(|| format!("TMethod{index}"), |p| identifier(p)));
            }
            Type::FunctionPointer => text.push_str("void*"),
        }
    }

    fn write_list(&mut self, text: &mut String, types: &[Type]) {
        for (index, item) in types.iter().enumerate() {
            if index > 0 {
                text.push_str(", ");
            }
            self.write(text, item);
        }
    }

    fn write_class(&mut self, text: &mut String, of: &Type, arguments: &[Type]) {
        // The types around the type, beginning with the outermost one
        let mut chain = vec![of.clone()];
        loop {
            let outer = match chain.last() {
                Some(Type::Class(id)) => self.code.get(*id).declaring.map(Type::Class),
                Some(Type::Missing(missing)) => missing.parent.as_ref().map(|p| p.definition().clone()),
                _ => None,
            };
            match outer {
                Some(outer) if chain.len() < 30 => chain.push(outer),
                _ => break,
            }
        }
        chain.reverse();
        let names: Vec<Arc<str>> = chain
            .iter()
            .map(|t| match t {
                Type::Class(id) => self.code.get(*id).name.clone(),
                Type::Missing(missing) => missing.name.clone(),
                _ => "".into(),
            })
            .collect();
        let counts: Vec<usize> = names.iter().map(|n| own_parameter_count(n)).collect();
        // The innermost part with which the name can begin
        let mut start = 0;
        let is_hidden = std::mem::take(&mut self.is_hidden);
        for part in (1..chain.len()).rev().filter(|_| !is_hidden) {
            let Type::Class(id) = &chain[part] else { continue };
            let outer_count: usize = counts[..part].iter().sum();
            let is_same = arguments.iter().take(outer_count).enumerate().all(|(i, t)| *t == Type::TypeParameter(i as u16));
            if is_same && self.find(&names[part]) == Meaning::Type(*id) {
                start = part;
                break;
            }
        }
        if start == 0 {
            self.write_namespace(text, &chain[0], &names[0], is_hidden);
        }
        let mut used: usize = counts[..start].iter().sum();
        for part in start..chain.len() {
            if part > start {
                text.push('.');
            }
            text.push_str(&identifier(short_name(&names[part])));
            if counts[part] > 0 {
                text.push('<');
                if arguments.is_empty() {
                    text.extend((1..counts[part]).map(|_| ','));
                } else {
                    let end = (used + counts[part]).min(arguments.len());
                    self.write_list(text, &arguments[used.min(end)..end]);
                }
                text.push('>');
            }
            used += counts[part];
        }
    }

    /// Writes the namespace if the name alone means something else.
    fn write_namespace(&mut self, text: &mut String, of: &Type, name: &str, is_needed: bool) {
        let Some((namespace, _)) = self.code.name_of(of) else { return };
        let namespace: Arc<str> = namespace.into();
        let is_around = *self.namespace == *namespace || self.namespace.strip_prefix(&*namespace).is_some_and(|rest| rest.starts_with('.'));
        if !namespace.is_empty() && !is_around {
            self.usings.insert(namespace.clone());
        }
        let is_right = match (self.find(name), of) {
            (Meaning::Type(found), Type::Class(id)) => found == *id || self.has_same_name(found, *id),
            (Meaning::Nothing, _) => true,
            _ => false,
        };
        if is_right && !is_needed {
            return;
        }
        let first = namespace.split('.').next().unwrap_or_default();
        let is_hidden = !namespace.is_empty() && {
            let mut outer = &*self.namespace;
            let mut hidden = false;
            while !outer.is_empty() {
                hidden |= self.index.namespaces.contains(format!("{outer}.{first}").as_str());
                outer = outer.rsplit_once('.').map_or("", |(outer, _)| outer);
            }
            hidden || matches!(self.find(first), Meaning::Type(_) | Meaning::Other)
        };
        if is_hidden || namespace.is_empty() {
            text.push_str("global::");
        }
        for part in namespace.split('.').filter(|p| !p.is_empty()) {
            text.push_str(&identifier(part));
            text.push('.');
        }
    }

    fn has_same_name(&self, a: TypeId, b: TypeId) -> bool {
        let (a, b) = (self.code.get(a), self.code.get(b));
        a.namespace == b.namespace && a.name == b.name && a.declaring.is_none() && b.declaring.is_none()
    }

    /// Adds the name of an attribute without the ending `Attribute`.
    pub fn write_attribute(&mut self, text: &mut String, of: &Type) {
        let start = text.len();
        self.write(text, of);
        if let Some(short) = text[start..].strip_suffix("Attribute")
            && !short.is_empty()
            && !short.ends_with('.')
            && (short.contains('.') || matches!(self.find(short), Meaning::Nothing | Meaning::Namespace))
        {
            let length = short.len();
            text.truncate(start + length);
        }
    }
}

/// The keyword of C# for a simple type, such as `int`.
pub fn keyword(primitive: Primitive) -> &'static str {
    match primitive {
        Primitive::Void => "void",
        Primitive::Bool => "bool",
        Primitive::Char => "char",
        Primitive::I8 => "sbyte",
        Primitive::U8 => "byte",
        Primitive::I16 => "short",
        Primitive::U16 => "ushort",
        Primitive::I32 => "int",
        Primitive::U32 => "uint",
        Primitive::I64 => "long",
        Primitive::U64 => "ulong",
        Primitive::F32 => "float",
        Primitive::F64 => "double",
        Primitive::String => "string",
        Primitive::Object => "object",
        Primitive::IntPtr => "IntPtr",
        Primitive::UIntPtr => "UIntPtr",
        Primitive::TypedReference => "TypedReference",
    }
}
