//! Finds the variables of a function and their registers.

use std::collections::HashSet;
use std::rc::Rc;

use ripper_io::{Result, bail};

use crate::ast::Expression;
use crate::chunk::{Constant, Function};
use crate::decompile::Surroundings;
use crate::op::{Op, Operand, Operator, Version};
use crate::print::is_identifier;

/// A variable, and the instructions in which it has its register
#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub name: Rc<str>,
    pub register: u8,
    pub start: u32,
    pub end: u32,
    /// Whether the file does not have the variable, but its register is used like one
    pub is_guess: bool,
}

/// Reads the variables from the information for debuggers. It only has them in their order. Each one uses the first register
/// which no other variable has at this time.
pub fn read(function: &Function) -> Result<Vec<Local>> {
    let mut result: Vec<Local> = Vec::with_capacity(function.variables.len());
    let mut active: Vec<usize> = Vec::new();
    for (i, variable) in function.variables.iter().enumerate() {
        // The scopes of variables are nested. A variable at the end of a block can have an empty scope, which begins and ends
        // where the block does.
        let is_empty = variable.start == variable.end;
        while let Some(&last) = active.last()
            && result[last].end < variable.start + u32::from(!is_empty)
        {
            active.pop();
        }
        let Ok(register) = u8::try_from(active.len()) else { bail!("the function has too many variables") };
        if result.last().is_some_and(|l| l.start > variable.start) || variable.end < variable.start {
            bail!("the variables are not in their order");
        }
        active.push(i);
        // Names in brackets are hidden variables of loops. Others can be changed by programs which protect the code.
        let is_valid = is_identifier(&variable.name) || variable.name.starts_with('(');
        let name = if is_valid { variable.name.clone() } else { format!("local_{i}").into() };
        result.push(Local { name, register, start: variable.start, end: variable.end, is_guess: false });
    }
    Ok(result)
}

/// The variables of a function without names which are certain: the parameters and the variables of loops. The others are found
/// while the statements are read.
pub fn guess(version: Version, function: &Function, around: &Surroundings) -> Vec<Local> {
    let mut names = Names::new(function, around);
    let mut result = Vec::new();
    let end = function.code.len() as u32;
    let local = |name, register, start, end| Local { name, register, start, end, is_guess: false };
    for register in 0..function.parameters {
        let is_self = register == 0 && around.is_field && uses_as_object(function);
        let name = if is_self { "self".into() } else { names.numbered("a", u32::from(register) + 1) };
        names.taken.insert(name.clone());
        result.push(local(name, register, 0, end));
    }
    // The ends of the loops around the current instruction, with the names of their variables
    let mut loops: Vec<(u32, Vec<Rc<str>>)> = Vec::new();
    for (pc, op) in (0..).zip(&function.code) {
        let (base, target, hidden, exit) = match *op {
            Op::ForPrepare { base, target } => (base, target, 3, target + 1),
            Op::IteratePrepare { base, target } => (base, target, if version == Version::V54 { 4 } else { 3 }, target + 2),
            _ => continue,
        };
        loops.retain(|(end, _)| *end > pc);
        for i in 0..hidden {
            result.push(local("(for state)".into(), base.saturating_add(i), pc, exit));
        }
        let choose = |name: &str, others: &[Rc<str>]| {
            let is_free = |n: &str| !names.taken.contains(n) && !others.iter().chain(loops.iter().flat_map(|l| &l.1)).any(|o| &**o == n);
            if is_free(name) {
                name.into()
            } else {
                (2..).map(|i| format!("{name}{i}")).find(|n| is_free(n)).expect("there are enough numbers").into()
            }
        };
        let mut new: Vec<Rc<str>> = Vec::new();
        let count = match function.code.get(target as usize) {
            Some(Op::IterateCall { count, .. }) => *count,
            _ => 1,
        };
        let is_numeric = matches!(op, Op::ForPrepare { .. });
        for i in 0..count {
            let name = match (is_numeric, i) {
                (true, _) => ["i", "j"][loops.len().min(1)],
                (false, 0) => "k",
                (false, _) => "v",
            };
            new.push(choose(name, &new));
            result.push(local(new[usize::from(i)].clone(), base.saturating_add(hidden).saturating_add(i), pc + 1, target));
        }
        loops.push((exit, new));
    }
    result.sort_by_key(|l| (l.start, l.register));
    result
}

/// Whether the function takes fields from its first parameter
fn uses_as_object(function: &Function) -> bool {
    let is_text =
        |key: &Operand| matches!(key, Operand::Constant(i) if matches!(function.constants.get(*i as usize), Some(Constant::String(_))));
    function.code.iter().any(|op| match op {
        Op::Method { object: 0, .. } => true,
        Op::GetTable { table: 0, key, .. } | Op::SetTable { table: 0, key, .. } => is_text(key),
        _ => false,
    })
}

/// Creates names for variables, which are different from all others in the function
pub struct Names {
    taken: HashSet<Rc<str>>,
}

impl Names {
    pub fn new(function: &Function, around: &Surroundings) -> Self {
        let mut taken: HashSet<Rc<str>> = around.names.iter().chain(&around.captured).cloned().collect();
        add_globals(function, &mut taken);
        Self { taken }
    }

    fn numbered(&self, name: &str, number: u32) -> Rc<str> {
        let mut number = number;
        loop {
            let result = format!("{name}{number}");
            if !self.taken.contains(result.as_str()) {
                return result.into();
            }
            number += 1;
        }
    }

    /// A new name for a variable with a value
    pub fn create(&mut self, value: Option<&Expression>) -> Rc<str> {
        let name = value.and_then(name_of).unwrap_or_else(|| "value".to_owned());
        // Parameters and variables of loops have short names with numbers.
        let is_short = name.len() < 3;
        let mut result: Rc<str> = if is_short { format!("{name}_1").into() } else { name.as_str().into() };
        let mut number = 2;
        while self.taken.contains(&result) {
            result = format!("{name}_{number}").into();
            number += 1;
        }
        self.taken.insert(result.clone());
        result
    }
}

/// The names of global variables which a function or the functions in it use. New variables must not hide them.
fn add_globals(function: &Function, names: &mut HashSet<Rc<str>>) {
    for op in &function.code {
        let (Op::GetGlobal { name: index, .. }
        | Op::SetGlobal { name: index, .. }
        | Op::GetUpTable { key: Operand::Constant(index), .. }
        | Op::SetUpTable { key: Operand::Constant(index), .. }) = op
        else {
            continue;
        };
        if let Some(Constant::String(text)) = function.constants.get(*index as usize) {
            names.insert(String::from_utf8_lossy(text).into());
        }
    }
    function.functions.iter().for_each(|f| add_globals(f, names));
}

/// A name which says what a value is: `GetPlayer()` is a `player`, and `self.items` are `items`.
fn name_of(value: &Expression) -> Option<String> {
    let text = |key: &Expression| match key {
        Expression::String(text) => String::from_utf8(text.to_vec()).ok(),
        _ => None,
    };
    let name = match value {
        Expression::Name(name) => name.to_string(),
        Expression::Index(_, key) => text(key)?,
        Expression::Method(_, name) => name.to_string(),
        Expression::Several(value, _) => return name_of(value),
        Expression::Call(call) => {
            let name = name_of(&call.function)?;
            let first = call.arguments.first().and_then(text);
            match (name.as_str(), first) {
                // Modules have the name of their file.
                ("require" | "import", Some(path)) => path.rsplit(['.', '/']).next()?.to_owned(),
                _ => {
                    let rest = ["Get", "get", "Create", "create", "Find", "find", "New", "new"].iter().find_map(|p| name.strip_prefix(p));
                    let rest = rest.map(|r| r.trim_start_matches('_')).filter(|r| r.starts_with(|c: char| c.is_ascii_uppercase()));
                    rest.map_or_else(|| "result".to_owned(), str::to_owned)
                }
            }
        }
        Expression::Function(_) => "func".to_owned(),
        Expression::Table(_) => "list".to_owned(),
        Expression::String(_) | Expression::Concat(_) => "text".to_owned(),
        Expression::Integer(_) | Expression::Float(_) => "number".to_owned(),
        Expression::Boolean(_) => "flag".to_owned(),
        Expression::Binary(Operator::And | Operator::Or, left, right) => return name_of(left).or_else(|| name_of(right)),
        _ => return None,
    };
    let is_module = matches!(value, Expression::Call(call) if matches!(&call.function, Expression::Name(n) if &**n == "require"));
    let mut name = name;
    if !is_module && !name.chars().all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()) {
        name = name[..1].to_lowercase() + &name[1..];
    }
    is_identifier(&name).then_some(name)
}
