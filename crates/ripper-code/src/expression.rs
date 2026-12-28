//! Writes statements and expressions as C#.

use std::fmt::Write;
use std::sync::Arc;

use crate::ast::*;
use crate::model::*;
use crate::names::{Scope, identifier, short_name};

/// Writes the parts of a source file.
pub struct Writer<'a> {
    pub scope: Scope<'a>,
    pub text: String,
    pub indent: usize,
    pub variables: Vec<Variable>,
}

/// How strongly the parts of an expression belong together
mod strength {
    pub const LOWEST: u8 = 0;
    pub const ASSIGNMENT: u8 = 1;
    pub const CONDITIONAL: u8 = 2;
    pub const COALESCE: u8 = 3;
    pub const RELATIONAL: u8 = 10;
    pub const UNARY: u8 = 14;
    pub const PRIMARY: u8 = 15;
}
use strength::*;

fn binary(op: BinaryOp) -> (u8, &'static str) {
    match op {
        BinaryOp::Multiply => (13, "*"),
        BinaryOp::Divide => (13, "/"),
        BinaryOp::Remainder => (13, "%"),
        BinaryOp::Add => (12, "+"),
        BinaryOp::Subtract => (12, "-"),
        BinaryOp::ShiftLeft => (11, "<<"),
        BinaryOp::ShiftRight => (11, ">>"),
        BinaryOp::Less => (RELATIONAL, "<"),
        BinaryOp::LessOrEqual => (RELATIONAL, "<="),
        BinaryOp::Greater => (RELATIONAL, ">"),
        BinaryOp::GreaterOrEqual => (RELATIONAL, ">="),
        BinaryOp::Equal => (9, "=="),
        BinaryOp::NotEqual => (9, "!="),
        BinaryOp::And => (8, "&"),
        BinaryOp::Xor => (7, "^"),
        BinaryOp::Or => (6, "|"),
        BinaryOp::AndAlso => (5, "&&"),
        BinaryOp::OrElse => (4, "||"),
        BinaryOp::Coalesce => (COALESCE, "??"),
    }
}

fn strength_of(value: &Expr) -> u8 {
    match value {
        Expr::Constant(constant) => match constant {
            Constant::F32(v) if v.is_sign_negative() => UNARY,
            Constant::F64(v) if v.is_sign_negative() => UNARY,
            Constant::F32(_) | Constant::F64(_) => PRIMARY,
            _ if constant.as_i64().is_some_and(|v| v < 0) && !matches!(constant, Constant::U64(_)) => UNARY,
            _ => PRIMARY,
        },
        // It can be a name, several names or a conversion.
        Expr::Enum(..) => 6,
        Expr::Unary(..) | Expr::Cast(..) | Expr::Await(..) | Expr::Dereference(..) | Expr::AddressOf(_) => UNARY,
        Expr::Increment(is_prefix, ..) if *is_prefix => UNARY,
        Expr::Binary(op, ..) => binary(*op).0,
        Expr::As(..) | Expr::Is(..) => RELATIONAL,
        Expr::Conditional(..) => CONDITIONAL,
        Expr::Assign(..) | Expr::Lambda(_) | Expr::Throw(_) => ASSIGNMENT,
        _ => PRIMARY,
    }
}

pub fn write_string(text: &mut String, value: &str) {
    text.push('"');
    value.chars().for_each(|c| write_char(text, c, '"'));
    text.push('"');
}

fn write_char(text: &mut String, c: char, quote: char) {
    match c {
        '\\' => text.push_str("\\\\"),
        '\n' => text.push_str("\\n"),
        '\r' => text.push_str("\\r"),
        '\t' => text.push_str("\\t"),
        '\0' => text.push_str("\\0"),
        c if c == quote => {
            text.push('\\');
            text.push(c);
        }
        c if c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202F}' | '\u{E000}'..='\u{F8FF}' | '\u{FEFF}' | '\u{FFFD}') =>
        {
            let _ = write!(text, "\\u{:04X}", c as u32);
        }
        c => text.push(c),
    }
}

/// The shortest text for a number, as `1` or `2.5E+20`
fn float_text(value: f64, short: String) -> String {
    let short = short.strip_suffix(".0").map(str::to_owned).unwrap_or(short);
    debug_assert!(value.is_finite());
    short.replace('e', "E").replace("E", if short.contains("e-") { "E" } else { "E+" })
}

pub fn write_constant(text: &mut String, constant: &Constant) {
    let mut add = |value: std::fmt::Arguments| {
        let _ = text.write_fmt(value);
    };
    match constant {
        Constant::Null => add(format_args!("null")),
        Constant::Bool(value) => add(format_args!("{value}")),
        Constant::Char(value) => {
            text.push('\'');
            match char::from_u32((*value).into()) {
                Some(c) => write_char(text, c, '\''),
                None => {
                    let _ = write!(text, "\\u{value:04X}");
                }
            }
            text.push('\'');
        }
        Constant::I8(value) => add(format_args!("{value}")),
        Constant::U8(value) => add(format_args!("{value}")),
        Constant::I16(value) => add(format_args!("{value}")),
        Constant::U16(value) => add(format_args!("{value}")),
        Constant::I32(i32::MAX) => add(format_args!("int.MaxValue")),
        Constant::I32(i32::MIN) => add(format_args!("int.MinValue")),
        Constant::I32(value) => add(format_args!("{value}")),
        Constant::U32(u32::MAX) => add(format_args!("uint.MaxValue")),
        Constant::U32(value) => add(format_args!("{value}u")),
        Constant::I64(i64::MAX) => add(format_args!("long.MaxValue")),
        Constant::I64(i64::MIN) => add(format_args!("long.MinValue")),
        Constant::I64(value) => add(format_args!("{value}L")),
        Constant::U64(u64::MAX) => add(format_args!("ulong.MaxValue")),
        Constant::U64(value) => add(format_args!("{value}uL")),
        Constant::F32(value) if value.is_nan() => add(format_args!("float.NaN")),
        Constant::F32(f32::INFINITY) => add(format_args!("float.PositiveInfinity")),
        Constant::F32(f32::NEG_INFINITY) => add(format_args!("float.NegativeInfinity")),
        Constant::F32(f32::MAX) => add(format_args!("float.MaxValue")),
        Constant::F32(f32::MIN) => add(format_args!("float.MinValue")),
        Constant::F32(value) => add(format_args!("{}f", float_text((*value).into(), format!("{value:?}")))),
        Constant::F64(value) if value.is_nan() => add(format_args!("double.NaN")),
        Constant::F64(f64::INFINITY) => add(format_args!("double.PositiveInfinity")),
        Constant::F64(f64::NEG_INFINITY) => add(format_args!("double.NegativeInfinity")),
        Constant::F64(f64::MAX) => add(format_args!("double.MaxValue")),
        Constant::F64(f64::MIN) => add(format_args!("double.MinValue")),
        Constant::F64(value) => {
            let number = float_text(*value, format!("{value:?}"));
            let is_whole = !number.contains(['.', 'E']);
            add(format_args!("{number}{}", if is_whole { ".0" } else { "" }));
        }
        Constant::String(value) => write_string(text, value),
    }
}

/// The name of the property to which an accessor belongs
pub fn property_name(accessor: &str) -> &str {
    let name = accessor.rsplit_once('.').map_or(accessor, |(_, name)| name);
    ["get_", "set_", "add_", "remove_"].iter().find_map(|prefix| name.strip_prefix(prefix)).unwrap_or(name)
}

/// Whether a type is or contains one without a name, like that of `new { a = 1 }`
fn has_anonymous(code: &Code, of: &Type) -> bool {
    match of {
        Type::Generic(generic) => has_anonymous(code, &generic.0) || generic.1.iter().any(|t| has_anonymous(code, t)),
        Type::Array(inner) | Type::Matrix(inner, _) | Type::Reference(inner) => has_anonymous(code, inner),
        _ => code.name_of(of).is_some_and(|(_, name)| name.starts_with("<>f__AnonymousType")),
    }
}

impl<'a> Writer<'a> {
    pub fn line(&mut self, content: &str) {
        self.start_line();
        self.text.push_str(content);
        self.text.push('\n');
    }

    pub fn start_line(&mut self) {
        self.text.extend(std::iter::repeat_n("    ", self.indent));
    }

    pub fn write_type(&mut self, of: &Type) {
        self.scope.write(&mut self.text, of);
    }

    /// The names and numbers of the values of an enumeration
    pub fn write_enum(&mut self, of: &Type, value: i64) {
        let code = self.scope.code;
        let Some(definition) = code.definition(of).map(|id| code.get(id)) else {
            return self.write_enum_number(of, value);
        };
        let values: Vec<(&Arc<str>, i64)> =
            definition.fields.iter().filter_map(|f| Some((&f.name, f.constant.as_ref()?.as_i64()?))).collect();
        // Old names of a value can be errors.
        let is_old =
            |name: &str| definition.fields.iter().any(|f| *f.name == *name && has_attribute(code, &f.attributes, "ObsoleteAttribute"));
        let mut same = values.iter().filter(|(_, v)| *v == value);
        if let Some((name, _)) = same.clone().find(|(name, _)| !is_old(name)).or_else(|| same.next()) {
            self.write_type(of);
            let _ = write!(self.text, ".{}", identifier(name));
            return;
        }
        let mut names = Vec::new();
        if value != 0 && has_attribute(code, &definition.attributes, "FlagsAttribute") {
            let mut rest = value;
            for (name, part) in values.iter().rev().filter(|(_, v)| *v != 0) {
                if rest & part == *part {
                    names.push(name);
                    rest &= !part;
                }
            }
            if rest != 0 {
                names.clear();
            }
        }
        if names.is_empty() {
            return self.write_enum_number(of, value);
        }
        for (index, name) in names.into_iter().rev().enumerate() {
            if index > 0 {
                self.text.push_str(" | ");
            }
            self.write_type(of);
            let _ = write!(self.text, ".{}", identifier(name));
        }
    }

    fn write_enum_number(&mut self, of: &Type, value: i64) {
        self.text.push('(');
        self.write_type(of);
        self.text.push(')');
        let value = match self.scope.code.enum_type(of) {
            Some(Primitive::U8) => value & 0xFF,
            Some(Primitive::U16) => value & 0xFFFF,
            Some(Primitive::U32) => value & 0xFFFF_FFFF,
            _ => value,
        };
        let _ = if value < 0 { write!(self.text, "({value})") } else { write!(self.text, "{value}") };
    }

    fn variable_name(&self, variable: VarId) -> String {
        self.variables.get(variable as usize).map_or_else(|| format!("variable{variable}"), |v| identifier(&v.name))
    }

    fn has_variable(&self, name: &str) -> bool {
        self.variables.iter().any(|v| v.name == name)
    }

    pub fn write_expression(&mut self, value: &Expr) {
        self.expression(value, LOWEST);
    }

    /// Writes an expression, in parentheses if it is weaker than needed.
    fn expression(&mut self, value: &Expr, needed: u8) {
        let needs_parentheses = strength_of(value) < needed && !matches!(value, Expr::Enum(of, number) if self.is_named(of, *number));
        if needs_parentheses {
            self.text.push('(');
        }
        self.bare_expression(value);
        if needs_parentheses {
            self.text.push(')');
        }
    }

    fn is_named(&self, of: &Type, value: i64) -> bool {
        let code = self.scope.code;
        let Some(id) = code.definition(of) else { return false };
        code.get(id).fields.iter().any(|f| f.constant.as_ref().and_then(Constant::as_i64) == Some(value))
    }

    fn list(&mut self, values: &[Expr]) {
        for (index, value) in values.iter().enumerate() {
            if index > 0 {
                self.text.push_str(", ");
            }
            self.expression(value, ASSIGNMENT);
        }
    }

    /// Writes the object of a member with a dot. The own object is left out if the name is clear.
    fn target(&mut self, target: &Expr, name: &str) {
        if *target == Expr::This && !self.has_variable(name) {
            return;
        }
        let target = match target {
            Expr::AddressOf(inner) => inner,
            other => other,
        };
        self.expression(target, PRIMARY);
        self.text.push('.');
    }

    /// Writes the type of a static member with a dot, if it is not a type around the place.
    fn static_target(&mut self, owner: &Type, name: &str) {
        let code = self.scope.code;
        let is_same = |id: TypeId| {
            let parameters = code.get(id).generic_parameters.len();
            let has_same_arguments = owner.arguments().iter().enumerate().all(|(i, t)| *t == Type::TypeParameter(i as u16));
            *owner.definition() == Type::Class(id) && (parameters == 0 || has_same_arguments)
        };
        if self.scope.types.last().is_some_and(|&t| is_same(t)) && !self.has_variable(name) {
            return;
        }
        // Members of the types around the place can have the same name as the type.
        self.scope.write_target(&mut self.text, owner);
        self.text.push('.');
    }

    /// Whether a type has a method with the name of an extension method. C# would call that one.
    fn has_own_method(&self, target: &Expr, method: &MethodRef, name: &str) -> bool {
        let code = self.scope.code;
        let target = if let Expr::AddressOf(inner) = target { inner } else { target };
        let of = match target {
            Expr::This => self.scope.types.last().map(|&id| Type::Class(id)),
            Expr::Variable(variable) => self.variables.get(*variable as usize).map(|v| v.var_type.clone()),
            Expr::Field(_, field) => Some(field.field_type.clone()),
            Expr::Call(_, method, _) | Expr::Property(_, method, _) => Some(method.result.clone()),
            Expr::New(method, ..) => Some(method.owner.clone()),
            _ => method.parameters.first().cloned(),
        };
        let mut next = of.map(|of| if let Type::Reference(inner) = of { (*inner).clone() } else { of });
        for _ in 0..20 {
            let Some(of) = next else { return false };
            let Some(id) = code.definition(&of) else { return false };
            let has_name = |m: &Method| {
                let required = m.parameters.iter().filter(|p| p.flags & parameter_flags::OPTIONAL == 0).count();
                *m.name == *name && required < method.parameters.len() && m.flags & method_flags::STATIC == 0
            };
            if code.get(id).methods.iter().any(has_name) {
                return true;
            }
            next = code.parent(&of);
        }
        false
    }

    fn method_definition(&self, method: &MethodRef) -> Option<&'a Method> {
        let id = method.id?;
        self.scope.code.get(id.owner).methods.get(id.index as usize)
    }

    pub fn arguments(&mut self, method: &MethodRef, arguments: &[Expr], skipped: usize) {
        let definition = self.method_definition(method);
        let code = self.scope.code;
        let mut arguments = arguments;
        let mut extra: &[Expr] = &[];
        // The last parameter can take any number of values.
        if let (Some(definition), Some((Expr::NewArray(_, _, Some(items)), rest))) = (definition, arguments.split_last())
            && definition.parameters.last().is_some_and(|p| has_attribute(code, &p.attributes, "ParamArrayAttribute"))
            && arguments.len() + skipped == definition.parameters.len()
            && !matches!(items.as_slice(), [Expr::Constant(Constant::Null) | Expr::NewArray(..)])
            && !self.has_plain_method(method, rest.len() + skipped + items.len())
        {
            (arguments, extra) = (rest, items);
        }
        for (index, value) in arguments.iter().chain(extra).enumerate() {
            if index > 0 {
                self.text.push_str(", ");
            }
            let number = index + skipped;
            if index < arguments.len() && matches!(method.parameters.get(number), Some(Type::Reference(_))) {
                let kind = ReferenceKind::new(definition.and_then(|d| d.parameters.get(number)).map_or(0, |p| p.flags));
                let inner = match value {
                    Expr::AddressOf(inner) => inner,
                    other => other,
                };
                if kind == ReferenceKind::In {
                    self.expression(inner, ASSIGNMENT);
                    continue;
                }
                self.text.push_str(kind.keyword());
                self.expression(inner, UNARY);
                continue;
            }
            self.expression(value, ASSIGNMENT);
        }
    }

    /// Whether another method with the same name takes exactly so many values. C# prefers it to one with a list.
    fn has_plain_method(&self, method: &MethodRef, count: usize) -> bool {
        let Some(id) = method.id else { return false };
        let methods = &self.scope.code.get(id.owner).methods;
        methods.iter().enumerate().any(|(index, other)| {
            let has_list = other.parameters.last().is_some_and(|p| has_attribute(self.scope.code, &p.attributes, "ParamArrayAttribute"));
            index != id.index as usize && other.name == method.name && other.parameters.len() == count && !has_list
        })
    }

    fn type_arguments(&mut self, arguments: &[Type]) {
        if arguments.is_empty() {
            return;
        }
        self.text.push('<');
        for (index, argument) in arguments.iter().enumerate() {
            if index > 0 {
                self.text.push_str(", ");
            }
            self.write_type(argument);
        }
        self.text.push('>');
    }

    fn call(&mut self, target: Option<&Expr>, method: &MethodRef, arguments: &[Expr]) {
        let code = self.scope.code;
        let name = method.name.rsplit_once('.').map_or(&*method.name, |(_, name)| name).to_owned();
        let is_extension = target.is_none()
            && !arguments.is_empty()
            && self.method_definition(method).is_some_and(|d| has_attribute(code, &d.attributes, "ExtensionAttribute"))
            && !matches!(arguments[0], Expr::Constant(Constant::Null) | Expr::Default(_) | Expr::Lambda(_) | Expr::Delegate(..))
            && !self.has_own_method(&arguments[0], method, &name);
        let mut skipped = 0;
        match target {
            Some(target) => self.target(target, &name),
            None if is_extension => {
                if let Some((namespace, _)) = code.name_of(&method.owner).filter(|(namespace, _)| !namespace.is_empty()) {
                    self.scope.usings.insert(namespace.into());
                }
                let target = match &arguments[0] {
                    Expr::AddressOf(inner) => inner,
                    other => other,
                };
                self.expression(target, PRIMARY);
                self.text.push('.');
                skipped = 1;
            }
            None => self.static_target(&method.owner, &name),
        }
        // Local functions have names like `<Method>g__Name|1_0`.
        self.text.push_str(&identifier(short_name(&name)));
        if !method.is_inferred {
            self.type_arguments(&method.arguments);
        }
        self.text.push('(');
        self.arguments(method, &arguments[skipped..], skipped);
        self.text.push(')');
    }

    fn bare_expression(&mut self, value: &Expr) {
        match value {
            Expr::Constant(constant) => write_constant(&mut self.text, constant),
            Expr::Enum(of, number) => self.write_enum(of, *number),
            Expr::Default(of) => {
                self.text.push_str("default(");
                self.write_type(of);
                self.text.push(')');
            }
            Expr::This => self.text.push_str("this"),
            Expr::Base => self.text.push_str("base"),
            Expr::Receiver => {}
            Expr::Variable(variable) => {
                let name = self.variable_name(*variable);
                self.text.push_str(&name);
            }
            Expr::Field(target, field) => {
                match target {
                    Some(target) => self.target(target, &field.name),
                    None => self.static_target(&field.owner, &field.name),
                }
                self.text.push_str(&identifier(&field.name));
            }
            Expr::Property(target, method, arguments) => {
                let name = property_name(&method.name).to_owned();
                if arguments.is_empty() {
                    match target {
                        Some(target) => self.target(target, &name),
                        None => self.static_target(&method.owner, &name),
                    }
                    self.text.push_str(&identifier(&name));
                } else {
                    if let Some(target) = target {
                        let target = if let Expr::AddressOf(inner) = &**target { inner } else { target };
                        self.expression(target, PRIMARY);
                    }
                    self.text.push('[');
                    self.arguments(method, arguments, 0);
                    self.text.push(']');
                }
            }
            Expr::Call(target, method, arguments) => self.call(target.as_deref(), method, arguments),
            Expr::Invoke(target, method, arguments) => {
                self.expression(target, PRIMARY);
                if **target == Expr::Receiver {
                    self.text.push_str(".Invoke");
                }
                self.text.push('(');
                self.arguments(method, arguments, 0);
                self.text.push(')');
            }
            Expr::New(method, arguments, initializers)
                if (2..8).contains(&arguments.len())
                    && initializers.is_empty()
                    && self
                        .scope
                        .code
                        .name_of(&method.owner)
                        .is_some_and(|(space, name)| space == "System" && name.starts_with("ValueTuple`")) =>
            {
                self.text.push('(');
                self.list(arguments);
                self.text.push(')');
            }
            Expr::New(method, arguments, _) if has_anonymous(self.scope.code, method.owner.definition()) => {
                self.text.push_str("new { ");
                let definition = self.scope.code.definition(&method.owner).map(|id| self.scope.code.get(id));
                let names = definition.iter().flat_map(|d| &d.generic_parameters).map(|p| &*p.name);
                let names: Vec<&str> =
                    names.map(|n| n.strip_prefix('<').and_then(|n| n.split_once('>')).map_or(n, |(name, _)| name)).collect();
                for (index, value) in arguments.iter().enumerate() {
                    if index > 0 {
                        self.text.push_str(", ");
                    }
                    let _ = write!(self.text, "{} = ", identifier(names.get(index).unwrap_or(&"value")));
                    self.expression(value, ASSIGNMENT);
                }
                self.text.push_str(" }");
            }
            Expr::New(method, arguments, initializers) => {
                self.text.push_str("new ");
                self.write_type(&method.owner);
                if !arguments.is_empty() || initializers.is_empty() {
                    self.text.push('(');
                    self.arguments(method, arguments, 0);
                    self.text.push(')');
                }
                if !initializers.is_empty() {
                    self.initializers(initializers);
                }
            }
            Expr::NewArray(element, sizes, items) => self.new_array(element, sizes, items.as_deref()),
            Expr::Element(target, index) => {
                // `new T[1][0]` would be an array of arrays.
                let is_new = matches!(**target, Expr::NewArray(_, _, None));
                self.text.push_str(if is_new { "(" } else { "" });
                self.expression(target, PRIMARY);
                self.text.push_str(if is_new { ")" } else { "" });
                self.text.push('[');
                self.list(index);
                self.text.push(']');
            }
            Expr::Length(target) => {
                self.expression(target, PRIMARY);
                self.text.push_str(".Length");
            }
            Expr::Unary(op, inner) => {
                self.text.push(match op {
                    UnaryOp::Negate => '-',
                    UnaryOp::Not => '!',
                    UnaryOp::Complement => '~',
                });
                // `- -1` would be another operator without the parentheses.
                let is_negative = *op == UnaryOp::Negate && matches!(**inner, Expr::Unary(UnaryOp::Negate, _) | Expr::Constant(_));
                self.expression(inner, if is_negative { PRIMARY } else { UNARY });
            }
            Expr::Binary(op, a, b) => {
                let (strength, symbol) = binary(*op);
                let is_right = *op == BinaryOp::Coalesce;
                self.expression(a, if is_right { strength + 1 } else { strength });
                let _ = write!(self.text, " {symbol} ");
                self.expression(b, if is_right { strength } else { strength + 1 });
            }
            Expr::Assign(op, target, value) => {
                self.expression(target, UNARY);
                let _ = write!(self.text, " {}= ", op.map_or("", |op| binary(op).1));
                if let (None, Expr::AddressOf(inner)) = (op, &**value) {
                    self.text.push_str("ref ");
                    return self.expression(inner, UNARY);
                }
                self.expression(value, ASSIGNMENT);
            }
            Expr::Increment(is_prefix, is_decrement, target) => {
                let symbol = if *is_decrement { "--" } else { "++" };
                if *is_prefix {
                    self.text.push_str(symbol);
                }
                self.expression(target, PRIMARY);
                if !is_prefix {
                    self.text.push_str(symbol);
                }
            }
            Expr::Cast(Type::Pointer(of), inner) if matches!(&**inner, Expr::AddressOf(_)) => {
                let Expr::AddressOf(target) = &**inner else { return };
                let is_same = matches!(&**target, Expr::Variable(v) if self.variables.get(*v as usize).is_some_and(|v| v.var_type == **of));
                if !is_same {
                    self.text.push('(');
                    self.write_type(&Type::Pointer(of.clone()));
                    self.text.push(')');
                }
                self.text.push('&');
                self.expression(target, UNARY);
            }
            Expr::Cast(of, inner) => {
                self.text.push('(');
                self.write_type(of);
                self.text.push(')');
                if let (Type::Pointer(_), Expr::AddressOf(inner)) = (of, &**inner) {
                    self.text.push('&');
                    return self.expression(inner, UNARY);
                }
                // `(T)-1` would be a subtraction.
                let is_number = strength_of(inner) == UNARY && matches!(**inner, Expr::Constant(_) | Expr::Unary(UnaryOp::Negate, _));
                // `(T)&x` would be another operator, too.
                if let Expr::Cast(Type::Pointer(_), address) = &**inner
                    && matches!(**address, Expr::AddressOf(_))
                    && !matches!(of, Type::Pointer(_))
                {
                    self.text.push('(');
                    self.expression(inner, LOWEST);
                    self.text.push(')');
                    return;
                }
                self.expression(inner, if is_number { PRIMARY } else { UNARY });
            }
            Expr::As(inner, of) => {
                self.expression(inner, RELATIONAL);
                self.text.push_str(" as ");
                self.write_type(of);
            }
            Expr::Is(inner, of, variable) => {
                self.expression(inner, RELATIONAL);
                self.text.push_str(" is ");
                self.write_type(of);
                if let Some(variable) = variable {
                    let name = self.variable_name(*variable);
                    let _ = write!(self.text, " {name}");
                }
            }
            Expr::Conditional(condition, a, b) => {
                self.expression(condition, COALESCE);
                self.text.push_str(" ? ");
                self.expression(a, CONDITIONAL);
                self.text.push_str(" : ");
                self.expression(b, CONDITIONAL);
            }
            Expr::NullConditional(target, rest) => {
                self.expression(target, PRIMARY);
                self.text.push('?');
                self.expression(rest, PRIMARY);
            }
            Expr::TypeOf(of) => {
                self.text.push_str("typeof(");
                self.write_type(of);
                self.text.push(')');
            }
            Expr::SizeOf(of) => {
                self.text.push_str("sizeof(");
                self.write_type(of);
                self.text.push(')');
            }
            Expr::AddressOf(inner) => {
                self.text.push_str("ref ");
                self.expression(inner, UNARY);
            }
            Expr::Dereference(inner, _) => {
                self.text.push('*');
                self.expression(inner, UNARY);
            }
            Expr::Delegate(_, target, method) => {
                let name = method.name.rsplit_once('.').map_or(&*method.name, |(_, name)| name).to_owned();
                match target {
                    Some(target) => self.target(target, &name),
                    None => self.static_target(&method.owner, &name),
                }
                self.text.push_str(&identifier(&name));
                self.type_arguments(&method.arguments);
            }
            Expr::Lambda(lambda) => self.lambda(lambda),
            Expr::Await(inner, _) => {
                self.text.push_str("await ");
                self.expression(inner, UNARY);
            }
            Expr::Tuple(items) => {
                self.text.push('(');
                self.list(items);
                self.text.push(')');
            }
            Expr::Interpolated(parts) => self.interpolated(parts),
            Expr::StackAlloc(of, size) => {
                self.text.push_str("stackalloc ");
                self.write_type(of);
                self.text.push('[');
                self.expression(size, LOWEST);
                self.text.push(']');
            }
            Expr::Throw(inner) => {
                self.text.push_str("throw ");
                self.expression(inner, ASSIGNMENT);
            }
            Expr::Unknown(reason, of, parts) => {
                let _ = write!(self.text, "/* {} */ default(", reason.replace("*/", "* /"));
                self.write_type(of);
                self.text.push(')');
                let _ = parts;
            }
        }
    }

    fn interpolated(&mut self, parts: &[Interpolation]) {
        self.text.push_str("$\"");
        for part in parts {
            match part {
                Interpolation::Text(value) => {
                    let mut escaped = String::new();
                    value.chars().for_each(|c| write_char(&mut escaped, c, '"'));
                    self.text.push_str(&escaped.replace('{', "{{").replace('}', "}}"));
                }
                Interpolation::Value(value, alignment, format) => {
                    self.text.push('{');
                    // A colon would begin the format.
                    self.expression(value, COALESCE);
                    if let Some(alignment) = alignment {
                        let _ = write!(self.text, ",{alignment}");
                    }
                    if let Some(format) = format {
                        let _ = write!(self.text, ":{format}");
                    }
                    self.text.push('}');
                }
            }
        }
        self.text.push('"');
    }

    fn initializers(&mut self, initializers: &[Initializer]) {
        self.text.push('\n');
        self.line("{");
        self.indent += 1;
        for (index, initializer) in initializers.iter().enumerate() {
            self.start_line();
            match initializer {
                Initializer::Member(name, value) => {
                    let _ = write!(self.text, "{} = ", identifier(name));
                    self.expression(value, ASSIGNMENT);
                }
                Initializer::Element(values) => match values.as_slice() {
                    [value] => self.expression(value, CONDITIONAL),
                    values => {
                        self.text.push_str("{ ");
                        self.list(values);
                        self.text.push_str(" }");
                    }
                },
                Initializer::Index(index, value) => {
                    self.text.push('[');
                    self.list(index);
                    self.text.push_str("] = ");
                    self.expression(value, ASSIGNMENT);
                }
            }
            self.text.push_str(if index + 1 < initializers.len() { ",\n" } else { "\n" });
        }
        self.indent -= 1;
        self.start_line();
        self.text.push('}');
    }

    fn new_array(&mut self, element: &Type, sizes: &[Expr], items: Option<&[Expr]>) {
        self.text.push_str("new ");
        // `new int[3][]` has the size in the first brackets.
        let mut inner = element;
        let mut ranks = String::new();
        loop {
            match inner {
                Type::Array(next) => {
                    ranks.push_str("[]");
                    inner = next;
                }
                Type::Matrix(next, rank) => {
                    ranks.push('[');
                    ranks.extend((1..*rank).map(|_| ','));
                    ranks.push(']');
                    inner = next;
                }
                _ => break,
            }
        }
        self.write_type(inner);
        self.text.push('[');
        match items {
            Some(_) => self.text.extend((1..sizes.len()).map(|_| ',')),
            None => self.list(sizes),
        }
        self.text.push(']');
        self.text.push_str(&ranks);
        let Some(items) = items else { return };
        let is_short =
            items.len() <= 8 && items.iter().all(|i| matches!(i, Expr::Constant(_) | Expr::Variable(_) | Expr::Enum(..) | Expr::TypeOf(_)));
        if items.is_empty() {
            self.text.push_str(" { }");
        } else if is_short {
            self.text.push_str(" { ");
            self.list(items);
            self.text.push_str(" }");
        } else {
            self.text.push('\n');
            self.line("{");
            self.indent += 1;
            let is_simple = items.iter().all(|i| matches!(i, Expr::Constant(c) if !matches!(c, Constant::String(_))));
            for part in items.chunks(if is_simple { 16 } else { 1 }) {
                self.start_line();
                self.list(part);
                self.text.push_str(",\n");
            }
            // The last comma is not needed.
            self.text.truncate(self.text.len() - 2);
            self.text.push('\n');
            self.indent -= 1;
            self.start_line();
            self.text.push('}');
        }
    }

    /// Writes a parameter of a function in a method.
    fn parameter(&mut self, parameter: VarId) {
        let Some(Variable { var_type, reference, .. }) = self.variables.get(parameter as usize).cloned() else { return };
        match &var_type {
            Type::Reference(inner) => {
                self.text.push_str(reference.keyword());
                self.write_type(inner);
            }
            of => self.write_type(of),
        }
        let name = self.variable_name(parameter);
        let _ = write!(self.text, " {name}");
    }

    fn lambda(&mut self, lambda: &Lambda) {
        if lambda.is_async {
            self.text.push_str("async ");
        }
        let has_references = lambda
            .parameters
            .iter()
            .any(|&p| matches!(self.variables.get(p as usize), Some(Variable { var_type: Type::Reference(_), .. })));
        match lambda.parameters.as_slice() {
            [parameter] if !has_references => {
                let name = self.variable_name(*parameter);
                self.text.push_str(&name);
            }
            parameters => {
                self.text.push('(');
                for (index, &parameter) in parameters.iter().enumerate() {
                    if index > 0 {
                        self.text.push_str(", ");
                    }
                    if has_references {
                        self.parameter(parameter);
                    } else {
                        let name = self.variable_name(parameter);
                        self.text.push_str(&name);
                    }
                }
                self.text.push(')');
            }
        }
        self.text.push_str(" => ");
        let is_nothing = |value: &Expr| matches!(value, Expr::Unknown(_, of, _) | Expr::Default(of) if *of == Type::VOID);
        match lambda.block.as_slice() {
            [Stmt::Expr(value)] if is_nothing(value) => {
                self.text.push_str("{ ");
                self.expression(value, ASSIGNMENT);
                let end = self.text.trim_end_matches(" default(void)").len();
                self.text.truncate(end);
                self.text.push_str(" }");
            }
            [Stmt::Return(Some(value)) | Stmt::Expr(value)] => self.expression(value, ASSIGNMENT),
            [] => self.text.push_str("{ }"),
            block => {
                self.text.push('\n');
                self.block(block);
                // The end of the expression follows directly.
                self.text.truncate(self.text.trim_end_matches('\n').len());
            }
        }
    }

    /// Writes statements in braces.
    pub fn block(&mut self, block: &[Stmt]) {
        self.line("{");
        self.indent += 1;
        self.statements(block);
        self.indent -= 1;
        self.line("}");
    }

    pub fn statements(&mut self, block: &[Stmt]) {
        for (index, statement) in block.iter().enumerate() {
            self.statement(statement);
            // C# needs a statement after each label.
            if matches!(statement, Stmt::Label(_))
                && block[index + 1..].iter().all(|s| matches!(s, Stmt::Comment(_) | Stmt::Expr(Expr::Unknown(..)) | Stmt::LocalFunction(_)))
            {
                self.line(";");
            }
        }
    }

    fn head(&mut self, keyword: &str, value: &Expr) {
        self.start_line();
        let _ = write!(self.text, "{keyword} (");
        self.expression(value, LOWEST);
        self.text.push_str(")\n");
    }

    fn declaration(&mut self, variable: VarId, value: Option<&Expr>) {
        let of = self.variables.get(variable as usize).map_or(Type::OBJECT, |v| v.var_type.clone());
        match &of {
            Type::Reference(inner) if self.variables[variable as usize].reference == ReferenceKind::In => {
                self.text.push_str("ref readonly ");
                self.write_type(inner);
            }
            _ if has_anonymous(self.scope.code, &of) => self.text.push_str("var"),
            _ => self.write_type(&of),
        }
        let name = self.variable_name(variable);
        let _ = write!(self.text, " {name}");
        if let Some(value) = value {
            self.text.push_str(" = ");
            self.expression(value, ASSIGNMENT);
        }
    }

    pub fn statement(&mut self, statement: &Stmt) {
        match statement {
            Stmt::Expr(Expr::Unknown(reason, ..)) => self.line(&format!("// {reason}")),
            Stmt::Expr(value) => {
                self.start_line();
                let is_statement = matches!(
                    value,
                    Expr::Call(..)
                        | Expr::Invoke(..)
                        | Expr::New(..)
                        | Expr::Assign(..)
                        | Expr::Increment(..)
                        | Expr::Await(..)
                        | Expr::NullConditional(..)
                        | Expr::Throw(_)
                        | Expr::Unknown(..)
                );
                if !is_statement {
                    self.text.push_str("_ = ");
                }
                self.expression(value, LOWEST);
                self.text.push_str(";\n");
            }
            Stmt::Declare(variable, value) => {
                self.start_line();
                self.declaration(*variable, value.as_ref());
                self.text.push_str(";\n");
            }
            Stmt::If(condition, then, other) => {
                self.head("if", condition);
                self.block(then);
                let mut other = other;
                loop {
                    match other.as_slice() {
                        [] => break,
                        [Stmt::If(condition, then, rest)] => {
                            self.head("else if", condition);
                            self.block(then);
                            other = rest;
                        }
                        block => {
                            self.line("else");
                            self.block(block);
                            break;
                        }
                    }
                }
            }
            Stmt::While(condition, block) => {
                self.head("while", condition);
                self.block(block);
            }
            Stmt::DoWhile(block, condition) => {
                self.line("do");
                self.block(block);
                self.start_line();
                self.text.push_str("while (");
                self.expression(condition, LOWEST);
                self.text.push_str(");\n");
            }
            Stmt::For(start, condition, steps, block) => {
                self.start_line();
                self.text.push_str("for (");
                for (index, statement) in start.iter().enumerate() {
                    if index > 0 {
                        self.text.push_str(", ");
                    }
                    match statement {
                        Stmt::Declare(variable, value) => self.declaration(*variable, value.as_ref()),
                        Stmt::Expr(value) => self.expression(value, LOWEST),
                        _ => {}
                    }
                }
                self.text.push(';');
                if let Some(condition) = condition {
                    self.text.push(' ');
                    self.expression(condition, LOWEST);
                }
                self.text.push(';');
                if !steps.is_empty() {
                    self.text.push(' ');
                    self.list(steps);
                }
                self.text.push_str(")\n");
                self.block(block);
            }
            Stmt::Foreach(variable, items, block) => {
                self.start_line();
                self.text.push_str("foreach (");
                self.declaration(*variable, None);
                self.text.push_str(" in ");
                self.expression(items, LOWEST);
                self.text.push_str(")\n");
                self.block(block);
            }
            Stmt::Switch(value, parts) => {
                self.head("switch", value);
                self.line("{");
                for (labels, block) in parts {
                    for label in labels {
                        self.start_line();
                        match label {
                            Some(label) => {
                                self.text.push_str("case ");
                                self.expression(label, LOWEST);
                                self.text.push_str(":\n");
                            }
                            None => self.text.push_str("default:\n"),
                        }
                    }
                    // Variables of the parts would be in the same scope otherwise.
                    if block.iter().any(|s| matches!(s, Stmt::Declare(..))) {
                        self.block(block);
                    } else {
                        self.indent += 1;
                        self.statements(block);
                        self.indent -= 1;
                    }
                }
                self.line("}");
            }
            Stmt::Return(value) => self.simple("return", value.as_ref()),
            Stmt::YieldReturn(value) => self.simple("yield return", Some(value)),
            Stmt::YieldBreak => self.line("yield break;"),
            Stmt::Throw(value) => self.simple("throw", value.as_ref()),
            Stmt::Break => self.line("break;"),
            Stmt::Continue => self.line("continue;"),
            Stmt::Goto(label) => self.line(&format!("goto IL_{label:04X};")),
            Stmt::Label(label) => {
                self.indent = self.indent.saturating_sub(1);
                self.line(&format!("IL_{label:04X}:"));
                self.indent += 1;
            }
            Stmt::Try(block, catches, finally) => {
                self.line("try");
                self.block(block);
                for catch in catches {
                    self.start_line();
                    self.text.push_str("catch");
                    if let Some(exception) = &catch.exception {
                        self.text.push_str(" (");
                        self.write_type(exception);
                        if let Some(variable) = catch.variable {
                            let name = self.variable_name(variable);
                            let _ = write!(self.text, " {name}");
                        }
                        self.text.push(')');
                    }
                    if let Some(filter) = &catch.filter {
                        self.text.push_str(" when (");
                        self.expression(filter, LOWEST);
                        self.text.push(')');
                    }
                    self.text.push('\n');
                    self.block(&catch.block);
                }
                if let Some(finally) = finally {
                    self.line("finally");
                    self.block(finally);
                }
            }
            Stmt::Using(variable, value, block) => {
                self.start_line();
                self.text.push_str("using (");
                match variable {
                    Some(variable) => self.declaration(*variable, Some(value)),
                    None => self.expression(value, LOWEST),
                }
                self.text.push_str(")\n");
                self.block(block);
            }
            Stmt::Fixed(variable, value, block) => {
                self.start_line();
                self.text.push_str("fixed (");
                let of = self.variables.get(*variable as usize).map_or(Type::OBJECT, |v| v.var_type.clone());
                self.write_type(&of);
                let name = self.variable_name(*variable);
                let _ = write!(self.text, " {name} = ");
                if let Expr::Cast(_, inner) = value
                    && let Expr::AddressOf(place) = &**inner
                {
                    self.text.push('&');
                    self.expression(place, UNARY);
                } else {
                    self.expression(value, LOWEST);
                }
                self.text.push_str(")\n");
                self.block(block);
            }
            Stmt::Lock(value, block) => {
                self.head("lock", value);
                self.block(block);
            }
            Stmt::LocalFunction(function) => {
                self.start_line();
                self.text.push_str(if function.is_static { "static " } else { "" });
                self.text.push_str(if function.is_async { "async " } else { "" });
                self.write_type(&function.result);
                let _ = write!(self.text, " {}(", identifier(&function.name));
                for (index, &parameter) in function.parameters.iter().enumerate() {
                    if index > 0 {
                        self.text.push_str(", ");
                    }
                    self.parameter(parameter);
                }
                self.text.push_str(")\n");
                self.block(&function.block);
            }
            Stmt::Comment(content) => content.lines().for_each(|line| self.line(&format!("// {line}"))),
        }
    }

    fn simple(&mut self, keyword: &str, value: Option<&Expr>) {
        self.start_line();
        self.text.push_str(keyword);
        if let Some(value) = value {
            self.text.push(' ');
            self.expression(value, LOWEST);
        }
        self.text.push_str(";\n");
    }
}
