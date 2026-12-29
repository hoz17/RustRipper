//! Writes the C# source code of types.

use std::collections::HashSet;
use std::fmt::Write;
use std::sync::Arc;

use crate::ast::*;
use crate::expression::{Writer, write_constant};
use crate::model::*;
use crate::names::{NameIndex, Scope, identifier, is_generated_name, own_parameter_count, parameter_names, short_name};
use crate::needs::{AllNeeds, Member, Needs, nested_access, widen};

/// Creates the bodies of methods.
pub trait BodySource: Send + Sync {
    /// The code of all methods of a type.
    fn bodies(&self, of: TypeId) -> TypeBodies;
}

/// Attributes which the compiler adds itself
const HIDDEN_ATTRIBUTES: [&str; 26] = [
    "AsyncIteratorStateMachineAttribute",
    "AsyncStateMachineAttribute",
    "CompilationRelaxationsAttribute",
    "CompilerFeatureRequiredAttribute",
    "CompilerGeneratedAttribute",
    "DebuggableAttribute",
    "DebuggerBrowsableAttribute",
    "DecimalConstantAttribute",
    "DefaultMemberAttribute",
    "DynamicAttribute",
    "EmbeddedAttribute",
    "ExtensionAttribute",
    "FixedBufferAttribute",
    "IsByRefLikeAttribute",
    "IsReadOnlyAttribute",
    "IsUnmanagedAttribute",
    "IteratorStateMachineAttribute",
    "NativeIntegerAttribute",
    "NullableAttribute",
    "NullableContextAttribute",
    "NullablePublicOnlyAttribute",
    "ParamArrayAttribute",
    "RefSafetyRulesAttribute",
    "RequiredMemberAttribute",
    "ScopedRefAttribute",
    "TupleElementNamesAttribute",
];

/// Parts of a member which has no code yet
const MISSING_CODE: &str = "// The code is missing.";

struct TypeWriter<'a> {
    writer: Writer<'a>,
    code: &'a Code,
    source: Option<&'a dyn BodySource>,
    /// The bodies of the types which were written before. The file is written twice.
    bodies: std::collections::HashMap<TypeId, Arc<TypeBodies>>,
    /// Members which other files need although they are private
    widened: HashSet<Member>,
}

/// The source code of a file with a type.
pub fn write_type(code: &Code, index: &NameIndex, source: Option<&dyn BodySource>, id: TypeId) -> String {
    write_type_for(code, index, source, id, &|_| false, &AllNeeds::default())
}

/// The source code of a file with a type in a project, which contains the source code of some assemblies.
pub fn write_type_for(
    code: &Code,
    index: &NameIndex,
    source: Option<&dyn BodySource>,
    id: TypeId,
    is_written: &dyn Fn(u32) -> bool,
    needs: &AllNeeds,
) -> String {
    let scope = Scope::new(code, index, id);
    let writer = Writer { scope, text: String::new(), indent: 0, variables: Vec::new() };
    let mut writer = TypeWriter { writer, code, source, bodies: Default::default(), widened: HashSet::new() };
    // All namespaces are only known after the first time.
    for is_last in [false, true] {
        if is_last {
            let mut own = Needs::new(code, is_written);
            writer.bodies.iter().for_each(|(owner, bodies)| own.add(*owner, bodies));
            needs.add(own);
            writer.widened = needs.start(id);
        }
        let known = writer.writer.scope.usings.len();
        writer.writer.text.clear();
        writer.write_file(id);
        // What other files need can add types of the compiler, whose attributes are in one more namespace.
        if is_last && writer.writer.scope.usings.len() > known {
            writer.writer.text.clear();
            writer.write_file(id);
        }
    }
    let mut usings: Vec<&Arc<str>> = writer.writer.scope.usings.iter().collect();
    // Namespaces of .NET come first.
    usings.sort_by_key(|n| (!(***n == *"System" || n.starts_with("System.")), n.to_lowercase()));
    let mut text = String::with_capacity(writer.writer.text.len() + usings.len() * 32);
    for namespace in &usings {
        let _ = writeln!(text, "using {};", namespace.split('.').map(identifier).collect::<Vec<_>>().join("."));
    }
    if !usings.is_empty() {
        text.push('\n');
    }
    text.push_str(&writer.writer.text);
    text
}

/// Whether a type was made by the compiler and is a part of a method
pub fn is_generated(definition: &TypeDef) -> bool {
    is_generated_name(&definition.name)
}

fn access(flags: u16) -> u16 {
    flags & method_flags::ACCESS
}

fn access_keyword(access: u16) -> &'static str {
    match access {
        2 => "private protected ",
        3 => "internal ",
        4 => "protected ",
        5 => "protected internal ",
        6 => "public ",
        _ => "private ",
    }
}

fn contains_pointer(of: &Type) -> bool {
    match of {
        Type::Pointer(_) | Type::FunctionPointer => true,
        Type::Array(inner) | Type::Matrix(inner, _) | Type::Reference(inner) => contains_pointer(inner),
        Type::Generic(generic) => generic.1.iter().any(contains_pointer),
        _ => false,
    }
}

const OPERATORS: [(&str, &str); 26] = [
    ("op_UnaryPlus", "+"),
    ("op_UnaryNegation", "-"),
    ("op_LogicalNot", "!"),
    ("op_OnesComplement", "~"),
    ("op_Increment", "++"),
    ("op_Decrement", "--"),
    ("op_True", "true"),
    ("op_False", "false"),
    ("op_Addition", "+"),
    ("op_Subtraction", "-"),
    ("op_Multiply", "*"),
    ("op_Division", "/"),
    ("op_Modulus", "%"),
    ("op_BitwiseAnd", "&"),
    ("op_BitwiseOr", "|"),
    ("op_ExclusiveOr", "^"),
    ("op_LeftShift", "<<"),
    ("op_RightShift", ">>"),
    ("op_Equality", "=="),
    ("op_Inequality", "!="),
    ("op_LessThan", "<"),
    ("op_GreaterThan", ">"),
    ("op_LessThanOrEqual", "<="),
    ("op_GreaterThanOrEqual", ">="),
    ("op_Implicit", ""),
    ("op_Explicit", ""),
];

impl<'a> TypeWriter<'a> {
    fn write_file(&mut self, id: TypeId) {
        let namespace = self.code.get(id).namespace.clone();
        if namespace.is_empty() {
            self.write_type(id);
            return;
        }
        let name = namespace.split('.').map(identifier).collect::<Vec<_>>().join(".");
        self.writer.line(&format!("namespace {name}"));
        self.writer.line("{");
        self.writer.indent += 1;
        self.write_type(id);
        self.writer.indent -= 1;
        self.writer.line("}");
    }

    fn add(&mut self, text: &str) {
        self.writer.text.push_str(text);
    }

    fn write_argument(&mut self, argument: &Argument) {
        match argument {
            Argument::Constant(constant) => write_constant(&mut self.writer.text, constant),
            Argument::Enum(of, value) => self.writer.write_enum(of, value.as_i64().unwrap_or(0)),
            Argument::Type(of) => {
                self.add("typeof(");
                self.writer.write_type(of);
                self.add(")");
            }
            Argument::Array(element, items) => {
                self.add("new ");
                match element {
                    Some(element) => self.writer.write_type(element),
                    None => {
                        self.writer.scope.usings.insert("System".into());
                        self.add("Type");
                    }
                }
                self.add("[] { ");
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        self.add(", ");
                    }
                    self.write_argument(item);
                }
                self.add(" }");
            }
        }
    }

    /// Writes attributes on their own lines or in one line.
    fn write_attributes(&mut self, attributes: &[Attribute], target: &str, is_inline: bool) {
        for attribute in attributes {
            let is_generated = |argument: &Argument| match argument {
                Argument::Type(Type::Missing(of)) => is_generated_name(&of.name) || of.name.contains("PostfixBurstDelegate"),
                Argument::Type(of) => self.code.definition(of).is_some_and(|id| is_generated(self.code.get(id))),
                // Old compilers cannot use structures which are only on the stack.
                Argument::Constant(Constant::String(text)) => text.starts_with("Types with embedded references are not supported"),
                _ => false,
            };
            let is_hidden = self.code.name_of(&attribute.attribute_type).is_none_or(|(_, name)| {
                HIDDEN_ATTRIBUTES.contains(&name)
                    || matches!(name, "MonoPInvokeCallbackAttribute" | "ObsoleteAttribute") && attribute.arguments.iter().any(is_generated)
            });
            if is_hidden {
                continue;
            }
            if !is_inline {
                self.writer.start_line();
            }
            let _ = write!(self.writer.text, "[{target}");
            self.writer.scope.write_attribute(&mut self.writer.text, &attribute.attribute_type);
            if !attribute.arguments.is_empty() || !attribute.named.is_empty() {
                self.add("(");
                // Unity can compile code which uses members of the engine by old names, but not if this is an error.
                let is_obsolete = self.code.name_of(&attribute.attribute_type).is_some_and(|(_, name)| name == "ObsoleteAttribute");
                let count = if is_obsolete { 1 } else { attribute.arguments.len() };
                for (index, argument) in attribute.arguments.iter().take(count).enumerate() {
                    if index > 0 {
                        self.add(", ");
                    }
                    self.write_argument(argument);
                }
                for (index, (name, argument)) in attribute.named.iter().enumerate() {
                    if index > 0 || !attribute.arguments.is_empty() {
                        self.add(", ");
                    }
                    let _ = write!(self.writer.text, "{} = ", identifier(name));
                    self.write_argument(argument);
                }
                self.add(")");
            }
            self.add(if is_inline { "] " } else { "]\n" });
        }
    }

    /// Writes an attribute which only exists as a flag.
    fn write_flag_attribute(&mut self, namespace: &str, content: &str) {
        self.writer.scope.usings.insert(namespace.into());
        self.writer.line(&format!("[{content}]"));
    }

    fn write_type_parameters(&mut self, parameters: &[GenericParameter]) {
        if parameters.is_empty() {
            return;
        }
        self.add("<");
        for (index, parameter) in parameters.iter().enumerate() {
            if index > 0 {
                self.add(", ");
            }
            self.add(match parameter.flags & generic_flags::VARIANCE {
                generic_flags::COVARIANT => "out ",
                generic_flags::CONTRAVARIANT => "in ",
                _ => "",
            });
            self.add(&identifier(&parameter.name));
        }
        self.add(">");
    }

    fn write_constraints(&mut self, parameters: &[GenericParameter]) {
        for parameter in parameters {
            let is_unmanaged =
                parameter.flags & generic_flags::UNMANAGED != 0 || has_attribute(self.code, &parameter.attributes, "IsUnmanagedAttribute");
            let is_struct = parameter.flags & generic_flags::STRUCT != 0;
            let mut count = 0;
            let mut start = |writer: &mut Self| {
                let head = if count == 0 { format!(" where {} : ", identifier(&parameter.name)) } else { ", ".to_owned() };
                writer.add(&head);
                count += 1;
            };
            if is_unmanaged {
                start(self);
                self.add("unmanaged");
            } else if is_struct {
                start(self);
                self.add("struct");
            } else if parameter.flags & generic_flags::CLASS != 0 {
                start(self);
                self.add("class");
            }
            for constraint in &parameter.constraints {
                if self.code.is(constraint, "System", "ValueType") || *constraint == Type::OBJECT {
                    continue;
                }
                start(self);
                self.writer.write_type(constraint);
            }
            if parameter.flags & generic_flags::CONSTRUCTOR != 0 && !is_struct {
                start(self);
                self.add("new()");
            }
        }
    }

    /// The type parameters of a type without those of the types around it
    fn own_parameters(definition: &TypeDef) -> &[GenericParameter] {
        let count = own_parameter_count(&definition.name).min(definition.generic_parameters.len());
        &definition.generic_parameters[definition.generic_parameters.len() - count..]
    }

    fn write_type(&mut self, id: TypeId) {
        let code = self.code;
        let definition = code.get(id);
        self.write_attributes(&definition.attributes, "", false);
        if definition.flags & type_flags::SERIALIZABLE != 0 && !matches!(definition.kind, Kind::Enum | Kind::Delegate) {
            self.write_flag_attribute("System", "Serializable");
        }
        if definition.flags & type_flags::LAYOUT == type_flags::EXPLICIT {
            self.write_flag_attribute("System.Runtime.InteropServices", "StructLayout(LayoutKind.Explicit)");
        }
        self.writer.start_line();
        let access = match definition.flags & type_flags::VISIBILITY {
            type_flags::PUBLIC => method_flags::PUBLIC,
            _ if self.widened.contains(&Member::Type(id)) => widen(nested_access(definition)),
            _ => nested_access(definition),
        };
        self.add(access_keyword(access));
        self.writer.scope.types.push(id);
        self.writer.scope.is_head = true;
        match definition.kind {
            Kind::Delegate => self.write_delegate(definition),
            Kind::Enum => self.write_enum(definition),
            _ => self.write_class(id, definition),
        }
        self.writer.scope.types.pop();
    }

    fn write_delegate(&mut self, definition: &TypeDef) {
        let Some(invoke) = definition.methods.iter().find(|m| &*m.name == "Invoke") else {
            let _ = writeln!(self.writer.text, "delegate void {}();", identifier(short_name(&definition.name)));
            return;
        };
        let is_unsafe = contains_pointer(&invoke.return_type) || invoke.parameters.iter().any(|p| contains_pointer(&p.parameter_type));
        self.add(if is_unsafe { "unsafe delegate " } else { "delegate " });
        self.writer.write_type(&invoke.return_type);
        let _ = write!(self.writer.text, " {}", identifier(short_name(&definition.name)));
        self.write_type_parameters(Self::own_parameters(definition));
        self.write_parameters(invoke, false);
        self.write_constraints(Self::own_parameters(definition));
        self.add(";\n");
    }

    fn write_enum(&mut self, definition: &TypeDef) {
        let _ = write!(self.writer.text, "enum {}", identifier(short_name(&definition.name)));
        let value = definition.fields.iter().find(|f| f.flags & field_flags::STATIC == 0).map(|f| &f.field_type);
        if let Some(of) = value.filter(|t| **t != Type::Primitive(Primitive::I32)) {
            self.add(" : ");
            self.writer.write_type(of);
        }
        self.add("\n");
        self.writer.line("{");
        self.writer.indent += 1;
        let mut next = Some(0);
        for field in definition.fields.iter().filter(|f| f.flags & field_flags::STATIC != 0) {
            self.write_attributes(&field.attributes, "", false);
            self.writer.start_line();
            self.add(&identifier(&field.name));
            let number = field.constant.as_ref().and_then(Constant::as_i64);
            if let Some(number) = number.filter(|_| number != next) {
                let is_unsigned = matches!(field.constant, Some(Constant::U64(_)));
                let _ =
                    if is_unsigned { write!(self.writer.text, " = {}", number as u64) } else { write!(self.writer.text, " = {number}") };
            }
            next = number.and_then(|n| n.checked_add(1));
            self.add(",\n");
        }
        self.writer.indent -= 1;
        self.writer.line("}");
    }

    fn write_class(&mut self, id: TypeId, definition: &'a TypeDef) {
        let code = self.code;
        let is_static = definition.flags & (type_flags::ABSTRACT | type_flags::SEALED) == type_flags::ABSTRACT | type_flags::SEALED;
        let has = |name: &str| has_attribute(code, &definition.attributes, name);
        self.add(match definition.kind {
            Kind::Interface => "",
            Kind::Struct => match (has("IsReadOnlyAttribute") && !self.widened.contains(&Member::Changed(id)), has("IsByRefLikeAttribute"))
            {
                (true, true) => "readonly ref ",
                (true, false) => "readonly ",
                (false, true) => "ref ",
                (false, false) => "",
            },
            _ if is_static => "static ",
            _ if definition.flags & type_flags::ABSTRACT != 0 => "abstract ",
            _ if definition.flags & type_flags::SEALED != 0 => "sealed ",
            _ => "",
        });
        self.add(if self.has_generated_part(definition) { "partial " } else { "" });
        self.add(match definition.kind {
            Kind::Interface => "interface ",
            Kind::Struct => "struct ",
            _ => "class ",
        });
        self.add(&identifier(short_name(&definition.name)));
        self.write_type_parameters(Self::own_parameters(definition));
        let mut bases: Vec<&Type> = Vec::new();
        if definition.kind == Kind::Class && !is_static {
            bases.extend(definition.parent.as_ref().filter(|p| **p != Type::OBJECT));
        }
        // Interfaces which another interface includes are not needed.
        let included: Vec<Type> = definition.interfaces.iter().flat_map(|i| self.included_interfaces(i)).collect();
        bases.extend(definition.interfaces.iter().filter(|i| !included.contains(i)));
        for (index, base) in bases.into_iter().enumerate() {
            self.add(if index == 0 { " : " } else { ", " });
            self.writer.write_type(base);
        }
        self.write_constraints(Self::own_parameters(definition));
        self.add("\n");
        self.writer.scope.is_head = false;
        self.writer.line("{");
        self.writer.indent += 1;
        self.write_members(id, definition);
        self.writer.indent -= 1;
        self.writer.line("}");
    }

    fn included_interfaces(&self, of: &Type) -> Vec<Type> {
        let Some(id) = self.code.definition(of) else { return Vec::new() };
        self.code.get(id).interfaces.iter().map(|i| i.substitute(of.arguments(), &[])).collect()
    }

    fn write_members(&mut self, id: TypeId, definition: &'a TypeDef) {
        let source = self.source;
        let bodies = self.bodies.entry(id).or_insert_with(|| Arc::new(source.map(|s| s.bodies(id)).unwrap_or_default())).clone();
        // Lines are empty between groups of members and around members with code.
        let mut is_first = true;
        let mut separate = |writer: &mut Self, is_needed: bool| {
            if !is_first && is_needed {
                writer.add("\n");
            }
            is_first = false;
        };
        for (index, field) in definition.fields.iter().enumerate() {
            if self.is_hidden_field(definition, field) {
                continue;
            }
            separate(self, true);
            self.write_field(id, index as u32, field, bodies.fields.get(&(index as u32)));
        }
        for property in &definition.properties {
            separate(self, true);
            self.write_property(definition, property, &bodies);
        }
        for event in &definition.events {
            separate(self, true);
            self.write_event(definition, event, &bodies);
        }
        let accessors: Vec<u32> = definition
            .properties
            .iter()
            .flat_map(|p| [p.getter, p.setter])
            .chain(definition.events.iter().flat_map(|e| [e.adder, e.remover]))
            .flatten()
            .collect();
        for (index, method) in definition.methods.iter().enumerate() {
            let index = index as u32;
            if accessors.contains(&index)
                || is_bridge(method)
                || is_generated_name(&method.name) && !is_generated(definition)
                || self.is_hidden_method(definition, method, bodies.methods.get(&index))
            {
                continue;
            }
            separate(self, true);
            self.write_method(definition, method, bodies.methods.get(&index));
        }
        for &nested in &definition.nested {
            let is_wanted = !is_generated(self.code.get(nested)) || self.widened.contains(&Member::Generated(nested));
            // The editor creates this class again.
            let is_known = self.is_interface_part(definition) && *self.code.get(nested).name == *"UxmlSerializedData";
            if is_wanted && !is_known && !self.is_fixed_buffer(definition, nested) {
                separate(self, true);
                self.write_type(nested);
            }
        }
    }

    /// Whether a class is an element of UI Toolkit. The editor adds code to it.
    fn is_interface_part(&self, definition: &TypeDef) -> bool {
        ["UxmlElementAttribute", "UxmlObjectAttribute"].iter().any(|name| has_attribute(self.code, &definition.attributes, name))
    }

    fn has_generated_part(&self, definition: &TypeDef) -> bool {
        self.is_interface_part(definition) || definition.nested.iter().any(|&nested| self.has_generated_part(self.code.get(nested)))
    }

    fn is_fixed_buffer(&self, definition: &TypeDef, nested: TypeId) -> bool {
        definition
            .fields
            .iter()
            .any(|f| f.field_type == Type::Class(nested) && has_attribute(self.code, &f.attributes, "FixedBufferAttribute"))
    }

    fn is_hidden_field(&self, definition: &TypeDef, field: &Field) -> bool {
        // The parameters of primary constructors are fields like `<name>P`.
        definition.name.starts_with("<PrivateImpl")
            || is_generated_name(&field.name) && !field.name.ends_with(">P") && !is_generated(definition)
            || has_attribute(self.code, &field.attributes, "CompilerGeneratedAttribute")
                && definition.events.iter().any(|e| e.name == field.name)
            || definition.events.iter().any(|e| e.name == field.name && e.event_type == field.field_type)
    }

    /// Whether a method exists even if it is not in the source code.
    fn is_hidden_method(&self, definition: &TypeDef, method: &Method, body: Option<&MethodBody>) -> bool {
        match &*method.name {
            ".cctor" => body.is_none_or(|b| b.block.is_empty()),
            ".ctor" if definition.kind == Kind::Class && method.parameters.is_empty() => {
                let count = definition.methods.iter().filter(|m| &*m.name == ".ctor").count();
                let is_empty =
                    body.is_none_or(|b| b.block.is_empty() && b.constructor_call.as_ref().is_none_or(|c| c.arguments.is_empty()));
                let has_call = body.is_some_and(|b| b.constructor_call.is_some());
                let is_empty = is_empty && (has_call || self.missing_arguments(definition).is_none());
                let usual = if definition.flags & type_flags::ABSTRACT != 0 { 4 } else { 6 };
                count == 1 && is_empty && access(method.flags) == usual
            }
            _ => false,
        }
    }

    fn write_field(&mut self, owner: TypeId, index: u32, field: &Field, value: Option<&MethodBody>) {
        use field_flags::*;
        self.write_attributes(&field.attributes, "", false);
        if field.flags & NOT_SERIALIZED != 0 {
            self.write_flag_attribute("System", "NonSerialized");
        }
        if let Some(offset) = field.offset {
            self.write_flag_attribute("System.Runtime.InteropServices", &format!("FieldOffset({offset})"));
        }
        self.writer.start_line();
        let is_widened = self.widened.contains(&Member::Field(owner, index));
        self.add(access_keyword(if is_widened { widen(field.flags & ACCESS) } else { field.flags & ACCESS }));
        let is_constant = field.flags & CONSTANT != 0;
        if contains_pointer(&field.field_type) || value.is_some_and(|v| v.is_unsafe) {
            self.add("unsafe ");
        }
        // The size of fixed buffers is only known from an attribute.
        let buffer =
            field.attributes.iter().find(|a| self.code.name_of(&a.attribute_type).is_some_and(|(_, n)| n == "FixedBufferAttribute"));
        if let Some([Argument::Type(element), Argument::Constant(size)]) = buffer.map(|b| b.arguments.as_slice()) {
            self.add("unsafe fixed ");
            self.writer.write_type(element);
            let _ = writeln!(self.writer.text, " {}[{}];", identifier(&field.name), size.as_i64().unwrap_or(1));
            return;
        }
        if is_constant {
            self.add("const ");
        } else {
            self.add(if field.flags & STATIC != 0 { "static " } else { "" });
            let is_changed = self.widened.contains(&Member::Written(owner, index));
            self.add(if field.flags & READ_ONLY != 0 && !is_changed { "readonly " } else { "" });
            self.add(if field.is_volatile { "volatile " } else { "" });
        }
        self.writer.write_type(&field.field_type);
        let _ = write!(self.writer.text, " {}", identifier(&field.name));
        if is_constant {
            self.add(" = ");
            self.write_typed_constant(&field.field_type, field.constant.as_ref().unwrap_or(&Constant::Null));
        } else if let Some(value) = value {
            self.write_value(value);
        }
        self.add(";\n");
    }

    /// Writes the first value of a field or property.
    fn write_value(&mut self, value: &MethodBody) {
        if let [Stmt::Expr(expression)] = value.block.as_slice() {
            self.writer.variables = value.variables.clone();
            self.add(" = ");
            self.writer.write_expression(expression);
            self.writer.variables.clear();
        }
    }

    fn write_typed_constant(&mut self, of: &Type, constant: &Constant) {
        let of = match self.code.is(of, "System", "Nullable`1") {
            true if *constant != Constant::Null => &of.arguments()[0],
            _ => of,
        };
        if *constant == Constant::Null && (self.code.is_value_type(of) || of.has_parameters()) {
            self.add("default(");
            self.writer.write_type(of);
            self.add(")");
        } else if self.code.enum_type(of).is_some() {
            self.writer.write_enum(of, constant.as_i64().unwrap_or(0));
        } else {
            write_constant(&mut self.writer.text, constant);
        }
    }

    fn method_access(&self, definition: &TypeDef, method: &Method) -> u16 {
        // The compiler does not write down that this method belongs to an interface.
        if is_generated(definition) && matches!(&*method.name, "MoveNext" | "SetStateMachine") {
            return method_flags::PUBLIC;
        }
        let index = definition.methods.iter().position(|m| std::ptr::eq(m, method));
        let id = self.writer.scope.types.last().zip(index).map(|(owner, index)| MethodId { owner: *owner, index: index as u32 });
        match id {
            Some(id) if self.widened.contains(&Member::Method(id)) => widen(access(method.flags)),
            _ => access(method.flags),
        }
    }

    /// Writes the words before the type of a method, property or event.
    fn write_modifiers(&mut self, definition: &TypeDef, method: &Method, is_explicit: bool, is_unsafe: bool) {
        use method_flags::*;
        let flags = method.flags;
        let is_interface = definition.kind == Kind::Interface;
        if !is_explicit && !(is_interface && access(flags) == PUBLIC) {
            self.add(access_keyword(self.method_access(definition, method)));
        }
        if flags & STATIC != 0 {
            self.add("static ");
            if is_interface && flags & ABSTRACT != 0 {
                self.add("abstract ");
            }
        }
        if flags & EXTERNAL != 0 || is_internal_call(method) {
            self.add("extern ");
        }
        if !is_interface && !is_explicit && flags & STATIC == 0 && flags & VIRTUAL != 0 {
            let is_new = flags & NEW_SLOT != 0;
            self.add(match () {
                _ if flags & ABSTRACT != 0 => {
                    if is_new {
                        "abstract "
                    } else {
                        "abstract override "
                    }
                }
                _ if !is_new && flags & FINAL != 0 => "sealed override ",
                _ if !is_new => "override ",
                // Methods which implement an interface are virtual for .NET.
                _ if flags & FINAL != 0 || definition.kind == Kind::Struct || definition.flags & type_flags::SEALED != 0 => "",
                _ => "virtual ",
            });
        }
        let is_unsafe =
            is_unsafe || contains_pointer(&method.return_type) || method.parameters.iter().any(|p| contains_pointer(&p.parameter_type));
        self.add(if is_unsafe { "unsafe " } else { "" });
    }

    /// The interface whose member a method implements under another name, and the name of the member
    fn explicit_interface(&self, definition: &TypeDef, method: &Method) -> Option<Type> {
        let (prefix, name) = explicit_name(&method.name)?;
        let found = method.overrides.iter().find(|(_, n)| **n == *name || n.ends_with(name));
        if let Some((interface, _)) = found {
            return Some(interface.clone());
        }
        // IL2CPP only keeps the name.
        let mut open = definition.interfaces.clone();
        let mut index = 0;
        while index < open.len().min(200) {
            open.extend(self.included_interfaces(&open[index]));
            index += 1;
        }
        let without_arguments = |text: &str| {
            let mut depth = 0;
            let mut result = String::new();
            for c in text.chars() {
                depth -= i32::from(c == '>');
                if depth == 0 {
                    result.push(c);
                }
                depth += i32::from(c == '<');
            }
            result
        };
        let exact = open.iter().find(|i| self.metadata_name(definition, i) == prefix);
        let similar = || open.iter().find(|i| without_arguments(&self.metadata_name(definition, i)) == without_arguments(prefix));
        exact.or_else(similar).cloned()
    }

    /// The name of a type as compilers write it into the names of methods
    fn metadata_name(&self, definition: &TypeDef, of: &Type) -> String {
        match of {
            Type::TypeParameter(index) => {
                definition.generic_parameters.get(usize::from(*index)).map(|p| p.name.to_string()).unwrap_or_default()
            }
            Type::Array(element) => format!("{}[]", self.metadata_name(definition, element)),
            _ => {
                let Some((mut namespace, name)) = self.code.name_of(of) else { return String::new() };
                let mut names = vec![name];
                let mut current = self.code.definition(of);
                while let Some(outer) = current.and_then(|id| self.code.get(id).declaring) {
                    names.push(&self.code.get(outer).name);
                    namespace = &self.code.get(outer).namespace;
                    current = Some(outer);
                }
                let mut arguments = of.arguments().iter();
                let mut result = namespace.to_owned();
                for name in names.into_iter().rev() {
                    if !result.is_empty() {
                        result.push('.');
                    }
                    result.push_str(short_name(name));
                    let own: Vec<String> =
                        arguments.by_ref().take(own_parameter_count(name)).map(|t| self.metadata_name(definition, t)).collect();
                    if !own.is_empty() {
                        let _ = write!(result, "<{}>", own.join(","));
                    }
                }
                result
            }
        }
    }

    fn write_parameters(&mut self, method: &Method, is_extension: bool) {
        self.add("(");
        let names = parameter_names(method);
        for (index, (parameter, name)) in method.parameters.iter().zip(&names).enumerate() {
            if index > 0 {
                self.add(", ");
            }
            self.write_parameter(parameter, name, is_extension && index == 0);
        }
        self.add(")");
    }

    fn write_parameter(&mut self, parameter: &Parameter, name: &str, is_this: bool) {
        self.write_attributes(&parameter.attributes, "", true);
        if is_this {
            self.add("this ");
        }
        if has_attribute(self.code, &parameter.attributes, "ParamArrayAttribute") {
            self.add("params ");
        }
        match &parameter.parameter_type {
            Type::Reference(inner) => {
                self.add(ReferenceKind::new(parameter.flags).keyword());
                self.writer.write_type(inner);
            }
            other => self.writer.write_type(other),
        }
        let _ = write!(self.writer.text, " {}", identifier(name));
        if let Some(value) = &parameter.default
            && parameter.flags & parameter_flags::OPTIONAL != 0
        {
            self.add(" = ");
            self.write_typed_constant(&parameter.parameter_type, value);
        }
    }

    fn write_method(&mut self, definition: &'a TypeDef, method: &'a Method, body: Option<&MethodBody>) {
        let code = self.code;
        self.write_attributes(&method.attributes, "", false);
        self.write_attributes(&method.return_attributes, "return: ", false);
        if method.flags & method_flags::EXTERNAL != 0 {
            let (library, name) = method.import.clone().unwrap_or_else(|| ("__Internal".into(), method.name.clone()));
            let entry = if name == method.name { String::new() } else { format!(", EntryPoint = \"{name}\"") };
            self.write_flag_attribute("System.Runtime.InteropServices", &format!("DllImport(\"{library}\"{entry})"));
        } else if is_internal_call(method) {
            self.write_flag_attribute("System.Runtime.CompilerServices", "MethodImpl(MethodImplOptions.InternalCall)");
        }
        self.writer.start_line();
        let explicit = self.explicit_interface(definition, method);
        self.writer.scope.method_parameters = method.generic_parameters.iter().map(|p| p.name.clone()).collect();
        let class_name = identifier(short_name(&definition.name));
        let is_constructor = &*method.name == ".ctor";
        let is_unsafe = body.is_some_and(|b| b.is_unsafe);
        let mut has_constraints = false;
        match &*method.name {
            ".ctor" => {
                self.add(access_keyword(self.method_access(definition, method)));
                if is_unsafe || method.parameters.iter().any(|p| contains_pointer(&p.parameter_type)) {
                    self.add("unsafe ");
                }
                self.add(&class_name);
                self.write_parameters(method, false);
            }
            ".cctor" => {
                let _ = write!(self.writer.text, "static {}{class_name}()", if is_unsafe { "unsafe " } else { "" });
            }
            "Finalize" if method.parameters.is_empty() && definition.kind == Kind::Class && method.flags & method_flags::VIRTUAL != 0 => {
                let _ = write!(self.writer.text, "{}~{class_name}()", if is_unsafe { "unsafe " } else { "" });
            }
            name => {
                self.write_modifiers(definition, method, explicit.is_some(), is_unsafe);
                self.add(if body.is_some_and(|b| b.is_async) { "async " } else { "" });
                let short = explicit_name(name).map_or(name, |(_, name)| name);
                let operator = OPERATORS.iter().find(|(n, _)| *n == short).filter(|_| method.flags & method_flags::SPECIAL_NAME != 0);
                match operator {
                    Some((name @ ("op_Implicit" | "op_Explicit"), _)) => {
                        self.add(if *name == "op_Implicit" { "implicit operator " } else { "explicit operator " });
                        self.writer.write_type(&method.return_type);
                    }
                    Some((_, symbol)) => {
                        self.writer.write_type(&method.return_type);
                        let _ = write!(self.writer.text, " operator {symbol}");
                    }
                    None => {
                        self.writer.write_type(&method.return_type);
                        self.add(" ");
                        if let Some(interface) = &explicit {
                            self.writer.write_type(interface);
                            self.add(".");
                        }
                        self.add(&identifier(if explicit.is_some() { short } else { name }));
                        self.write_type_parameters(&method.generic_parameters);
                    }
                }
                let is_extension = has_attribute(code, &method.attributes, "ExtensionAttribute");
                self.write_parameters(method, is_extension);
                // Methods which override others have the same constraints.
                has_constraints =
                    explicit.is_none() && (method.flags & method_flags::VIRTUAL == 0 || method.flags & method_flags::NEW_SLOT != 0);
            }
        }
        if has_constraints {
            self.write_constraints(&method.generic_parameters);
        }
        if method.flags & (method_flags::ABSTRACT | method_flags::EXTERNAL) != 0 || is_internal_call(method) {
            self.add(";\n");
        } else {
            if is_constructor {
                self.write_constructor_call(definition, body);
            }
            self.add("\n");
            self.write_body(definition, method, body);
        }
        self.writer.scope.method_parameters.clear();
    }

    fn write_constructor_call(&mut self, definition: &TypeDef, body: Option<&MethodBody>) {
        if let Some(call) = body.and_then(|b| b.constructor_call.as_ref()) {
            if call.is_base && call.arguments.is_empty() {
                return;
            }
            self.writer.variables = body.map(|b| b.variables.clone()).unwrap_or_default();
            self.add(if call.is_base { " : base(" } else { " : this(" });
            self.writer.arguments(&call.method, &call.arguments, 0);
            self.add(")");
            self.writer.variables.clear();
            return;
        }
        let Some(arguments) = self.missing_arguments(definition) else { return };
        self.add(" : base(");
        for (index, argument) in arguments.iter().enumerate() {
            self.add(if index > 0 { ", default(" } else { "default(" });
            self.writer.write_type(argument);
            self.add(")");
        }
        self.add(")");
    }

    /// The types of the arguments with which a constructor without code calls a constructor of the parent. None are needed if the
    /// parent has a constructor without parameters.
    fn missing_arguments(&self, definition: &TypeDef) -> Option<Vec<Type>> {
        let parent = definition.parent.as_ref().filter(|_| definition.kind == Kind::Class)?;
        let id = self.code.definition(parent)?;
        let methods = &self.code.get(id).methods;
        let constructors: Vec<&Method> =
            methods.iter().filter(|m| &*m.name == ".ctor" && access(m.flags) != method_flags::PRIVATE).collect();
        if constructors.iter().any(|m| m.parameters.is_empty()) {
            return None;
        }
        let first = constructors.first()?;
        Some(first.parameters.iter().map(|p| p.parameter_type.substitute(parent.arguments(), &[])).collect())
    }

    fn write_body(&mut self, definition: &TypeDef, method: &Method, body: Option<&MethodBody>) {
        if let Some(body) = body {
            self.writer.variables = body.variables.clone();
            self.writer.block(&body.block);
            self.writer.variables.clear();
            return;
        }
        self.writer.line("{");
        self.writer.indent += 1;
        self.writer.line(MISSING_CODE);
        if &*method.name == ".ctor" && definition.kind == Kind::Struct {
            self.writer.line("this = default;");
        }
        for (parameter, name) in method.parameters.iter().zip(parameter_names(method)) {
            if parameter.flags & (parameter_flags::OUT | parameter_flags::IN) == parameter_flags::OUT
                && let Type::Reference(inner) = &parameter.parameter_type
            {
                self.writer.start_line();
                let _ = write!(self.writer.text, "{} = default(", identifier(&name));
                self.writer.write_type(inner);
                self.add(");\n");
            }
        }
        match &method.return_type {
            Type::Primitive(Primitive::Void) => {}
            Type::Reference(_) => {
                self.writer.scope.usings.insert("System".into());
                self.writer.line("throw new NotImplementedException();");
            }
            result => {
                self.writer.start_line();
                self.add("return default(");
                self.writer.write_type(result);
                self.add(");\n");
            }
        }
        self.writer.indent -= 1;
        self.writer.line("}");
    }

    fn write_property(&mut self, definition: &'a TypeDef, property: &Property, bodies: &TypeBodies) {
        let method = |index: Option<u32>| index.and_then(|i| definition.methods.get(i as usize).map(|m| (i, m)));
        let (getter, setter) = (method(property.getter), method(property.setter));
        let Some((_, main)) = [getter, setter].into_iter().flatten().max_by_key(|(_, m)| self.method_access(definition, m)) else { return };
        let field_name = format!("<{}>k__BackingField", property.name);
        let field = definition.fields.iter().position(|f| *f.name == *field_name);
        self.write_attributes(&property.attributes, "", false);
        if let Some(field) = field {
            self.write_attributes(&definition.fields[field].attributes, "field: ", false);
        }
        self.writer.start_line();
        let explicit = self.explicit_interface(definition, main);
        let is_unsafe = [getter, setter].into_iter().flatten().any(|(index, _)| bodies.methods.get(&index).is_some_and(|b| b.is_unsafe));
        self.write_modifiers(definition, main, explicit.is_some(), is_unsafe);
        if has_attribute(self.code, &property.attributes, "RequiredMemberAttribute") {
            self.add("required ");
        }
        self.writer.write_type(&property.property_type);
        self.add(" ");
        if let Some(interface) = &explicit {
            self.writer.write_type(interface);
            self.add(".");
        }
        let indexes = match (getter, setter) {
            (Some((_, getter)), _) => &getter.parameters[..],
            (_, Some((_, setter))) => &setter.parameters[..setter.parameters.len().saturating_sub(1)],
            _ => &[],
        };
        if indexes.is_empty() {
            let name = if explicit.is_some() { property.name.rsplit('.').next().unwrap_or_default() } else { &property.name };
            self.add(&identifier(name));
        } else {
            self.add("this[");
            for (index, parameter) in indexes.iter().enumerate() {
                if index > 0 {
                    self.add(", ");
                }
                self.write_parameter(parameter, &parameter.name, false);
            }
            self.add("]");
        }
        let is_automatic = field.is_some() || main.flags & method_flags::ABSTRACT != 0;
        if is_automatic {
            self.add(" {");
            if field.is_some() && getter.is_none() {
                // C# needs it, but Unity removes accessors which nothing uses.
                self.add(" get;");
            }
        } else {
            self.add("\n");
            self.writer.line("{");
            self.writer.indent += 1;
        }
        for (keyword, accessor) in [("get", getter), ("set", setter)] {
            let Some((index, accessor)) = accessor else { continue };
            let own = self.method_access(definition, accessor);
            let modifier = if own == self.method_access(definition, main) { "" } else { access_keyword(own) };
            if is_automatic {
                let _ = write!(self.writer.text, " {modifier}{keyword};");
                continue;
            }
            self.write_attributes(&accessor.attributes, "", false);
            self.writer.line(&format!("{modifier}{keyword}"));
            self.write_body(definition, accessor, bodies.methods.get(&index));
        }
        if is_automatic {
            if let (Some(field), Some(&owner)) = (field, self.writer.scope.types.last())
                && self.widened.contains(&Member::Setter(owner, field as u32))
            {
                self.add(if self.method_access(definition, main) > 3 { " internal set;" } else { " set;" });
            }
            self.add(" }");
            if let Some(value) = field.and_then(|f| bodies.fields.get(&(f as u32))) {
                self.write_value(value);
                self.add(";");
            }
            self.add("\n");
        } else {
            self.writer.indent -= 1;
            self.writer.line("}");
        }
    }

    fn write_event(&mut self, definition: &'a TypeDef, event: &Event, bodies: &TypeBodies) {
        let method = |index: Option<u32>| index.and_then(|i| definition.methods.get(i as usize).map(|m| (i, m)));
        let accessors = [("add", method(event.adder)), ("remove", method(event.remover))];
        let Some((_, main)) = accessors.iter().find_map(|(_, m)| *m) else { return };
        let is_simple = main.flags & method_flags::ABSTRACT != 0 || definition.fields.iter().any(|f| f.name == event.name);
        self.write_attributes(&event.attributes, "", false);
        self.writer.start_line();
        let explicit = self.explicit_interface(definition, main);
        let is_unsafe = accessors.iter().any(|(_, m)| m.is_some_and(|(i, _)| bodies.methods.get(&i).is_some_and(|b| b.is_unsafe)));
        self.write_modifiers(definition, main, explicit.is_some(), is_unsafe);
        self.add("event ");
        self.writer.write_type(&event.event_type);
        self.add(" ");
        if let Some(interface) = &explicit {
            self.writer.write_type(interface);
            self.add(".");
        }
        let name = if explicit.is_some() { event.name.rsplit('.').next().unwrap_or_default() } else { &event.name };
        self.add(&identifier(name));
        if is_simple {
            self.add(";\n");
            return;
        }
        self.add("\n");
        self.writer.line("{");
        self.writer.indent += 1;
        for (keyword, accessor) in accessors {
            if let Some((index, accessor)) = accessor {
                self.writer.line(keyword);
                self.write_body(definition, accessor, bodies.methods.get(&index));
            }
        }
        self.writer.indent -= 1;
        self.writer.line("}");
    }
}

/// The interface and the name of a member which implements the member of an interface
fn explicit_name(name: &str) -> Option<(&str, &str)> {
    let (prefix, name) = name.rsplit_once('.').filter(|(prefix, _)| !prefix.is_empty())?;
    Some((prefix.strip_prefix("global::").unwrap_or(prefix), name))
}

/// The compiler adds accessors without a property if a class inherits the property which an interface needs.
fn is_bridge(method: &Method) -> bool {
    explicit_name(&method.name).is_some_and(|(_, name)| ["get_", "set_", "add_", "remove_"].iter().any(|p| name.starts_with(p)))
}

fn is_internal_call(method: &Method) -> bool {
    method.implementation & 0x1000 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code() -> Code {
        let assembly = |name: &str, types| Assembly { name: name.into(), types, ..Default::default() };
        let public = type_flags::PUBLIC;
        let field = |name: &str, flags, field_type| Field {
            name: name.into(),
            flags,
            field_type,
            is_volatile: false,
            constant: None,
            offset: None,
            attributes: Vec::new(),
        };
        let types = vec![
            TypeDef { namespace: "Engine".into(), name: "Color".into(), flags: public, kind: Kind::Struct, ..Default::default() },
            TypeDef { namespace: "Other".into(), name: "Color".into(), flags: public, ..Default::default() },
            TypeDef {
                assembly: 1,
                namespace: "Game".into(),
                name: "Box`1".into(),
                flags: public,
                generic_parameters: vec![GenericParameter { name: "T".into(), flags: generic_flags::CLASS, ..Default::default() }],
                fields: vec![
                    field("a", 6, Type::Class(0)),
                    field("class", 1, Type::Generic(Arc::new((Type::Class(2), vec![Type::STRING])))),
                    field("items", 6 | field_flags::STATIC, Type::Array(Arc::new(Type::TypeParameter(0)))),
                    field("grid", 6, Type::Array(Arc::new(Type::Matrix(Arc::new(Type::Primitive(Primitive::F32)), 2)))),
                ],
                nested: vec![3],
                ..Default::default()
            },
            TypeDef {
                assembly: 1,
                name: "Part".into(),
                flags: type_flags::NESTED_PRIVATE,
                declaring: Some(2),
                generic_parameters: vec![GenericParameter { name: "T".into(), ..Default::default() }],
                fields: vec![field("other", 6, Type::Class(1)), field("color", 6, Type::Class(0))],
                ..Default::default()
            },
        ];
        let mut code = Code::default();
        code.assemblies = vec![assembly("Engine", 0..2), assembly("Game", 2..4)];
        code.types = types;
        code.index_names();
        code
    }

    #[test]
    fn elements_of_interfaces_are_partial() {
        let mut code = Code::default();
        let of = |name: &str| TypeDef { name: name.into(), flags: type_flags::PUBLIC, ..Default::default() };
        let nested = |name: &str| TypeDef { declaring: Some(1), flags: type_flags::NESTED_PUBLIC, ..of(name) };
        let attribute = Attribute { attribute_type: Type::Class(0), arguments: Vec::new(), named: Vec::new(), is_complete: true };
        code.types.push(of("UxmlElementAttribute"));
        code.types.push(TypeDef { attributes: vec![attribute], nested: vec![2, 3], ..of("Icon") });
        code.types.extend([nested("UxmlSerializedData"), nested("Part")]);
        code.assemblies = vec![Assembly { name: "Game".into(), types: 0..4, ..Default::default() }];
        code.index_names();
        let text = write_type(&code, &NameIndex::new(&code), None, 1);
        assert!(text.contains("public partial class Icon\n") && text.contains("public class Part\n"), "{text}");
        assert!(!text.contains("UxmlSerializedData"), "{text}");
    }

    #[test]
    fn automatic_properties_can_be_read() {
        let int = Type::Primitive(Primitive::I32);
        let field = Field {
            name: "<Size>k__BackingField".into(),
            flags: 1,
            field_type: int.clone(),
            is_volatile: false,
            constant: None,
            offset: None,
            attributes: Vec::new(),
        };
        let value = Parameter { name: "value".into(), flags: 0, parameter_type: int.clone(), default: None, attributes: Vec::new() };
        let setter = Method {
            name: "set_Size".into(),
            flags: 6 | method_flags::SPECIAL_NAME,
            implementation: 0,
            return_type: Type::Primitive(Primitive::Void),
            parameters: vec![value],
            generic_parameters: Vec::new(),
            attributes: Vec::new(),
            return_attributes: Vec::new(),
            overrides: Vec::new(),
            import: None,
            body: Body::None,
        };
        let size = Property { name: "Size".into(), property_type: int, getter: None, setter: Some(0), attributes: Vec::new() };
        let mut code = Code::default();
        code.types.push(TypeDef {
            name: "Icon".into(),
            flags: type_flags::PUBLIC,
            fields: vec![field],
            methods: vec![setter],
            properties: vec![size],
            ..Default::default()
        });
        code.assemblies = vec![Assembly { name: "Game".into(), types: 0..1, ..Default::default() }];
        code.index_names();
        let text = write_type(&code, &NameIndex::new(&code), None, 0);
        assert!(text.contains("public int Size { get; set; }"), "{text}");
    }

    #[test]
    fn types_with_the_same_name_get_their_namespace() {
        let code = code();
        let text = write_type(&code, &NameIndex::new(&code), None, 2);
        let expected = "using Engine;
using Other;

namespace Game
{
    public class Box<T> where T : class
    {
        public Engine.Color a;

        private Box<string> @class;

        public static T[] items;

        public float[][,] grid;

        private class Part
        {
            public Other.Color other;

            public Engine.Color color;
        }
    }
}
";
        assert_eq!(text, expected);
    }

    #[test]
    fn types_do_not_get_the_name_of_a_discard() {
        assert_eq!(["", "-", "_`1", "_a"].map(|name| identifier(short_name(name))), ["__", "__", "__", "_a"]);
    }

    #[test]
    fn scripts_without_a_definition_see_all_assemblies() {
        let mut code = code();
        code.assemblies[1].name = "Assembly-CSharp".into();
        // The build only mentions the assemblies which the code uses.
        code.assemblies[1].references = vec!["Something".into()];
        let text = write_type(&code, &NameIndex::new(&code), None, 2);
        assert!(text.contains("public Engine.Color a;") && text.contains("public Other.Color other;"), "{text}");
    }

    #[test]
    fn internal_types_do_not_hide_those_of_the_editor() {
        let mut code = code();
        let types =
            [("UnityEngine", "Debug", type_flags::PUBLIC), ("System.Diagnostics", "Debug", 0), ("System.Diagnostics", "Stopwatch", 1)];
        code.types.truncate(2);
        code.types.extend(types.map(|(namespace, name, flags)| TypeDef {
            namespace: namespace.into(),
            name: name.into(),
            flags,
            ..Default::default()
        }));
        let field = |name: &str, of| Field {
            name: name.into(),
            flags: 6,
            field_type: Type::Class(of),
            is_volatile: false,
            constant: None,
            offset: None,
            attributes: Vec::new(),
        };
        let fields = vec![field("log", 2), field("watch", 4)];
        code.types.push(TypeDef { assembly: 1, name: "Game".into(), flags: type_flags::PUBLIC, fields, ..Default::default() });
        (code.assemblies[0].types, code.assemblies[1].types) = (0..5, 5..6);
        code.index_names();
        let text = write_type(&code, &NameIndex::new(&code), None, 5);
        assert!(text.contains("public UnityEngine.Debug log;"), "{text}");
    }

    #[test]
    fn accessors_get_the_names_of_their_properties() {
        let mut code = code();
        let method = |name: &str| Method {
            name: name.into(),
            flags: 6,
            implementation: 0,
            return_type: Type::STRING,
            parameters: Vec::new(),
            generic_parameters: Vec::new(),
            attributes: Vec::new(),
            return_attributes: Vec::new(),
            overrides: Vec::new(),
            import: None,
            body: Body::None,
        };
        let property = |name: &str, getter| Property {
            name: name.into(),
            property_type: Type::STRING,
            getter: Some(getter),
            setter: None,
            attributes: Vec::new(),
        };
        let definition = &mut code.types[2];
        let value = Parameter { name: "p0".into(), flags: 0, parameter_type: Type::STRING, default: None, attributes: Vec::new() };
        let setter = Method { parameters: vec![value], ..method("_d") };
        definition.methods = vec![method("_a"), method("get_Size"), method("Engine.IShape.get_Name"), method("get_Other"), setter];
        definition.properties = vec![property("_b", 0), property("_c", 1), property("Engine.IShape.Name", 2), property("Other", 3)];
        definition.properties[0].setter = Some(4);
        code.name_accessors();
        let definition = code.get(2);
        let methods: Vec<&str> = definition.methods.iter().map(|m| &*m.name).collect();
        let properties: Vec<&str> = definition.properties.iter().map(|p| &*p.name).collect();
        assert_eq!(methods, ["get__b", "get_Size", "Engine.IShape.get_Name", "get_Other", "set__b"]);
        assert_eq!(&*definition.methods[4].parameters[0].name, "value");
        assert_eq!(properties, ["_b", "Size", "Engine.IShape.Name", "Other"]);
        // The code of .NET assemblies looks for the old name.
        let id = |index| MethodId { owner: 2, index };
        assert!(code.is_called(id(0), "_a") && !code.is_called(id(0), "get__b") && code.is_called(id(1), "get_Size"));
    }
}
