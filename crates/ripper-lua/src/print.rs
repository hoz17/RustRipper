//! Writes source code.

use std::fmt::Write;
use std::rc::Rc;

use crate::ast::{Block, Call, Closure, Expression, Field, Statement};
use crate::chunk::{Constant, Function};
use crate::decompile::{Body, Surroundings, decompile};
use crate::op::{Op, Operator, UnaryOperator, Version};

/// Tables and calls which are longer are written in several lines.
const MAX_WIDTH: usize = 110;

const KEYWORDS: [&str; 22] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in", "local", "nil", "not", "or", "repeat",
    "return", "then", "true", "until", "while",
];

/// Whether a text can be the name of a variable
pub fn is_identifier(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !KEYWORDS.contains(&text)
}

/// Writes the functions of a file.
pub struct Printer<'a> {
    pub out: String,
    version: Version,
    /// Whether the file has no names of variables
    is_stripped: bool,
    indent: usize,
    /// The functions around the current place
    functions: Vec<&'a Function>,
    /// How many functions could not be turned into source code, and why the first one could not
    pub failed: usize,
    pub first_error: Option<String>,
}

/// How strongly operators bind. Brackets are needed around those which bind less than the operator around them.
fn precedence(expression: &Expression) -> u8 {
    match expression {
        Expression::Binary(operator, ..) => operator_precedence(*operator),
        Expression::Concat(_) => operator_precedence(Operator::Concat),
        Expression::Unary(..) => UNARY,
        // Negative numbers are a number with an operator.
        Expression::Integer(value) if *value < 0 => UNARY,
        Expression::Float(value) if value.is_sign_negative() || value.is_nan() => UNARY,
        _ => 15,
    }
}

const UNARY: u8 = 12;

fn operator_precedence(operator: Operator) -> u8 {
    match operator {
        Operator::Or => 1,
        Operator::And => 2,
        Operator::Less | Operator::LessEqual | Operator::Greater | Operator::GreaterEqual | Operator::Equal | Operator::NotEqual => 3,
        Operator::BitOr => 4,
        Operator::BitXor => 5,
        Operator::BitAnd => 6,
        Operator::ShiftLeft | Operator::ShiftRight => 7,
        Operator::Concat => 9,
        Operator::Add | Operator::Subtract => 10,
        Operator::Multiply | Operator::Divide | Operator::FloorDivide | Operator::Modulo => 11,
        Operator::Power => 14,
    }
}

fn symbol(operator: Operator) -> &'static str {
    match operator {
        Operator::Or => "or",
        Operator::And => "and",
        Operator::Less => "<",
        Operator::LessEqual => "<=",
        Operator::Greater => ">",
        Operator::GreaterEqual => ">=",
        Operator::Equal => "==",
        Operator::NotEqual => "~=",
        Operator::BitOr => "|",
        Operator::BitXor => "~",
        Operator::BitAnd => "&",
        Operator::ShiftLeft => "<<",
        Operator::ShiftRight => ">>",
        Operator::Concat => "..",
        Operator::Add => "+",
        Operator::Subtract => "-",
        Operator::Multiply => "*",
        Operator::Divide => "/",
        Operator::FloorDivide => "//",
        Operator::Modulo => "%",
        Operator::Power => "^",
    }
}

/// Whether other values can follow after an expression, as in `a.b` and `a(b)`
fn is_prefix(expression: &Expression) -> bool {
    matches!(expression, Expression::Name(_) | Expression::Index(..) | Expression::Call(_) | Expression::Method(..))
}

/// The width of an expression in one line, or `None` if it is wider than the limit or has a function
fn width(expression: &Expression, limit: usize) -> Option<usize> {
    let list =
        |values: &[Expression], limit: usize| values.iter().try_fold(0, |sum: usize, v| Some(sum + width(v, limit.checked_sub(sum)?)? + 2));
    let result = match expression {
        Expression::Function(_) => return None,
        Expression::String(text) => text.len() + 2,
        Expression::Name(name) => name.len(),
        Expression::Index(object, key) => width(object, limit)? + width(key, limit)? + 1,
        Expression::Method(object, name) => width(object, limit)? + name.len() + 1,
        Expression::Call(call) => width(&call.function, limit)? + list(&call.arguments, limit)? + 2,
        Expression::Binary(_, left, right) => width(left, limit)? + width(right, limit)? + 5,
        Expression::Unary(_, value) => width(value, limit)? + 4,
        Expression::Concat(values) => list(values, limit)? + 2 * values.len(),
        Expression::Several(value, _) => width(value, limit)?,
        Expression::Table(fields) => fields.iter().try_fold(4, |sum: usize, field| {
            let rest = limit.checked_sub(sum)?;
            Some(
                sum + 2
                    + match field {
                        Field::Item(value) => width(value, rest)?,
                        Field::Named(key, value) => width(key, rest)? + width(value, rest)? + 3,
                        Field::Reserved => 0,
                    },
            )
        })?,
        _ => 6,
    };
    (result <= limit).then_some(result)
}

impl<'a> Printer<'a> {
    pub fn new(version: Version, is_stripped: bool) -> Self {
        Self { out: String::new(), version, is_stripped, indent: 0, functions: Vec::new(), failed: 0, first_error: None }
    }

    /// Writes the statements of the main function of a file.
    pub fn main(&mut self, function: &'a Function) {
        let captured: Vec<Rc<str>> = function.captured.iter().map(|c| c.name.clone().unwrap_or_else(|| "_ENV".into())).collect();
        self.functions.push(function);
        match decompile(self.version, function, &Surroundings { captured, is_stripped: self.is_stripped, ..Surroundings::default() }) {
            Ok(body) => self.block(&body.block),
            Err(error) => self.failure(function, &error.to_string()),
        }
        self.functions.pop();
    }

    /// Writes the instructions of a function as comments, so that nothing is lost.
    fn failure(&mut self, function: &Function, error: &str) {
        self.failed += 1;
        self.first_error.get_or_insert_with(|| format!("line {}: {error}", function.first_line));
        self.start_line();
        let _ = write!(self.out, "-- This function could not be turned into source code: {error}");
        for (i, op) in function.code.iter().enumerate().filter(|(_, op)| **op != Op::Nothing) {
            self.start_line();
            let _ = write!(self.out, "-- {i}: {op:?}");
        }
        for (i, constant) in function.constants.iter().enumerate() {
            self.start_line();
            let _ = write!(self.out, "-- constant {i}: ");
            match constant {
                Constant::String(text) => self.string(text),
                other => {
                    let _ = write!(self.out, "{other:?}");
                }
            }
        }
        self.start_line();
        self.out.push_str("error(\"this function could not be decompiled\")");
    }

    fn start_line(&mut self) {
        if !self.out.is_empty() {
            self.out.push('\n');
        }
        self.out.extend(std::iter::repeat_n("    ", self.indent));
    }

    fn inner_block(&mut self, block: &Block) {
        self.indent += 1;
        self.block(block);
        self.indent -= 1;
        self.start_line();
    }

    fn block(&mut self, block: &Block) {
        for (i, line) in block.iter().enumerate() {
            let is_function = |s: &Statement| match s {
                Statement::LocalFunction(..) => true,
                Statement::Assign { values, .. } => matches!(values.as_slice(), [Expression::Function(_)]),
                _ => false,
            };
            // Functions have an empty line around them.
            if i > 0 && (is_function(&line.statement) || is_function(&block[i - 1].statement)) {
                self.out.push('\n');
            }
            let end_before = self.out.len();
            self.start_line();
            let start = self.out.len();
            let is_last = i + 1 == block.len();
            let must_be_last = match line.statement {
                Statement::Return(_) => true,
                Statement::Break => self.version == Version::V51,
                _ => false,
            };
            if must_be_last && !is_last {
                self.out.push_str("do ");
                self.statement(&line.statement);
                self.out.push_str(" end");
            } else {
                self.statement(&line.statement);
            }
            // Lua would take the bracket for the arguments of the statement before.
            if i > 0 && self.out[start..].starts_with('(') {
                self.out.insert(end_before, ';');
            }
        }
    }

    fn names(&mut self, names: &[Rc<str>]) {
        self.out.push_str(&names.join(", "));
    }

    fn statement(&mut self, statement: &Statement) {
        match statement {
            Statement::Local { names, values, is_closed } => {
                self.out.push_str("local ");
                self.names(names);
                if *is_closed {
                    self.out.push_str(" <close>");
                }
                if !values.is_empty() {
                    self.out.push_str(" = ");
                    self.assigned(values);
                }
            }
            Statement::LocalFunction(name, closure) => {
                let _ = write!(self.out, "local function {name}");
                self.function(closure, None);
            }
            Statement::Assign { targets, values } => {
                if let ([target], [Expression::Function(closure)]) = (targets.as_slice(), values.as_slice())
                    && self.function_name(target, closure)
                {
                    return;
                }
                self.list(targets);
                self.out.push_str(" = ");
                self.assigned(values);
            }
            Statement::Call(call) => self.expression(call),
            Statement::Return(values) => {
                self.out.push_str("return");
                if !values.is_empty() {
                    self.out.push(' ');
                    self.list(values);
                }
            }
            Statement::If { arms, other } => {
                for (i, (condition, block)) in arms.iter().enumerate() {
                    self.out.push_str(if i == 0 { "if " } else { "elseif " });
                    self.expression(condition);
                    self.out.push_str(" then");
                    self.inner_block(block);
                }
                if let Some(block) = other {
                    self.out.push_str("else");
                    self.inner_block(block);
                }
                self.out.push_str("end");
            }
            Statement::While(condition, block) => {
                self.out.push_str("while ");
                self.expression(condition);
                self.out.push_str(" do");
                self.inner_block(block);
                self.out.push_str("end");
            }
            Statement::Repeat(block, condition) => {
                self.out.push_str("repeat");
                self.inner_block(block);
                self.out.push_str("until ");
                self.expression(condition);
            }
            Statement::Count { name, range, body } => {
                let _ = write!(self.out, "for {name} = ");
                self.list(range);
                self.out.push_str(" do");
                self.inner_block(body);
                self.out.push_str("end");
            }
            Statement::Iterate { names, values, body } => {
                self.out.push_str("for ");
                self.names(names);
                self.out.push_str(" in ");
                self.assigned(values);
                self.out.push_str(" do");
                self.inner_block(body);
                self.out.push_str("end");
            }
            Statement::Do(block) => {
                self.out.push_str("do");
                self.inner_block(block);
                self.out.push_str("end");
            }
            Statement::Break => self.out.push_str("break"),
            Statement::Goto(label) => {
                let _ = write!(self.out, "goto label_{label}");
            }
            Statement::Label(label) => {
                let _ = write!(self.out, "::label_{label}::");
            }
        }
    }

    /// Writes `function a.b.c(...)` if a function is assigned to such a name.
    fn function_name(&mut self, target: &Expression, closure: &Closure) -> bool {
        fn path(target: &Expression, out: &mut Vec<Rc<str>>) -> bool {
            match target {
                Expression::Name(name) => out.push(name.clone()),
                Expression::Index(object, key) => {
                    let Expression::String(key) = &**key else { return false };
                    let Some(key) = std::str::from_utf8(key).ok().filter(|k| is_identifier(k)) else { return false };
                    if !path(object, out) {
                        return false;
                    }
                    out.push(key.into());
                }
                _ => return false,
            }
            true
        }
        let mut names = Vec::new();
        if !path(target, &mut names) {
            return false;
        }
        let last = names.pop().unwrap_or_default();
        self.out.push_str("function ");
        self.out.push_str(&names.join("."));
        let separator = (!names.is_empty()).then_some(self.out.len());
        if separator.is_some() {
            self.out.push('.');
        }
        self.out.push_str(&last);
        self.function(closure, separator);
        true
    }

    /// Writes a function from its parameters on. `separator` is the place of the point in a name such as `a.b`, which becomes a
    /// colon if the first parameter is `self`.
    fn function(&mut self, closure: &Closure, separator: Option<usize>) {
        let Some(&around) = self.functions.last() else { return };
        let function: &'a Function = &around.functions[closure.index as usize];
        self.functions.push(function);
        let result = if separator.is_some() && self.is_stripped {
            decompile(self.version, function, &Surroundings { is_field: true, ..closure.around.clone() })
        } else {
            decompile(self.version, function, &closure.around)
        };
        let (mut parameters, is_vararg) = match &result {
            Ok(Body { parameters, is_vararg, .. }) => (parameters.clone(), *is_vararg),
            Err(_) => ((1..=function.parameters).map(|i| format!("a{i}").into()).collect(), function.is_vararg),
        };
        if let Some(separator) = separator.filter(|_| parameters.first().is_some_and(|p| &**p == "self")) {
            self.out.replace_range(separator..separator + 1, ":");
            parameters.remove(0);
        }
        if is_vararg {
            parameters.push("...".into());
        }
        let _ = write!(self.out, "({})", parameters.join(", "));
        match result {
            Ok(body) if body.block.is_empty() => self.out.push(' '),
            Ok(body) => self.inner_block(&body.block),
            Err(error) => {
                self.indent += 1;
                self.failure(function, &error.to_string());
                self.indent -= 1;
                self.start_line();
            }
        }
        self.out.push_str("end");
        self.functions.pop();
    }

    /// A list whose last value gives all values which are needed, so it never needs brackets
    fn assigned(&mut self, values: &[Expression]) {
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                self.out.push_str(", ");
            }
            self.expression(value);
        }
    }

    /// A list in which a call at the end gives all of its results
    fn list(&mut self, values: &[Expression]) {
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                self.out.push_str(", ");
            }
            self.list_value(value, i + 1 == values.len());
        }
    }

    fn list_value(&mut self, value: &Expression, is_last: bool) {
        let is_single = match value {
            Expression::Call(call) => call.is_single,
            Expression::Vararg { is_single } => *is_single,
            _ => false,
        };
        self.with_brackets(value, is_last && is_single);
    }

    fn with_brackets(&mut self, value: &Expression, has_brackets: bool) {
        if has_brackets {
            self.out.push('(');
        }
        self.expression(value);
        if has_brackets {
            self.out.push(')');
        }
    }

    fn expression(&mut self, expression: &Expression) {
        match expression {
            Expression::Nil => self.out.push_str("nil"),
            Expression::Boolean(value) => self.out.push_str(if *value { "true" } else { "false" }),
            // The smallest number cannot be written with a sign.
            Expression::Integer(i64::MIN) => self.out.push_str("0x8000000000000000"),
            Expression::Integer(value) => {
                let _ = write!(self.out, "{value}");
            }
            Expression::Float(value) => self.float(*value),
            Expression::String(text) => self.string(text),
            Expression::Vararg { .. } => self.out.push_str("..."),
            Expression::Name(name) => self.out.push_str(name),
            Expression::Index(object, key) => {
                self.with_brackets(object, !is_prefix(object));
                match &**key {
                    Expression::String(key) if std::str::from_utf8(key).is_ok_and(is_identifier) => {
                        self.out.push('.');
                        self.out.push_str(&String::from_utf8_lossy(key));
                    }
                    key => {
                        self.out.push('[');
                        self.expression(key);
                        self.out.push(']');
                    }
                }
            }
            Expression::Method(object, name) => {
                self.with_brackets(object, !is_prefix(object));
                self.out.push(':');
                self.out.push_str(name);
            }
            Expression::Call(call) => self.call(call),
            Expression::Function(closure) => {
                self.out.push_str("function");
                self.function(closure, None);
            }
            Expression::Table(fields) => self.table(fields, width(expression, MAX_WIDTH).is_some()),
            Expression::Binary(operator, left, right) => {
                let own = operator_precedence(*operator);
                let is_logical = matches!(operator, Operator::And | Operator::Or);
                let is_power = *operator == Operator::Power;
                self.with_brackets(left, precedence(left) < own || (is_power && precedence(left) <= own));
                let _ = write!(self.out, " {} ", symbol(*operator));
                // `a - (b - c)` needs brackets, but `a and (b and c)` is the same without them. A sign can follow after any operator.
                let is_unary = precedence(right) == UNARY;
                self.with_brackets(
                    right,
                    !is_unary && if is_logical || is_power { precedence(right) < own } else { precedence(right) <= own },
                );
            }
            Expression::Unary(operator, value) => {
                self.out.push_str(match operator {
                    UnaryOperator::Not => "not ",
                    UnaryOperator::Minus => "-",
                    UnaryOperator::Length => "#",
                    UnaryOperator::BitNot => "~",
                });
                let is_minus = |e: &Expression| match e {
                    Expression::Unary(operator, _) => *operator == UnaryOperator::Minus,
                    other => precedence(other) == UNARY,
                };
                // Two signs would begin a comment.
                self.with_brackets(value, precedence(value) < UNARY || (*operator == UnaryOperator::Minus && is_minus(value)));
            }
            Expression::Concat(values) => {
                let own = operator_precedence(Operator::Concat);
                for (i, value) in values.iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(" .. ");
                    }
                    let is_last = i + 1 == values.len();
                    self.with_brackets(value, if is_last { precedence(value) < own } else { precedence(value) <= own });
                }
            }
            Expression::Several(value, _) => self.expression(value),
            Expression::Following(_) => self.out.push_str("nil"),
        }
    }

    fn call(&mut self, call: &Call) {
        let object = &call.function;
        self.with_brackets(object, !is_prefix(object));
        self.out.push('(');
        self.list(&call.arguments);
        self.out.push(')');
    }

    fn table(&mut self, fields: &[Field], is_short: bool) {
        if fields.is_empty() {
            self.out.push_str("{}");
            return;
        }
        self.out.push('{');
        self.indent += 1;
        for (i, field) in fields.iter().enumerate() {
            if is_short {
                self.out.push(' ');
            } else {
                self.start_line();
            }
            let is_last = i + 1 == fields.len();
            match field {
                Field::Item(value) => self.list_value(value, is_last),
                Field::Named(key, value) => {
                    match key {
                        Expression::String(key) if std::str::from_utf8(key).is_ok_and(is_identifier) => {
                            self.out.push_str(&String::from_utf8_lossy(key));
                        }
                        key => {
                            self.out.push('[');
                            self.expression(key);
                            self.out.push(']');
                        }
                    }
                    self.out.push_str(" = ");
                    self.expression(value);
                }
                Field::Reserved => self.out.push_str("nil"),
            }
            if !is_last || !is_short {
                self.out.push(',');
            }
        }
        self.indent -= 1;
        if is_short {
            self.out.push(' ');
        } else {
            self.start_line();
        }
        self.out.push('}');
    }

    fn float(&mut self, value: f64) {
        let has_integers = self.version >= Version::V53;
        if value.is_nan() {
            self.out.push_str("(0 / 0)");
        } else if value.is_infinite() {
            self.out.push_str(if value > 0.0 { "1e999" } else { "-1e999" });
        } else if !has_integers && value.fract() == 0.0 && value.abs() < 1e15 {
            let _ = write!(self.out, "{value:.0}");
        } else {
            let _ = write!(self.out, "{value:?}");
        }
    }

    /// Texts are written as they are. Bytes which are not valid text, and characters which cannot be seen, are written as numbers.
    fn string(&mut self, text: &[u8]) {
        self.out.push('"');
        for chunk in text.utf8_chunks() {
            for c in chunk.valid().chars() {
                match c {
                    '"' => self.out.push_str("\\\""),
                    '\\' => self.out.push_str("\\\\"),
                    '\n' => self.out.push_str("\\n"),
                    '\r' => self.out.push_str("\\r"),
                    '\t' => self.out.push_str("\\t"),
                    // All of these have one byte, except for the second group and marks which change the direction of text.
                    '\0'..='\x1F' | '\x7F' => {
                        let _ = write!(self.out, "\\{:03}", u32::from(c));
                    }
                    '\u{80}'..='\u{9F}' | '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' => {
                        for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                            let _ = write!(self.out, "\\{byte:03}");
                        }
                    }
                    c => self.out.push(c),
                }
            }
            for byte in chunk.invalid() {
                let _ = write!(self.out, "\\{byte:03}");
            }
        }
        self.out.push('"');
    }
}
