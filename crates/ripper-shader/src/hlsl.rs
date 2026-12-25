//! Writes programs as HLSL.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::ir::*;

const PRIMARY: u8 = 14;
const UNARY: u8 = 12;
const SELECT: u8 = 1;

/// The text of a number. It is read back as the same number.
pub fn float_text(value: f32) -> String {
    if !value.is_finite() {
        return format!("asfloat(0x{:08X})", value.to_bits());
    }
    let size = value.abs();
    if size != 0.0 && !(1e-5..1e9).contains(&size) { format!("{value:e}") } else { format!("{value:?}") }
}

fn number_text(bits: u32, base: Base) -> String {
    match base {
        Base::Float => float_text(f32::from_bits(bits)),
        Base::Int => (bits as i32).to_string(),
        Base::UInt if bits > 0xFFFF => format!("0x{bits:08X}u"),
        Base::UInt => format!("{bits}u"),
        Base::Bool => (bits != 0).to_string(),
    }
}

pub fn base_name(base: Base) -> &'static str {
    match base {
        Base::Float => "float",
        Base::Int => "int",
        Base::UInt => "uint",
        Base::Bool => "bool",
    }
}

fn components_text(components: &[u8]) -> String {
    components.iter().map(|&c| ['x', 'y', 'z', 'w'][c as usize & 3]).collect()
}

/// Whether an expression is the same number in all components, so that one of them is enough next to a vector
fn single(value: &Expr) -> Option<Expr> {
    match &value.kind {
        Kind::Number(bits) if bits.len() > 1 && bits.iter().all(|b| *b == bits[0]) => Some(value.component(0)),
        Kind::Swizzle(inner, _) if inner.size() == 1 => Some((**inner).clone()),
        Kind::Swizzle(inner, c) if c.len() > 1 && c.iter().all(|x| *x == c[0]) => Some(inner.component(c[0])),
        _ => None,
    }
}

pub struct Writer<'a> {
    function: &'a Function,
    /// What stands before the names of inputs and outputs
    input: &'a str,
    output: &'a str,
    /// What is written for `return`
    result: String,
    text: String,
    level: usize,
}

impl Writer<'_> {
    pub fn type_name(&self, ty: &Type) -> String {
        type_name(self.function, ty)
    }

    fn name(&self, id: VarId) -> String {
        let variable = &self.function.variables[id];
        match variable.storage {
            Storage::Input => format!("{}{}", self.input, variable.name),
            Storage::Output => format!("{}{}", self.output, variable.name),
            _ => variable.name.clone(),
        }
    }

    pub fn expr(&self, value: &Expr) -> String {
        self.with_level(value, 0)
    }

    fn list(&self, values: &[Expr], allows_single: bool) -> String {
        let has_vector = allows_single && values.iter().any(|v| v.size() > 1 && single(v).is_none());
        let texts: Vec<String> = values
            .iter()
            .map(|v| match single(v) {
                Some(one) if has_vector => self.expr(&one),
                _ => self.expr(v),
            })
            .collect();
        texts.join(", ")
    }

    /// The text in parentheses if the expression binds less than it has to
    fn with_level(&self, value: &Expr, level: u8) -> String {
        let (text, own) = self.expr_and_level(value);
        if own < level { format!("({text})") } else { text }
    }

    fn expr_and_level(&self, value: &Expr) -> (String, u8) {
        let text = match &value.kind {
            Kind::Number(bits) if bits.len() == 1 => {
                let text = number_text(bits[0], value.base());
                let level = if text.starts_with('-') { UNARY } else { PRIMARY };
                return (text, level);
            }
            Kind::Number(bits) => {
                let parts: Vec<String> = bits.iter().map(|&b| number_text(b, value.base())).collect();
                format!("{}({})", self.type_name(&value.ty), parts.join(", "))
            }
            Kind::Var(id) => self.name(*id),
            Kind::Field(object, field) => {
                let name = match object.ty {
                    Type::Struct(id) => self.function.structures[id].fields[*field].0.as_str(),
                    _ => "unknown",
                };
                format!("{}.{name}", self.with_level(object, PRIMARY))
            }
            Kind::Index(object, index) => self.index(object, index, None),
            Kind::Swizzle(object, components) => match &object.kind {
                Kind::Index(matrix, index) if matches!(matrix.ty, Type::Matrix { .. }) => self.index(matrix, index, Some(components)),
                _ => format!("{}.{}", self.with_level(object, PRIMARY), components_text(components)),
            },
            Kind::Unary(op, value) => {
                let text = self.with_level(value, UNARY);
                let sign = match op {
                    Unary::Negate => "-",
                    Unary::Not => "!",
                    Unary::Invert => "~",
                };
                // Two signs together would be another operator.
                let text = if text.starts_with('-') { format!("({text})") } else { text };
                return (format!("{sign}{text}"), UNARY);
            }
            Kind::Binary(op, left, right) => {
                let (sign, level) = op.text();
                let (one_left, one_right) = (single(left), single(right));
                let left = match &one_left {
                    Some(one) if one_right.is_none() => one,
                    _ => left,
                };
                let right = match &one_right {
                    Some(one) if one_left.is_none() => one,
                    _ => right,
                };
                // Bit operations next to others are hard to read without parentheses.
                let is_bits = (4..=6).contains(&level) || level == 9;
                let inner = if is_bits { UNARY } else { level };
                // The order matters for floating point numbers, so that only the left side needs none.
                let text = format!("{} {sign} {}", self.with_level(left, inner), self.with_level(right, inner.max(level + 1)));
                return (text, level);
            }
            Kind::Select(condition, yes, no) => {
                let condition = self.with_level(condition, 4);
                let (one_yes, one_no) = (single(yes), single(no));
                let yes = one_yes.as_ref().filter(|_| one_no.is_none()).unwrap_or(yes);
                let no = one_no.as_ref().filter(|_| one_yes.is_none()).unwrap_or(no);
                return (format!("{condition} ? {} : {}", self.with_level(yes, 2), self.with_level(no, 2)), SELECT);
            }
            Kind::Convert(inner) if matches!(value.ty, Type::Matrix { .. }) => {
                return (format!("({}){}", self.type_name(&value.ty), self.with_level(inner, UNARY)), UNARY);
            }
            Kind::Convert(inner) => format!("{}({})", self.type_name(&value.ty), self.expr(inner)),
            Kind::Bits(inner) => {
                let name = match value.base() {
                    Base::Float => "asfloat",
                    Base::Int => "asint",
                    _ => "asuint",
                };
                format!("{name}({})", self.expr(inner))
            }
            Kind::Construct(parts) => {
                let mut texts = Vec::new();
                for part in parts {
                    match (&part.kind, single(part)) {
                        (Kind::Number(bits), _) => texts.extend(bits.iter().map(|&b| number_text(b, part.base()))),
                        (_, Some(one)) if one.weight() == 0 => texts.extend((0..part.size()).map(|_| self.expr(&one))),
                        _ => texts.push(self.expr(part)),
                    }
                }
                format!("{}({})", self.type_name(&value.ty), texts.join(", "))
            }
            Kind::Call(name, arguments) => format!("{name}({})", self.list(arguments, is_componentwise(name))),
            // This is a function which `size_functions` writes.
            Kind::Method(object, "size", arguments) => format!("textureSize({}, {})", self.expr(object), self.list(arguments, false)),
            Kind::Method(object, name, arguments) => {
                format!("{}.{name}({})", self.with_level(object, PRIMARY), self.list(arguments, false))
            }
        };
        (text, PRIMARY)
    }

    fn index(&self, object: &Expr, index: &Expr, components: Option<&[u8]>) -> String {
        let Type::Matrix { rows, .. } = object.ty else {
            return format!("{}[{}]", self.with_level(object, PRIMARY), self.expr(index));
        };
        let object = self.with_level(object, PRIMARY);
        let all: Vec<u8> = (0..rows).collect();
        if let Kind::Number(bits) = &index.kind {
            let parts: String = components.unwrap_or(&all).iter().map(|row| format!("_m{row}{}", bits[0])).collect();
            return format!("{object}.{parts}");
        }
        let suffix = components.map(|c| format!(".{}", components_text(c))).unwrap_or_default();
        format!("transpose({object})[{}]{suffix}", self.expr(index))
    }

    fn line(&mut self, text: &str) {
        self.text.extend(std::iter::repeat_n('\t', self.level));
        self.text.push_str(text);
        self.text.push('\n');
    }

    fn block(&mut self, body: &[Stmt], places: &Places) {
        self.line("{");
        self.level += 1;
        self.statements(body, places);
        self.level -= 1;
        self.line("}");
    }

    fn statements(&mut self, body: &[Stmt], places: &Places) {
        for statement in body {
            let key = statement as *const Stmt as usize;
            let mut declared = None;
            for &id in places.before.get(&key).into_iter().flatten() {
                if matches!(statement, Stmt::Assign(target, _) if target.kind == Kind::Var(id)) {
                    declared = Some(id);
                } else {
                    let text = declaration(self.function, id);
                    self.line(&format!("{text};"));
                }
            }
            match statement {
                Stmt::Assign(target, value) => {
                    let value_text = match single(value) {
                        Some(one) if one.base() == target.base() => self.expr(&one),
                        _ => self.expr(value),
                    };
                    let name = match declared {
                        Some(id) => declaration(self.function, id),
                        None => self.expr(target),
                    };
                    // `x = x + 1` is `x += 1`.
                    if declared.is_none()
                        && let Kind::Binary(op, left, right) = &value.kind
                        && left.as_ref() == target
                        && op.text().1 >= 9
                    {
                        let right = single(right).unwrap_or_else(|| (**right).clone());
                        let text = self.expr(&right);
                        self.line(&format!("{name} {}= {text};", op.text().0));
                    } else {
                        self.line(&format!("{name} = {value_text};"));
                    }
                }
                Stmt::Do(Expr { kind: Kind::Call("return", values), .. }) => {
                    let text = self.expr(&single(&values[0]).filter(|v| v.weight() == 0).unwrap_or_else(|| values[0].clone()));
                    self.line(&format!("return {text};"));
                }
                Stmt::Do(value) => {
                    let text = self.expr(value);
                    self.line(&format!("{text};"));
                }
                Stmt::If(condition, yes, no) => {
                    let text = self.expr(condition);
                    self.line(&format!("if ({text})"));
                    self.block(yes, places);
                    let mut rest = no;
                    // A chain of conditions stays on one level.
                    while let [inner @ Stmt::If(condition, yes, no)] = &rest[..]
                        && !places.before.contains_key(&(inner as *const Stmt as usize))
                    {
                        let text = self.expr(condition);
                        self.line(&format!("else if ({text})"));
                        self.block(yes, places);
                        rest = no;
                    }
                    if !rest.is_empty() {
                        self.line("else");
                        self.block(rest, places);
                    }
                }
                Stmt::Loop(body) => self.write_loop(body, places),
                Stmt::Switch(value, cases) => {
                    let text = self.expr(value);
                    self.line(&format!("switch ({text})"));
                    self.line("{");
                    self.level += 1;
                    for (numbers, body) in cases {
                        for number in numbers {
                            let text = number.map_or_else(|| "default:".to_owned(), |n| format!("case {}:", n as i32));
                            self.line(&text);
                        }
                        self.level += 1;
                        self.statements(body, places);
                        self.level -= 1;
                    }
                    self.level -= 1;
                    self.line("}");
                }
                Stmt::Break => self.line("break;"),
                Stmt::Continue => self.line("continue;"),
                Stmt::Discard => self.line("discard;"),
                Stmt::Return => {
                    let text = self.result.clone();
                    self.line(&text);
                }
            }
        }
    }

    /// A loop which starts with a condition is a `while` loop.
    fn write_loop(&mut self, body: &[Stmt], places: &Places) {
        if let [first @ Stmt::If(condition, yes, no), rest @ ..] = body
            && yes[..] == [Stmt::Break]
            && no.is_empty()
            && !places.before.contains_key(&(first as *const Stmt as usize))
        {
            let condition = crate::simplify::negated(condition.clone());
            let text = self.expr(&condition);
            self.line(&format!("while ({text})"));
            self.block(rest, places);
        } else {
            self.line("while (true)");
            self.block(body, places);
        }
    }
}

pub fn type_name(function: &Function, ty: &Type) -> String {
    match ty {
        Type::Vector(base, 1) => base_name(*base).to_owned(),
        Type::Vector(base, size) => format!("{}{size}", base_name(*base)),
        Type::Matrix { rows, columns } => format!("float{rows}x{columns}"),
        Type::Array(element, _) => type_name(function, element),
        Type::Struct(id) => function.structures[*id].name.clone(),
        Type::Sampler(compares) => if *compares { "SamplerComparisonState" } else { "SamplerState" }.to_owned(),
        Type::Buffer(element, is_writable) => {
            let kind = if *is_writable { "RWStructuredBuffer" } else { "StructuredBuffer" };
            format!("{kind}<{}>", type_name(function, element))
        }
        Type::Texture(texture) => {
            let shape = match texture.shape {
                Shape::Line => "Texture1D",
                Shape::Plane => "Texture2D",
                Shape::Volume => "Texture3D",
                Shape::Cube => "TextureCube",
                Shape::Buffer => "Buffer",
            };
            let start = if texture.is_writable { "RW" } else { "" };
            let samples = if texture.is_multisampled { "MS" } else { "" };
            let array = if texture.is_array { "Array" } else { "" };
            // Textures give four floating point numbers if nothing else is said.
            let is_plain =
                texture.base == Base::Float && !texture.is_multisampled && !texture.is_writable && texture.shape != Shape::Buffer;
            let element = if is_plain { String::new() } else { format!("<{}4>", base_name(texture.base)) };
            format!("{start}{shape}{samples}{array}{element}")
        }
    }
}

fn lengths(ty: &Type) -> String {
    match ty {
        Type::Array(element, count) => format!("[{count}]{}", lengths(element)),
        _ => String::new(),
    }
}

/// The type and the name of a variable
pub fn declaration(function: &Function, id: VarId) -> String {
    let variable = &function.variables[id];
    let space = if variable.modifiers.is_empty() { "" } else { " " };
    format!("{}{space}{} {}{}", variable.modifiers, type_name(function, &variable.ty), variable.name, lengths(&variable.ty))
}

/// Before which statements the local variables are declared
#[derive(Default)]
struct Places {
    before: HashMap<usize, Vec<VarId>>,
}

/// The blocks around a statement, each with the statement in it
type Path = Vec<(usize, bool)>;

fn find_places(function: &Function) -> Places {
    // For each variable, the first statement of the smallest block with all its uses
    fn visit(body: &[Stmt], path: &mut Path, function: &Function, found: &mut HashMap<VarId, Path>, order: &mut Vec<VarId>) {
        for statement in body {
            path.push((statement as *const Stmt as usize, matches!(statement, Stmt::Loop(_))));
            statement.for_each_expr(&mut |e| {
                visit_vars(e, &mut |id| {
                    if function.variables[id].storage != Storage::Local || !function.variables[id].table.is_empty() {
                        return;
                    }
                    match found.get_mut(&id) {
                        None => {
                            order.push(id);
                            found.insert(id, path.clone());
                        }
                        Some(known) => {
                            // The two places are in the same block up to the first statement which is different.
                            let same = known.iter().zip(path.iter()).take_while(|(a, b)| a == b).count();
                            known.truncate(same + 1);
                        }
                    }
                });
            });
            match statement {
                // The branches are different blocks, although they belong to one statement.
                Stmt::If(_, yes, no) => {
                    for (index, block) in [yes, no].into_iter().enumerate() {
                        path.push((statement as *const Stmt as usize + 1 + index, false));
                        visit(block, path, function, found, order);
                        path.pop();
                    }
                }
                Stmt::Loop(body) => visit(body, path, function, found, order),
                Stmt::Switch(_, cases) => {
                    for (index, (_, block)) in cases.iter().enumerate() {
                        path.push((statement as *const Stmt as usize + 1 + index, false));
                        visit(block, path, function, found, order);
                        path.pop();
                    }
                }
                _ => {}
            }
            path.pop();
        }
    }
    let (mut found, mut order) = (HashMap::new(), Vec::new());
    visit(&function.body, &mut Vec::new(), function, &mut found, &mut order);
    let mut statements = HashMap::new();
    for_each_statement(&function.body, &mut |s| {
        statements.insert(s as *const Stmt as usize, s);
    });
    let mut result = Places::default();
    for id in order {
        let path = &found[&id];
        // The last entry can be a branch, which is no statement.
        let mut end = path.len();
        while !statements.contains_key(&path[end - 1].0) {
            end -= 1;
        }
        let is_first_write = |key: usize| matches!(statements[&key], Stmt::Assign(target, _) if target.kind == Kind::Var(id));
        if !is_first_write(path[end - 1].0) {
            // The value may come from the round before, so that it has to be outside of the loop.
            if let Some(outer) = path[..end - 1].iter().position(|p| p.1) {
                end = outer + 1;
            }
        }
        result.before.entry(path[end - 1].0).or_default().push(id);
    }
    result
}

/// Calls a function with all variables in an expression.
pub fn visit_vars(value: &Expr, action: &mut impl FnMut(VarId)) {
    if let Kind::Var(id) = value.kind {
        action(id);
    }
    value.for_each(&mut |part| visit_vars(part, action));
}

/// The names of the values which are the same for all programs of a pass
#[derive(Default)]
struct Globals {
    text: String,
    names: HashSet<String>,
}

/// Adds the declarations of one of the programs to those of the others.
fn write_globals(functions: &[&Function]) -> String {
    let mut result = Globals::default();
    let mut structures: Vec<String> = Vec::new();
    for function in functions {
        let used = used_globals(function);
        for structure in &function.structures {
            if structures.contains(&structure.name) {
                continue;
            }
            structures.push(structure.name.clone());
            let _ = writeln!(result.text, "struct {}\n{{", structure.name);
            for (name, ty) in &structure.fields {
                let _ = writeln!(result.text, "\t{} {name}{};", type_name(function, ty), lengths(ty));
            }
            result.text.push_str("};\n\n");
        }
        // Tables of constants
        for (id, variable) in function.variables.iter().enumerate() {
            if variable.table.is_empty() || !used.contains(&id) || !result.names.insert(variable.name.clone()) {
                continue;
            }
            let writer = Writer { function, input: "", output: "", result: String::new(), text: String::new(), level: 0 };
            let _ = writeln!(result.text, "static const {} =\n{{", declaration(function, id));
            for element in &variable.table {
                let _ = writeln!(result.text, "\t{},", writer.expr(element));
            }
            result.text.push_str("};\n\n");
        }
    }
    // Constant buffers with the same name are one buffer.
    let mut groups: Vec<(String, Vec<(i32, String, String)>)> = Vec::new();
    for function in functions {
        let used = used_globals(function);
        for group in &function.groups {
            let position = groups.iter().position(|g| g.0 == group.name).unwrap_or_else(|| {
                groups.push((group.name.clone(), Vec::new()));
                groups.len() - 1
            });
            for &(offset, id) in &group.members {
                let name = &function.variables[id].name;
                let members = &mut groups[position].1;
                if used.contains(&id) && !members.iter().any(|m| m.1 == *name) {
                    members.push((offset, name.clone(), declaration(function, id)));
                }
            }
        }
    }
    for (name, mut members) in groups {
        if members.is_empty() {
            continue;
        }
        members.sort_by_key(|m| m.0);
        let is_buffer = !name.is_empty();
        if is_buffer {
            let _ = writeln!(result.text, "cbuffer {name}\n{{");
        }
        for (_, name, declaration) in members {
            result.names.insert(name);
            let _ = writeln!(result.text, "{}{declaration};", if is_buffer { "\t" } else { "" });
        }
        result.text.push_str(if is_buffer { "};\n\n" } else { "\n" });
    }
    // Textures, samplers and buffers
    let mut has_others = false;
    for function in functions {
        let used = used_globals(function);
        for (id, variable) in function.variables.iter().enumerate() {
            let is_object = matches!(variable.ty, Type::Texture(_) | Type::Sampler(_) | Type::Buffer(..));
            if is_object && used.contains(&id) && result.names.insert(variable.name.clone()) {
                let _ = writeln!(result.text, "{};", declaration(function, id));
                has_others = true;
            }
        }
    }
    if has_others {
        result.text.push('\n');
    }
    result.text
}

fn used_globals(function: &Function) -> HashSet<VarId> {
    let mut used = HashSet::new();
    for_each_statement(&function.body, &mut |statement| {
        statement.for_each_expr(&mut |e| {
            visit_vars(e, &mut |id| {
                used.insert(id);
            })
        });
    });
    used
}

/// The inputs or outputs of a program as a structure
fn write_structure(name: &str, functions: &[(&Function, Storage)], text: &mut String) {
    let _ = writeln!(text, "struct {name}\n{{");
    let mut known: Vec<&str> = Vec::new();
    for &(function, storage) in functions {
        for (id, variable) in function.variables.iter().enumerate() {
            if variable.storage == storage && !is_parameter(variable, storage) && !known.contains(&variable.semantic.as_str()) {
                known.push(&variable.semantic);
                let _ = writeln!(text, "\t{} : {};", declaration(function, id), variable.semantic);
            }
        }
    }
    text.push_str("};\n\n");
}

/// Values which only the graphics system gives to a fragment program are parameters of the function.
fn is_parameter(variable: &Variable, storage: Storage) -> bool {
    storage == Storage::Input
        && matches!(variable.semantic.as_str(), "SV_IsFrontFace" | "SV_PrimitiveID" | "SV_SampleIndex" | "SV_Coverage")
}

/// Writes a function with the statements of a program.
fn write_function(function: &Function, header: &str, input: &str, output: &str, result: &str, start: &[String]) -> String {
    let mut writer = Writer { function, input, output, result: result.to_owned(), text: String::new(), level: 1 };
    let places = find_places(function);
    start.iter().for_each(|line| writer.line(line));
    writer.statements(&function.body, &places);
    if !result.is_empty() && !matches!(function.body.last(), Some(Stmt::Return)) && !ends_always(&function.body) {
        writer.line(result);
    }
    let attributes: String = function.attributes.iter().map(|a| format!("{a}\n")).collect();
    format!("{attributes}{header}\n{{\n{}}}\n", writer.text)
}

/// The text of a pass with a vertex and a fragment program
pub fn write_pass(vertex: &Function, fragment: &mut Function) -> String {
    link(vertex, fragment);
    let fragment = &*fragment;
    let mut text = String::new();
    write_structure("appdata", &[(vertex, Storage::Input)], &mut text);
    write_structure("v2f", &[(vertex, Storage::Output), (fragment, Storage::Input)], &mut text);
    let targets: Vec<VarId> = (0..fragment.variables.len()).filter(|&v| fragment.variables[v].storage == Storage::Output).collect();
    if targets.len() > 1 {
        write_structure("fout", &[(fragment, Storage::Output)], &mut text);
    }
    text.push_str(&write_globals(&[vertex, fragment]));
    text.push_str(&size_functions(&[vertex, fragment]));
    let zero = ["v2f o = (v2f)0;".to_owned()];
    text.push_str(&write_function(vertex, "v2f vert(appdata v)", "v.", "o.", "return o;", &zero));
    text.push('\n');
    let mut parameters = "v2f i".to_owned();
    for (id, variable) in fragment.variables.iter().enumerate() {
        if variable.storage == Storage::Input && is_parameter(variable, Storage::Input) {
            let _ = write!(parameters, ", {} : {}", declaration(fragment, id), variable.semantic);
        }
    }
    text.push_str(&match targets[..] {
        [] => write_function(fragment, &format!("void frag({parameters})"), "i.", "", "", &[]),
        [target] => {
            let semantic = &fragment.variables[target].semantic;
            let semantic = if semantic == "SV_Target0" { "SV_Target" } else { semantic };
            let header = format!("{} frag({parameters}) : {semantic}", type_name(fragment, &fragment.variables[target].ty));
            write_single_output(fragment, &header, target)
        }
        _ => {
            let header = format!("fout frag({parameters})");
            write_function(fragment, &header, "i.", "o.", "return o;", &["fout o = (fout)0;".to_owned()])
        }
    });
    // Parameters are written without the name of the structure.
    for variable in fragment.variables.iter().filter(|v| v.storage == Storage::Input && is_parameter(v, Storage::Input)) {
        text = text.replace(&format!("i.{}", variable.name), &variable.name);
    }
    text
}

/// HLSL gives the size of a texture only in variables, so there is a function for each kind of texture whose size is used.
fn size_functions(functions: &[&Function]) -> String {
    fn find(value: &Expr, kinds: &mut Vec<TextureType>) {
        if let Kind::Method(object, "size", _) = &value.kind
            && let Type::Texture(kind) = object.ty
            && !kinds.contains(&kind)
        {
            kinds.push(kind);
        }
        value.for_each(&mut |part| find(part, kinds));
    }
    let mut kinds = Vec::new();
    for function in functions {
        for_each_statement(&function.body, &mut |s| s.for_each_expr(&mut |e| find(e, &mut kinds)));
    }
    let mut text = String::new();
    for kind in kinds {
        let has_levels = !kind.is_multisampled && !kind.is_writable && kind.shape != Shape::Buffer;
        let sizes = match kind.shape {
            Shape::Line | Shape::Buffer => "size.x",
            Shape::Plane | Shape::Cube => "size.x, size.y",
            Shape::Volume => "size.x, size.y, size.z",
        };
        let elements = match kind.shape {
            _ if !kind.is_array => "",
            Shape::Line => ", size.y",
            _ => ", size.z",
        };
        let (first, last) = if has_levels { ("level, ", ", size.w") } else { ("", if kind.is_multisampled { ", size.w" } else { "" }) };
        let name = type_name(functions[0], &Type::Texture(kind));
        let _ = write!(
            text,
            "uint4 textureSize({name} tex, uint level)\n{{\n\tuint4 size = 0;\n\ttex.GetDimensions({first}{sizes}{elements}{last});\n\treturn size;\n}}\n\n"
        );
    }
    text
}

/// Returns the result where it was written just before the end of the program.
fn return_directly(body: &mut Vec<Stmt>, target: VarId, is_end: bool) {
    let count = body.len();
    for index in 0..count {
        let ends = matches!(body.get(index + 1), Some(Stmt::Return)) || is_end && index + 1 == count;
        match &mut body[index] {
            Stmt::Assign(Expr { kind: Kind::Var(id), .. }, value) if ends && *id == target => {
                let value = std::mem::replace(value, Expr::number(0.0));
                let ty = value.ty.clone();
                body[index] = Stmt::Do(Expr::call("return", vec![value], ty));
                if index + 1 < count {
                    // The rest cannot be reached.
                    body.truncate(index + 1);
                }
                return;
            }
            statement => {
                let is_end = ends && matches!(statement, Stmt::If(..));
                statement.blocks_mut().into_iter().for_each(|b| return_directly(b, target, is_end));
            }
        }
    }
}

/// A program with one result returns it directly.
fn write_single_output(function: &Function, header: &str, target: VarId) -> String {
    let mut writes = 0;
    for_each_statement(&function.body, &mut |s| s.for_each_expr(&mut |e| visit_vars(e, &mut |id| writes += usize::from(id == target))));
    let mut body = &function.body[..];
    while let [rest @ .., Stmt::Return] = body {
        body = rest;
    }
    if let [rest @ .., Stmt::Assign(Expr { kind: Kind::Var(id), .. }, value)] = body
        && *id == target
        && writes == 1
        && !has_return(rest)
    {
        let mut function = function.clone();
        let result = Stmt::Assign(function.var(target), value.clone());
        function.body = rest.to_vec();
        function.body.push(result);
        let text = write_function(&function, header, "i.", "", "", &[]);
        let start = format!("\t{} = ", function.variables[target].name);
        return match text.rfind(&format!("\n{start}")) {
            Some(at) => format!("{}\n\treturn {}", &text[..at], &text[at + 1 + start.len()..]),
            None => text,
        };
    }
    let name = &function.variables[target].name;
    let mut function = function.clone();
    return_directly(&mut function.body, target, true);
    let mut is_used = false;
    for_each_statement(&function.body, &mut |s| s.for_each_expr(&mut |e| visit_vars(e, &mut |id| is_used |= id == target)));
    if !is_used && ends_always(&function.body) {
        return write_function(&function, header, "i.", "", "", &[]);
    }
    let start = [format!("{} = 0.0;", declaration(&function, target))];
    write_function(&function, header, "i.", "", &format!("return {name};"), &start)
}

/// Whether the end of the statements is never reached
fn ends_always(body: &[Stmt]) -> bool {
    match body.last() {
        Some(Stmt::Return | Stmt::Discard | Stmt::Do(Expr { kind: Kind::Call("return", _), .. })) => true,
        Some(Stmt::If(_, yes, no)) => ends_always(yes) && ends_always(no),
        _ => false,
    }
}

fn has_return(body: &[Stmt]) -> bool {
    let mut result = false;
    for_each_statement(body, &mut |s| result |= matches!(s, Stmt::Return));
    result
}

/// Gives the inputs of the fragment program the names and sizes of the outputs of the vertex program.
fn link(vertex: &Function, fragment: &mut Function) {
    let mut larger = HashMap::new();
    for id in 0..fragment.variables.len() {
        if fragment.variables[id].storage != Storage::Input {
            continue;
        }
        let wanted = vertex.variables.iter().find(|v| v.storage == Storage::Output && v.semantic == fragment.variables[id].semantic);
        if let Some(output) = wanted {
            let size = fragment.variables[id].ty.size();
            if output.ty.size() > size {
                larger.insert(id, (output.ty.clone(), size));
            }
            fragment.variables[id].name.clone_from(&output.name);
        }
    }
    fn change(value: &mut Expr, larger: &HashMap<VarId, (Type, u8)>) {
        if let Kind::Var(id) = value.kind
            && let Some((ty, size)) = larger.get(&id)
        {
            let components: Vec<u8> = (0..*size).collect();
            *value = Expr::new(Kind::Var(id), ty.clone()).swizzled(&components);
            return;
        }
        value.for_each_mut(&mut |part| change(part, larger));
        // Two selections of components become one.
        if let Kind::Swizzle(inner, components) = &value.kind
            && matches!(inner.kind, Kind::Swizzle(..))
        {
            *value = (**inner).clone().swizzled(&components.clone());
        }
    }
    fn change_all(body: &mut [Stmt], larger: &HashMap<VarId, (Type, u8)>) {
        for statement in body {
            statement.for_each_expr_mut(&mut |e| change(e, larger));
            statement.blocks_mut().into_iter().for_each(|b| change_all(b, larger));
        }
    }
    change_all(&mut fragment.body, &larger);
    for (id, (ty, _)) in larger {
        fragment.variables[id].ty = ty;
    }
}
