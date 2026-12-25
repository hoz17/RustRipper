//! Reads programs for OpenGL.
//!
//! These are texts in GLSL. Unity makes most of them from compiled programs for Direct3D, so they have the names of the
//! values, but also the calculations of the compiler. Functions are put into the places where they are used.

mod expressions;
mod metal;
mod tokens;

pub use metal::read as read_metal;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ripper_io::{Error, Result};

use crate::ir::*;
use crate::vulkan::{clean_name, input_name};
use tokens::Token;

/// Unity stores matrices as arrays of columns, with the size in front of the name.
const MATRIX: &str = "hlslcc_mtx";
/// This stands in front of values in buffers which the program does not use.
const UNUSED: &str = "Xhlslcc_UnusedX";

/// What a name stands for
#[derive(Clone, Debug)]
enum Meaning {
    /// A variable, and whether it is something special: an array of matrices with one index for all columns, or a texture for
    /// comparisons
    Variable(VarId, bool),
    /// Other values, such as inputs in another form
    Value(Expr),
}

/// A function of the text
struct Definition {
    returned: Option<Type>,
    parameters: Vec<Parameter>,
    /// The first token of the body after the bracket
    start: usize,
}

struct Parameter {
    name: Rc<str>,
    ty: Type,
    is_input: bool,
    is_output: bool,
}

/// What stands in front of a declaration
#[derive(Default)]
struct Qualifiers {
    is_uniform: bool,
    is_input: bool,
    is_output: bool,
    is_buffer: bool,
    is_read_only: bool,
    location: Option<u32>,
    modifiers: &'static str,
}

struct Reader {
    tokens: Vec<Token>,
    at: usize,
    function: Function,
    is_fragment: bool,
    /// The names of the innermost block are the last ones.
    scopes: Vec<HashMap<Rc<str>, Meaning>>,
    functions: HashMap<Rc<str>, Vec<Rc<Definition>>>,
    structures: HashMap<Rc<str>, usize>,
    /// Fields which are arrays of matrices with one index for all columns
    flat_fields: HashSet<(usize, usize)>,
    /// The values which are in no buffer
    globals: Vec<(i32, VarId)>,
    /// The first sampler of each texture, and whether it is for comparisons
    samplers: HashMap<VarId, (VarId, bool)>,
    /// Varyings with names which say nothing about their use. Both stages need the same order.
    varyings: Vec<String>,
    /// Where statements are written
    out: Vec<Stmt>,
    /// The loops which are being read, each with the tokens of the step which `continue` must not skip
    loops: Vec<Option<(usize, usize)>>,
    /// The variable for the result of the function which is being put into its place
    results: Vec<Option<VarId>>,
    depth: usize,
    /// Only for programs for Metal
    metal: metal::Metal,
    is_metal: bool,
}

/// Reads the text of a vertex and a fragment program.
pub fn read(data: &[u8]) -> Result<(Function, Function)> {
    let text = String::from_utf8_lossy(data);
    let mut varyings = Vec::new();
    let mut stage = |define: &str, is_fragment, name: &str| {
        let mut lift = || {
            let mut reader = Reader::new(tokens::read(&text, define)?, is_fragment, std::mem::take(&mut varyings));
            reader.program()?;
            varyings = reader.varyings;
            Ok(reader.function)
        };
        lift().map_err(|e: Error| e.within(format!("{name} program")))
    };
    Ok((stage("VERTEX", false, "vertex")?, stage("FRAGMENT", true, "fragment")?))
}

fn unsupported(what: impl std::fmt::Display) -> Error {
    Error::new(format!("{what} is not supported"))
}

/// The size in the name of a matrix, and the rest of the name: `4x4unity_MatrixVP`
fn matrix_name(name: &str) -> Option<(u8, u8, &str)> {
    let rest = name.strip_prefix(MATRIX)?;
    let bytes = rest.as_bytes();
    let digit = |at: usize| bytes.get(at).filter(|b| (b'1'..=b'4').contains(b)).map(|b| b - b'0');
    (bytes.get(1) == Some(&b'x')).then_some(())?;
    Some((digit(0)?, digit(2)?, &rest[3..]))
}

/// The type of a value which has a matrix in its name, and whether one index counts the columns of all matrices
fn matrix_type(name: &str, ty: &Type) -> Option<(String, Type, bool)> {
    let (first, second, rest) = matrix_name(name)?;
    let Type::Array(element, length) = ty else { return None };
    let rows = element.size();
    let columns = u32::from(if first == rows { second } else { first });
    if rows == 0 || length % columns != 0 {
        return None;
    }
    let matrix = Type::Matrix { rows, columns: columns as u8 };
    let is_flat = *length > columns;
    let ty = if is_flat { Type::Array(Box::new(matrix), length / columns) } else { matrix };
    Some((rest.to_owned(), ty, is_flat))
}

/// Splits `TEXCOORD1` into its name and number.
fn semantic_of(name: &str) -> String {
    let end = name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (word, number) = (name[..end].to_uppercase(), &name[end..]);
    match word.as_str() {
        "SV_TARGET" => format!("SV_Target{}", if number.is_empty() { "0" } else { number }),
        "SV_INSTANCEID" => "SV_InstanceID".to_owned(),
        "SV_VERTEXID" => "SV_VertexID".to_owned(),
        "SV_RENDERTARGETARRAYINDEX" => "SV_RenderTargetArrayIndex".to_owned(),
        _ if number == "0" && word != "TEXCOORD" => word,
        _ => word + number,
    }
}

impl Reader {
    fn new(tokens: Vec<Token>, is_fragment: bool, varyings: Vec<String>) -> Self {
        Reader {
            tokens,
            at: 0,
            function: Function::default(),
            is_fragment,
            scopes: vec![HashMap::new()],
            functions: HashMap::new(),
            structures: HashMap::new(),
            flat_fields: HashSet::new(),
            globals: Vec::new(),
            samplers: HashMap::new(),
            varyings,
            out: Vec::new(),
            loops: Vec::new(),
            results: Vec::new(),
            depth: 0,
            metal: metal::Metal::default(),
            is_metal: false,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Result<Token> {
        let token = self.tokens.get(self.at).cloned().ok_or_else(|| Error::new("the text is cut off"))?;
        self.at += 1;
        Ok(token)
    }

    fn is_next(&self, sign: &str) -> bool {
        self.peek().is_some_and(|t| t.is(sign))
    }

    fn eat(&mut self, sign: &str) -> bool {
        let is_next = self.is_next(sign);
        self.at += usize::from(is_next);
        is_next
    }

    fn eat_name(&mut self, name: &str) -> bool {
        let is_next = self.peek().and_then(Token::name) == Some(name);
        self.at += usize::from(is_next);
        is_next
    }

    fn expect(&mut self, sign: &str) -> Result<()> {
        if self.eat(sign) {
            return Ok(());
        }
        Err(match self.peek() {
            Some(found) => Error::new(format!("{found:?} instead of {sign:?}")),
            None => Error::new("the text is cut off"),
        })
    }

    fn name(&mut self) -> Result<Rc<str>> {
        match self.next()? {
            Token::Name(name) => Ok(name),
            other => Err(Error::new(format!("{other:?} instead of a name"))),
        }
    }

    /// Goes to the end of a block whose first bracket was read.
    fn skip_block(&mut self) -> Result<()> {
        let mut level = 1;
        while level > 0 {
            let token = self.next()?;
            level += i32::from(token.is("{")) - i32::from(token.is("}"));
        }
        Ok(())
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > 150 { Err(Error::new("the program is too deep")) } else { Ok(()) }
    }

    fn program(&mut self) -> Result<()> {
        while self.peek().is_some() {
            if !self.eat(";") {
                self.global()?;
            }
        }
        let start = self.functions.get("main").and_then(|m| m.first()).map(|m| m.start);
        self.at = start.ok_or_else(|| Error::new("there is no code"))?;
        self.finish()
    }

    /// Reads the statements of the program.
    fn finish(&mut self) -> Result<()> {
        self.scopes.push(HashMap::new());
        self.statements()?;
        self.function.body = std::mem::take(&mut self.out);
        let globals = std::mem::take(&mut self.globals);
        if !globals.is_empty() {
            self.function.groups.insert(0, Group { name: String::new(), members: globals });
        }
        Ok(())
    }

    fn qualifiers(&mut self) -> Result<Qualifiers> {
        let mut result = Qualifiers::default();
        while let Some(name) = self.peek().and_then(Token::name) {
            match name {
                "uniform" => result.is_uniform = true,
                "in" | "attribute" => result.is_input = true,
                "out" => result.is_output = true,
                "inout" => (result.is_input, result.is_output) = (true, true),
                "varying" => (result.is_input, result.is_output) = (self.is_fragment, !self.is_fragment),
                "buffer" => result.is_buffer = true,
                "readonly" => result.is_read_only = true,
                "flat" => result.modifiers = "nointerpolation",
                "noperspective" => result.modifiers = "noperspective",
                "centroid" => result.modifiers = "centroid",
                "sample" => result.modifiers = "sample",
                "const" | "highp" | "mediump" | "lowp" | "precise" | "invariant" | "smooth" | "writeonly" | "coherent" | "volatile"
                | "restrict" => {}
                "layout" => {
                    self.at += 1;
                    self.expect("(")?;
                    while !self.eat(")") {
                        let is_location = self.next()?.name() == Some("location");
                        if is_location && self.eat("=") {
                            if let Token::Int(number) = self.next()? {
                                result.location = Some(number);
                            }
                        }
                    }
                    continue;
                }
                _ => break,
            }
            self.at += 1;
        }
        Ok(result)
    }

    /// The type with this name
    fn type_of(&self, name: &str) -> Option<Type> {
        let digit = |text: &str| text.parse::<u8>().ok().filter(|n| (2..=4).contains(n));
        Some(match name {
            "float" | "double" | "half" => Type::FLOAT,
            "int" | "short" => Type::Vector(Base::Int, 1),
            "uint" | "ushort" => Type::Vector(Base::UInt, 1),
            "bool" => Type::BOOL,
            _ => {
                let (kind, number) = name.split_at_checked(name.len().checked_sub(1)?)?;
                let vector = |base| digit(number).map(|size| Type::Vector(base, size));
                match kind {
                    "vec" | "float" | "half" | "packed_float" => return vector(Base::Float),
                    "ivec" | "int" | "short" => return vector(Base::Int),
                    "uvec" | "uint" | "ushort" => return vector(Base::UInt),
                    "bvec" | "bool" => return vector(Base::Bool),
                    "mat" => return digit(number).map(|size| Type::Matrix { rows: size, columns: size }),
                    _ => {}
                }
                // The first number of a matrix is the one of the columns.
                if let Some((columns, rows)) = name.strip_prefix("mat").and_then(|sizes| sizes.split_once('x')) {
                    return Some(Type::Matrix { rows: digit(rows)?, columns: digit(columns)? });
                }
                return self.structures.get(name).map(|&id| Type::Struct(id)).or_else(|| texture_type(name));
            }
        })
    }

    fn is_type(&self, at: usize) -> bool {
        self.tokens.get(at).and_then(Token::name).is_some_and(|name| self.type_of(name).is_some())
    }

    /// Reads a type, or `None` for functions without a result.
    fn read_type(&mut self) -> Result<Option<Type>> {
        let name = self.name()?;
        if &*name == "void" {
            return Ok(None);
        }
        let ty = self.type_of(&name).ok_or_else(|| unsupported(format!("the type {name}")))?;
        self.array_of(ty).map(Some)
    }

    /// Reads the lengths of an array.
    fn array_of(&mut self, ty: Type) -> Result<Type> {
        let mut lengths = Vec::new();
        // Two brackets are the start of attributes for Metal.
        while self.is_next("[") && !self.tokens.get(self.at + 1).is_some_and(|t| t.is("[")) {
            self.at += 1;
            // Buffers have as many elements as the game gives them.
            let length = if self.is_next("]") { 0 } else { self.constant()? };
            self.expect("]")?;
            lengths.push(length);
        }
        Ok(lengths.into_iter().rev().fold(ty, |ty, length| Type::Array(Box::new(ty), length)))
    }

    fn constant(&mut self) -> Result<u32> {
        let value = self.expression()?;
        match whole(&value) {
            Some(number) if number <= 1 << 16 => Ok(number),
            _ => Err(unsupported("the length of an array")),
        }
    }

    fn add(&mut self, name: Rc<str>, variable: Variable, is_flat: bool) -> VarId {
        let id = self.function.add(variable);
        self.scopes.last_mut().expect("there is one").insert(name, Meaning::Variable(id, is_flat));
        id
    }

    /// Reads a declaration outside of functions.
    fn global(&mut self) -> Result<()> {
        if self.eat_name("precision") {
            while !self.next()?.is(";") {}
            return Ok(());
        }
        let qualifiers = self.qualifiers()?;
        // `layout(early_fragment_tests) in;`
        if self.eat(";") {
            return Ok(());
        }
        if self.eat_name("struct") {
            return self.structure();
        }
        let is_block = self.tokens.get(self.at + 1).is_some_and(|t| t.is("{"));
        if is_block && (qualifiers.is_uniform || qualifiers.is_buffer) {
            return self.group(&qualifiers);
        }
        let compares = self.peek().and_then(Token::name).is_some_and(|name| name.ends_with("Shadow"));
        let Some(ty) = self.read_type()? else {
            return self.definition(None);
        };
        if self.tokens.get(self.at + 1).is_some_and(|t| t.is("(")) {
            return self.definition(Some(ty));
        }
        loop {
            // `invariant gl_Position;` has no type, but is not used by Unity.
            let name = self.name()?;
            let ty = self.array_of(ty.clone())?;
            if qualifiers.is_uniform {
                self.uniform(name, ty, compares)?;
            } else if qualifiers.is_input || qualifiers.is_output {
                self.varying(name, ty, &qualifiers)?;
            } else {
                self.local(name, ty)?;
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")
    }

    fn definition(&mut self, returned: Option<Type>) -> Result<()> {
        let name = self.name()?;
        self.expect("(")?;
        let mut parameters = Vec::new();
        while !self.eat(")") {
            let qualifiers = self.qualifiers()?;
            let Some(ty) = self.read_type()? else { continue };
            let name = if self.is_next(",") || self.is_next(")") { "".into() } else { self.name()? };
            let ty = self.array_of(ty)?;
            let is_output = qualifiers.is_output;
            parameters.push(Parameter { name, ty, is_input: qualifiers.is_input || !is_output, is_output });
            self.eat(",");
        }
        // Without a body, it is defined later.
        if self.eat(";") {
            return Ok(());
        }
        self.expect("{")?;
        let start = self.at;
        self.skip_block()?;
        self.functions.entry(name).or_default().push(Rc::new(Definition { returned, parameters, start }));
        Ok(())
    }

    /// Reads the values in a block, and gives their names, types and whether they are arrays of matrices in one.
    fn members(&mut self) -> Result<Vec<(Rc<str>, String, Type, bool)>> {
        let mut result = Vec::new();
        while !self.eat("}") {
            self.qualifiers()?;
            let ty = self.read_type()?.ok_or_else(|| Error::new("a value without a type"))?;
            loop {
                let name = self.name()?;
                let ty = self.array_of(ty.clone())?;
                let shown = name.strip_prefix(UNUSED).unwrap_or(&name);
                let (shown, ty, is_flat) = matrix_type(shown, &ty).unwrap_or_else(|| (shown.to_owned(), ty, false));
                result.push((name, clean_name(&shown), ty, is_flat));
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        Ok(result)
    }

    fn structure(&mut self) -> Result<()> {
        let name = self.name()?;
        self.expect("{")?;
        let id = self.function.structures.len();
        let mut fields = Vec::new();
        for (index, (_, name, ty, is_flat)) in self.members()?.into_iter().enumerate() {
            if is_flat {
                self.flat_fields.insert((id, index));
            }
            fields.push((name, ty));
        }
        self.function.structures.push(Structure { name: clean_name(&name), fields });
        self.structures.insert(name, id);
        self.expect(";")
    }

    /// Reads a block of values which the game sets.
    fn group(&mut self, qualifiers: &Qualifiers) -> Result<()> {
        let block = clean_name(&self.name()?);
        self.expect("{")?;
        let members = self.members()?;
        if qualifiers.is_buffer {
            // The only member is an array without a length.
            let [(name, _, Type::Array(element, _), _)] = &members[..] else { return Err(unsupported("a buffer of this kind")) };
            let ty = Type::Buffer(element.clone(), !qualifiers.is_read_only);
            self.add(name.clone(), Variable::new(block, ty, Storage::Global), false);
            return self.expect(";");
        }
        let mut ids = Vec::new();
        for (index, (name, shown, ty, is_flat)) in members.into_iter().enumerate() {
            let is_used = !name.starts_with(UNUSED);
            let id = self.add(name, Variable::new(shown, ty, Storage::Global), is_flat);
            // The order says enough, the exact places are not known.
            if is_used {
                ids.push((index as i32, id));
            }
        }
        if !self.is_next(";") {
            return Err(unsupported("a block of values with a name"));
        }
        self.function.groups.push(Group { name: block, members: ids });
        self.expect(";")
    }

    fn uniform(&mut self, name: Rc<str>, ty: Type, compares: bool) -> Result<()> {
        if let Type::Texture(_) = ty {
            // Textures for comparisons have a prefix.
            let shown = name.strip_prefix("hlslcc_zcmp").unwrap_or(&name).to_owned();
            let known = self.function.variables.iter().position(|v| v.name == shown && v.storage == Storage::Global);
            let id = known.unwrap_or_else(|| self.function.add(Variable::new(clean_name(&shown), ty, Storage::Global)));
            self.scopes[0].insert(name, Meaning::Variable(id, compares));
            return Ok(());
        }
        let shown = name.strip_prefix(UNUSED).unwrap_or(&name);
        let (shown, ty, is_flat) = matrix_type(shown, &ty).unwrap_or_else(|| (shown.to_owned(), ty, false));
        let id = self.add(name.clone(), Variable::new(clean_name(&shown), ty, Storage::Global), is_flat);
        self.globals.push((self.globals.len() as i32, id));
        Ok(())
    }

    fn varying(&mut self, name: Rc<str>, ty: Type, qualifiers: &Qualifiers) -> Result<()> {
        if qualifiers.is_input && qualifiers.is_output {
            return Err(Error::new("the former content of the target cannot be read in HLSL"));
        }
        if !matches!(ty, Type::Vector(..)) {
            return Err(unsupported("an array or matrix between the programs"));
        }
        let is_result = self.is_fragment && qualifiers.is_output;
        let is_vertex_input = !self.is_fragment && qualifiers.is_input;
        let known = ["in_", "vs_", "_gles"].iter().find_map(|prefix| name.strip_prefix(prefix));
        let semantic = if is_result {
            if name.len() >= 9 && name[..9].eq_ignore_ascii_case("SV_Target") {
                semantic_of(&name)
            } else {
                format!("SV_Target{}", qualifiers.location.unwrap_or_default())
            }
        } else if let Some(known) = known {
            match known {
                "Vertex" => "POSITION".to_owned(),
                other => semantic_of(other.strip_prefix("Multi").unwrap_or(other)),
            }
        } else if is_vertex_input {
            semantic_of(&name)
        } else {
            let index = self.varyings.iter().position(|v| **v == *name).unwrap_or_else(|| {
                self.varyings.push(name.to_string());
                self.varyings.len() - 1
            });
            format!("TEXCOORD{index}")
        };
        let shown = match semantic.strip_prefix("SV_Target") {
            Some("0") => "color".to_owned(),
            Some(number) => format!("color{number}"),
            None if is_vertex_input => input_name(&semantic),
            None => match semantic.as_str() {
                "SV_InstanceID" => "instanceID".to_owned(),
                other => clean_name(&other.to_lowercase()),
            },
        };
        let storage = if qualifiers.is_input { Storage::Input } else { Storage::Output };
        let mut variable = Variable::new(shown, ty, storage);
        variable.semantic = semantic;
        if self.is_fragment && qualifiers.is_input {
            variable.modifiers = qualifiers.modifiers;
        }
        self.add(name, variable, false);
        Ok(())
    }

    /// Reads the value of a new variable of a function.
    fn local(&mut self, name: Rc<str>, ty: Type) -> Result<()> {
        // The value can use a variable with the same name which is outside.
        let value = if self.eat("=") { Some(self.initial(&ty)?) } else { None };
        let ty = match (&ty, &value) {
            // The length can come from the values.
            (Type::Array(element, 0), Some(values)) => Type::Array(element.clone(), values.len() as u32),
            _ => ty,
        };
        let is_array = matches!(ty, Type::Array(..));
        let id = self.add(name.clone(), Variable::new(clean_name(&name), ty, Storage::Local), false);
        for (index, value) in value.into_iter().flatten().enumerate() {
            let target = self.function.var(id);
            let target = if is_array { target.index(Expr::int(index as i32)) } else { target };
            self.assign(target, value);
        }
        Ok(())
    }

    /// Reads the first value of a variable, or the values of an array.
    fn initial(&mut self, ty: &Type) -> Result<Vec<Expr>> {
        let Type::Array(..) = ty else { return Ok(vec![self.assigned()?]) };
        if self.eat("{") {
            let mut values = Vec::new();
            while !self.eat("}") {
                values.push(self.assigned()?);
                self.eat(",");
            }
            return Ok(values);
        }
        if !self.is_type(self.at) || !self.tokens.get(self.at + 1).is_some_and(|t| t.is("[")) {
            return Err(unsupported("a copy of an array"));
        }
        self.read_type()?;
        self.expect("(")?;
        let mut values = Vec::new();
        while !self.eat(")") {
            values.push(self.assigned()?);
            self.eat(",");
        }
        Ok(values)
    }

    fn assign(&mut self, target: Expr, value: Expr) {
        let value = match &target.ty {
            Type::Vector(base, size) => expressions::fitted(value, *base).widened(*size),
            _ => value,
        };
        self.out.push(Stmt::Assign(target, value));
    }

    /// Reads statements into a list of their own.
    fn inner(&mut self, read: impl FnOnce(&mut Self) -> Result<()>) -> Result<Vec<Stmt>> {
        self.enter()?;
        let outer = std::mem::take(&mut self.out);
        self.scopes.push(HashMap::new());
        let result = read(self);
        self.scopes.pop();
        self.depth -= 1;
        result?;
        Ok(std::mem::replace(&mut self.out, outer))
    }

    /// Reads statements until the end of the block.
    fn statements(&mut self) -> Result<()> {
        while !self.eat("}") {
            self.statement()?;
        }
        Ok(())
    }

    fn condition(&mut self) -> Result<Expr> {
        self.expect("(")?;
        let condition = self.expression()?;
        self.expect(")")?;
        Ok(condition)
    }

    fn statement(&mut self) -> Result<()> {
        if self.eat(";") {
            return Ok(());
        }
        if self.eat("{") {
            let inner = self.inner(Self::statements)?;
            self.out.extend(inner);
            return Ok(());
        }
        if self.is_metal && self.metal_statement()? {
            return Ok(());
        }
        let word = self.peek().and_then(Token::name).unwrap_or_default().to_owned();
        match word.as_str() {
            "if" => {
                self.at += 1;
                let condition = self.condition()?;
                let yes = self.inner(Self::statement)?;
                let no = if self.eat_name("else") { self.inner(Self::statement)? } else { Vec::new() };
                self.out.push(Stmt::If(condition, yes, no));
                return Ok(());
            }
            "for" => return self.for_loop(),
            "while" => {
                self.at += 1;
                self.expect("(")?;
                let body = self.inner(|own| {
                    let condition = own.expression()?;
                    own.expect(")")?;
                    own.leave_unless(condition);
                    own.loops.push(None);
                    own.statement()?;
                    own.loops.pop();
                    Ok(())
                })?;
                self.out.push(Stmt::Loop(body));
                return Ok(());
            }
            "do" => return Err(unsupported("a loop with its condition at the end")),
            "switch" => return self.switch(),
            "break" | "discard" => {
                self.at += 1;
                self.out.push(if word == "break" { Stmt::Break } else { Stmt::Discard });
            }
            "continue" => {
                self.at += 1;
                let step = *self.loops.last().ok_or_else(|| Error::new("there is no loop"))?;
                if let Some(step) = step {
                    self.repeat(step)?;
                }
                self.out.push(Stmt::Continue);
            }
            "return" => {
                self.at += 1;
                if !self.is_next(";") {
                    let value = self.expression()?;
                    let id = self.results.last().copied().flatten().ok_or_else(|| Error::new("a result of a program"))?;
                    let target = self.function.var(id);
                    self.assign(target, value);
                }
                self.out.push(Stmt::Return);
            }
            _ => self.simple()?,
        }
        self.expect(";")
    }

    fn leave_unless(&mut self, condition: Expr) {
        if !matches!(&condition.kind, Kind::Number(bits) if bits.iter().all(|b| *b != 0)) {
            self.out.push(Stmt::If(crate::simplify::negated(condition), vec![Stmt::Break], Vec::new()));
        }
    }

    /// Reads tokens a second time.
    fn repeat(&mut self, (start, end): (usize, usize)) -> Result<()> {
        let at = std::mem::replace(&mut self.at, start);
        while self.at < end {
            self.simple()?;
            if !self.eat(",") {
                break;
            }
        }
        self.at = at;
        Ok(())
    }

    fn for_loop(&mut self) -> Result<()> {
        self.at += 1;
        self.expect("(")?;
        let inner = self.inner(|own| {
            if !own.eat(";") {
                own.simple()?;
                own.expect(";")?;
            }
            let body = own.inner(|own| {
                if !own.eat(";") {
                    let condition = own.expression()?;
                    own.expect(";")?;
                    own.leave_unless(condition);
                }
                let (start, mut level) = (own.at, 1);
                while level > 0 {
                    let token = own.next()?;
                    level += i32::from(token.is("(")) - i32::from(token.is(")"));
                }
                let step = (start, own.at - 1);
                own.loops.push(Some(step));
                own.statement()?;
                own.loops.pop();
                own.repeat(step)
            })?;
            own.out.push(Stmt::Loop(body));
            Ok(())
        })?;
        self.out.extend(inner);
        Ok(())
    }

    fn switch(&mut self) -> Result<()> {
        self.at += 1;
        let value = self.condition()?;
        self.expect("{")?;
        let (mut cases, mut numbers) = (Vec::new(), Vec::new());
        while !self.eat("}") {
            if self.eat_name("default") {
                numbers.push(None);
            } else if self.eat_name("case") {
                let number = self.expression()?;
                numbers.push(Some(whole(&number).ok_or_else(|| Error::new("a case without a number"))?));
            } else {
                return Err(Error::new("statements before the first case"));
            }
            self.expect(":")?;
            let is_label = |own: &Self| matches!(own.peek().and_then(Token::name), Some("case" | "default"));
            if is_label(self) {
                continue;
            }
            let mut body = self.inner(|own| {
                while !is_label(own) && !own.is_next("}") {
                    own.statement()?;
                }
                Ok(())
            })?;
            match body.last() {
                Some(Stmt::Break | Stmt::Return | Stmt::Discard | Stmt::Continue) => {}
                _ if self.is_next("}") => body.push(Stmt::Break),
                _ => return Err(unsupported("a case which goes on with the next one")),
            }
            cases.push((std::mem::take(&mut numbers), body));
        }
        self.out.push(Stmt::Switch(value, cases));
        Ok(())
    }

    /// Reads a declaration, an assignment or a call.
    fn simple(&mut self) -> Result<()> {
        self.qualifiers()?;
        if self.is_type(self.at) && !self.tokens.get(self.at + 1).is_some_and(|t| t.is("(")) {
            let ty = self.read_type()?.ok_or_else(|| Error::new("a variable without a type"))?;
            loop {
                let name = self.name()?;
                let ty = self.array_of(ty.clone())?;
                self.local(name, ty)?;
                if !self.eat(",") {
                    return Ok(());
                }
            }
        }
        for sign in ["++", "--"] {
            if self.eat(sign) {
                let target = self.unary()?;
                return self.count(target, sign);
            }
        }
        // Calls of functions without a result
        let start = self.at;
        if let (Some(Token::Name(name)), true) = (self.peek().cloned(), self.tokens.get(self.at + 1).is_some_and(|t| t.is("("))) {
            self.at += 2;
            let arguments = self.arguments()?;
            if self.functions.contains_key(&name) {
                self.call_own(&name, arguments)?;
                return Ok(());
            }
            self.at = start;
            return Err(unsupported(format!("the statement {name}")));
        }
        let target = self.unary()?;
        if self.is_metal && self.is_next(";") {
            // The method of a texture, which is written already
            return Ok(());
        }
        for sign in ["++", "--"] {
            if self.eat(sign) {
                return self.count(target, sign);
            }
        }
        let Token::Sign(sign) = self.next()? else { return Err(Error::new("an unknown statement")) };
        let op = match sign {
            "=" => None,
            _ => {
                Some(expressions::operator(sign.strip_suffix('=').unwrap_or_default()).ok_or_else(|| Error::new("an unknown statement"))?.0)
            }
        };
        let value = self.assigned()?;
        let value = match op {
            Some(op) => expressions::calculated(op, target.clone(), value)?,
            None => value,
        };
        if !is_target(&target) {
            return Err(unsupported("this target of an assignment"));
        }
        self.assign(target, value);
        Ok(())
    }

    fn count(&mut self, target: Expr, sign: &str) -> Result<()> {
        if !is_target(&target) {
            return Err(unsupported("this target of an assignment"));
        }
        let one = expressions::fitted(Expr::int(1), target.base());
        let op = if sign == "++" { Binary::Add } else { Binary::Subtract };
        self.assign(target.clone(), Expr::binary(op, target, one));
        Ok(())
    }

    /// Puts the statements of a function of the text here, and returns its result.
    fn call_own(&mut self, name: &str, arguments: Vec<Expr>) -> Result<Expr> {
        let all = self.functions.get(name).ok_or_else(|| Error::new("unknown function"))?;
        let fits =
            |d: &&Rc<Definition>| d.parameters.len() == arguments.len() && d.parameters.iter().zip(&arguments).all(|(p, a)| p.ty == a.ty);
        let same_count = |d: &&Rc<Definition>| d.parameters.len() == arguments.len();
        let definition = all.iter().find(fits).or_else(|| all.iter().find(same_count)).cloned();
        let definition = definition.ok_or_else(|| Error::new(format!("no form of {name} takes these values")))?;
        if self.results.len() > 20 || self.function.variables.len() > 20_000 {
            return Err(Error::new("the functions are too deep"));
        }
        let result = definition.returned.clone().map(|ty| self.function.add(Variable::new("result", ty, Storage::Local)));
        // The function sees only its own names and the global ones.
        let scopes = self.scopes.split_off(1);
        let loops = std::mem::take(&mut self.loops);
        let at = std::mem::replace(&mut self.at, definition.start);
        self.results.push(result);
        let mut copied = Vec::new();
        let body = self.inner(|own| {
            for (parameter, argument) in definition.parameters.iter().zip(arguments) {
                let variable = Variable::new(clean_name(&parameter.name), parameter.ty.clone(), Storage::Local);
                let id = own.add(parameter.name.clone(), variable, false);
                let target = own.function.var(id);
                if parameter.is_output {
                    copied.push((argument.clone(), target.clone()));
                }
                if parameter.is_input {
                    own.assign(target, argument);
                }
            }
            own.statements()
        })?;
        self.results.pop();
        self.at = at;
        self.loops = loops;
        self.scopes.extend(scopes);
        let (body, _) = without_returns(body)?;
        self.out.extend(body);
        for (target, value) in copied {
            self.assign(target, value);
        }
        Ok(result.map_or_else(|| Expr::int(0), |id| self.function.var(id)))
    }
}

fn whole(value: &Expr) -> Option<u32> {
    match &value.kind {
        Kind::Number(bits) if bits.len() == 1 && matches!(value.base(), Base::Int | Base::UInt) => Some(bits[0]),
        _ => None,
    }
}

fn is_target(value: &Expr) -> bool {
    match &value.kind {
        Kind::Var(_) => true,
        Kind::Swizzle(inner, _) | Kind::Index(inner, _) | Kind::Field(inner, _) => is_target(inner),
        _ => false,
    }
}

/// Moves statements after a return in a condition into the other branch, so that the end of the function is reached always.
/// Also says whether the statements always return.
fn without_returns(body: Vec<Stmt>) -> Result<(Vec<Stmt>, bool)> {
    fn has_return(body: &[Stmt]) -> bool {
        let mut found = false;
        for_each_statement(body, &mut |s| found |= matches!(s, Stmt::Return));
        found
    }
    let mut result = Vec::new();
    let mut rest = body.into_iter();
    while let Some(statement) = rest.next() {
        match statement {
            Stmt::Return => return Ok((result, true)),
            Stmt::If(condition, yes, no) if has_return(&yes) || has_return(&no) => {
                let ((mut yes, yes_ends), (mut no, no_ends)) = (without_returns(yes)?, without_returns(no)?);
                let rest: Vec<Stmt> = rest.collect();
                let mut ends = true;
                match (yes_ends, no_ends) {
                    (true, true) => {}
                    (true, false) => {
                        no.extend(rest);
                        (no, ends) = without_returns(no)?;
                    }
                    (false, true) => {
                        yes.extend(rest);
                        (yes, ends) = without_returns(yes)?;
                    }
                    (false, false) => return Err(unsupported("a return of this kind")),
                }
                result.push(Stmt::If(condition, yes, no));
                return Ok((result, ends));
            }
            Stmt::Loop(_) | Stmt::Switch(..) if has_return(std::slice::from_ref(&statement)) => {
                return Err(unsupported("a return in a loop"));
            }
            other => result.push(other),
        }
    }
    Ok((result, false))
}

/// The type of a texture. The ones for comparisons have the same.
fn texture_type(name: &str) -> Option<Type> {
    let (base, name) = match name.as_bytes().first()? {
        b'i' if name.starts_with("isampler") => (Base::Int, &name[1..]),
        b'u' => (Base::UInt, &name[1..]),
        _ => (Base::Float, name),
    };
    let kind = name.strip_prefix("sampler")?;
    let kind = kind.strip_suffix("Shadow").unwrap_or(kind);
    let (kind, is_array) = kind.strip_suffix("Array").map_or((kind, false), |kind| (kind, true));
    let (kind, is_multisampled) = kind.strip_suffix("MS").map_or((kind, false), |kind| (kind, true));
    let shape = match kind {
        "1D" => Shape::Line,
        "2D" | "ExternalOES" => Shape::Plane,
        "3D" => Shape::Volume,
        "Cube" => Shape::Cube,
        "Buffer" => Shape::Buffer,
        _ => return None,
    };
    Some(Type::Texture(TextureType { shape, is_array, is_multisampled, is_writable: false, base }))
}
