//! Reads programs for Metal, which Unity stores as text.
//!
//! The text comes from the same compiler as the one for OpenGL, so the statements and most expressions are the same. The
//! differences are here: structures with attributes in double brackets, the parameters of the program, which are everything
//! it gets from the game, and textures with methods.

use std::collections::HashMap;
use std::rc::Rc;

use ripper_io::{Error, Result};

use super::expressions::{fitted, function};
use super::tokens::{self, Token};
use super::{Meaning, Reader, UNUSED, matrix_type, semantic_of, unsupported};
use crate::ir::*;
use crate::vulkan::{clean_name, input_name};

/// The sampler which the compiler makes for the maps of shadows
const SHADOW_SAMPLER: &str = "_mtl_xl_shadow_sampler";

/// What is special about programs for Metal
#[derive(Default)]
pub(super) struct Metal {
    structures: HashMap<Rc<str>, Vec<Member>>,
    /// The names in front of a point: the parameters which are structures, and the result
    blocks: HashMap<Rc<str>, HashMap<Rc<str>, Meaning>>,
    /// The type of the result of the program
    returned: Option<Rc<str>>,
}

/// A field of a structure
#[derive(Clone)]
struct Member {
    name: Rc<str>,
    ty: Type,
    attributes: Attributes,
}

impl Metal {
    pub(super) fn has_block(&self, name: &str) -> bool {
        self.blocks.contains_key(name)
    }
}

/// The words in double brackets with what is in their parentheses
#[derive(Clone, Default)]
struct Attributes(Vec<(Rc<str>, Option<Token>)>);

impl Attributes {
    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(own, _)| **own == *name)
    }

    fn value(&self, name: &str) -> Option<&Token> {
        self.0.iter().find(|(own, _)| **own == *name)?.1.as_ref()
    }

    /// The words for HLSL which say how a value changes between the corners of a triangle
    fn modifiers(&self) -> &'static str {
        let known = [
            ("flat", "nointerpolation"),
            ("center_no_perspective", "noperspective"),
            ("centroid_no_perspective", "noperspective centroid"),
            ("sample_no_perspective", "noperspective sample"),
            ("centroid_perspective", "centroid"),
            ("sample_perspective", "sample"),
        ];
        known.iter().find(|(name, _)| self.has(name)).map_or("", |(_, text)| text)
    }
}

/// Functions which have another name in GLSL
const RENAMED: [(&str, &str); 11] = [
    ("dfdx", "dFdx"),
    ("dfdy", "dFdy"),
    ("rsqrt", "inversesqrt"),
    ("rint", "roundEven"),
    ("fmin", "min"),
    ("fmax", "max"),
    ("powr", "pow"),
    ("atan2", "atan"),
    ("popcount", "bitCount"),
    ("reverse_bits", "bitfieldReverse"),
    ("ctz", "findLSB"),
];

/// Whether a function is different in GLSL.
pub(super) fn is_known(name: &str) -> bool {
    const OTHERS: [&str; 6] = ["as_type", "saturate", "select", "bitFieldExtractU", "bitFieldExtractI", "bitFieldInsert"];
    OTHERS.contains(&name) || RENAMED.iter().any(|(own, _)| *own == name)
}

/// The kind of the numbers in a vector
fn base_of(ty: &Type) -> Base {
    if let Type::Vector(base, _) = ty { *base } else { Base::Float }
}

/// Reads the texts of a vertex and a fragment program.
pub fn read(vertex: &[u8], fragment: &[u8]) -> Result<(Function, Function)> {
    let lift = |data: &[u8], is_fragment, name: &str| {
        let lift = || {
            let mut reader = Reader::new(tokens::read(&text(data)?, "")?, is_fragment, Vec::new());
            reader.is_metal = true;
            reader.metal_program()?;
            Ok(reader.function)
        };
        lift().map_err(|e: Error| e.within(format!("{name} program")))
    };
    Ok((lift(vertex, false, "vertex")?, lift(fragment, true, "fragment")?))
}

/// The text of a program. In front of it are a few numbers and the name of its function.
fn text(data: &[u8]) -> Result<String> {
    const MARK: u32 = 0xf00d_cafe;
    let number = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let start = if number(0) == Some(MARK) { number(4).unwrap_or_default() as usize } else { 0 };
    let named = data.get(start..).unwrap_or_default();
    let name = named.iter().position(|b| *b == 0).ok_or_else(|| Error::new("the program has no name"))?;
    let text = &named[name + 1..];
    if text.starts_with(b"MTLB") {
        return Err(Error::new("the program is only there in the compiled form of Apple, which cannot be read"));
    }
    let end = text.iter().position(|b| *b == 0).unwrap_or(text.len());
    if end == 0 {
        return Err(Error::new("the program has no text"));
    }
    Ok(String::from_utf8_lossy(&text[..end]).into_owned())
}

/// The kind of a texture, and whether it has depths
fn texture_type(name: &str) -> Option<(Shape, bool, bool, bool)> {
    let (kind, is_depth) = match name.strip_prefix("depth") {
        Some(kind) => (kind, true),
        None => (name.strip_prefix("texture")?, false),
    };
    let (kind, is_array) = kind.strip_suffix("_array").map_or((kind, false), |kind| (kind, true));
    let (kind, is_multisampled) = kind.strip_suffix("_ms").map_or((kind, false), |kind| (kind, true));
    let shape = match kind {
        "1d" => Shape::Line,
        "2d" => Shape::Plane,
        "3d" => Shape::Volume,
        "cube" => Shape::Cube,
        "_buffer" => Shape::Buffer,
        _ => return None,
    };
    Some((shape, is_array, is_multisampled, is_depth))
}

impl Reader {
    fn metal_program(&mut self) -> Result<()> {
        while let Some(token) = self.peek().cloned() {
            match token.name() {
                Some("using") => self.skip_statement()?,
                Some("struct") => self.metal_structure()?,
                Some("constexpr") => self.fixed_sampler()?,
                Some("constant") => {
                    self.at += 1;
                    // This is only for devices which count from the first corner or instance.
                    if self.tokens.get(self.at + 1).and_then(Token::name) == Some("has_base_vertex_instance") {
                        let value = Meaning::Value(Expr::splat(0, Base::Bool, 1));
                        self.scopes[0].insert("has_base_vertex_instance".into(), value);
                    }
                    self.eat_name("const");
                    // Tables are needed. The others say which targets are used.
                    let is_table = self.is_type(self.at) && self.tokens.get(self.at + 2).is_some_and(|t| t.is("["));
                    if is_table && !self.tokens.get(self.at + 3).is_some_and(|t| t.is("[")) {
                        self.global()?;
                    } else {
                        self.skip_statement()?;
                    }
                }
                // These are known functions.
                Some("template") => {
                    while !self.eat("{") {
                        self.next()?;
                    }
                    self.skip_block()?;
                }
                Some("vertex" | "fragment") => return self.entry(),
                Some("static" | "inline") => self.at += 1,
                None if token.is("[") => {
                    self.attributes()?;
                }
                None if token.is(";") => self.at += 1,
                _ => self.global()?,
            }
        }
        Err(Error::new("there is no code"))
    }

    fn skip_statement(&mut self) -> Result<()> {
        while !self.eat(";") {
            self.next()?;
        }
        Ok(())
    }

    /// Reads words in double brackets.
    fn attributes(&mut self) -> Result<Attributes> {
        let mut result = Attributes::default();
        while self.is_next("[") {
            self.expect("[")?;
            self.expect("[")?;
            while !self.eat("]") {
                let name = self.name()?;
                let mut value = None;
                if self.eat("(") {
                    while !self.eat(")") {
                        value = Some(self.next()?);
                    }
                }
                result.0.push((name, value));
                self.eat(",");
            }
            self.expect("]")?;
        }
        Ok(result)
    }

    fn metal_structure(&mut self) -> Result<()> {
        self.at += 1;
        let name = self.name()?;
        self.expect("{")?;
        let mut members = Vec::new();
        while !self.eat("}") {
            let ty = self.metal_type()?;
            let name = self.name()?;
            let ty = self.array_of(ty)?;
            members.push(Member { name, ty, attributes: self.attributes()? });
            self.expect(";")?;
        }
        self.metal.structures.insert(name, members);
        self.expect(";")
    }

    /// Reads a type, which can be a structure of the text.
    fn metal_type(&mut self) -> Result<Type> {
        let name = self.name()?;
        if let Some(members) = self.metal.structures.get(&name).filter(|_| !self.structures.contains_key(&name)).cloned() {
            let id = self.function.structures.len();
            let mut fields = Vec::new();
            for (index, member) in members.into_iter().enumerate() {
                let shown = member.name.strip_prefix(UNUSED).unwrap_or(&member.name);
                let (shown, ty, is_flat) = matrix_type(shown, &member.ty).unwrap_or_else(|| (shown.to_owned(), member.ty.clone(), false));
                if is_flat {
                    self.flat_fields.insert((id, index));
                }
                fields.push((clean_name(&shown), ty));
            }
            let shown = clean_name(name.strip_suffix("_Type").unwrap_or(&name));
            self.function.structures.push(Structure { name: format!("{shown}Data"), fields });
            self.structures.insert(name.clone(), id);
        }
        self.type_of(&name).ok_or_else(|| unsupported(format!("the type {name}")))
    }

    /// Reads a sampler whose settings are in the text. Unity makes such samplers from names like `sampler_LinearClamp`.
    fn fixed_sampler(&mut self) -> Result<()> {
        self.at += 1;
        if !self.eat_name("sampler") {
            return self.skip_statement();
        }
        let name = self.name()?;
        let start = self.at;
        self.skip_statement()?;
        let compares = self.tokens[start..self.at].iter().any(|t| t.name() == Some("compare_func"));
        if &*name != SHADOW_SAMPLER {
            self.add(name.clone(), Variable::new(clean_name(&name), Type::Sampler(compares), Storage::Global), false);
        }
        Ok(())
    }

    /// Reads the function of the program with its parameters.
    fn entry(&mut self) -> Result<()> {
        self.at += 1;
        self.metal.returned = Some(self.name()?);
        self.name()?;
        self.expect("(")?;
        while !self.eat(")") {
            self.parameter()?;
            self.eat(",");
        }
        self.expect("{")?;
        self.finish()
    }

    fn parameter(&mut self) -> Result<()> {
        let (mut is_constant, mut is_read_only) = (false, false);
        while let Some(word) = self.peek().and_then(Token::name) {
            match word {
                "constant" => (is_constant, is_read_only) = (true, true),
                "const" => is_read_only = true,
                "device" | "coherent" | "volatile" => {}
                _ => break,
            }
            self.at += 1;
        }
        let word: Rc<str> = self.peek().and_then(Token::name).unwrap_or_default().into();
        if self.eat_name("sampler") {
            let name = self.name()?;
            self.attributes()?;
            self.add(name.clone(), Variable::new(clean_name(&name), Type::Sampler(false), Storage::Global), false);
            return Ok(());
        }
        if let Some((shape, is_array, is_multisampled, is_depth)) = texture_type(&word) {
            self.at += 1;
            self.expect("<")?;
            let element = self.metal_type()?;
            let mut access: Rc<str> = "sample".into();
            while !self.eat(">") {
                if let Token::Name(word) = self.next()? {
                    access = word;
                }
            }
            let name = self.name()?;
            self.attributes()?;
            let is_writable = access.contains("write");
            let kind = TextureType { shape, is_array, is_multisampled, is_writable, base: base_of(&element) };
            self.add(name.clone(), Variable::new(clean_name(&name), Type::Texture(kind), Storage::Global), is_depth);
            return Ok(());
        }
        if is_constant && self.metal.structures.contains_key(&word) && self.tokens.get(self.at + 1).is_some_and(|t| t.is("&")) {
            self.at += 2;
            let name = self.name()?;
            self.attributes()?;
            return self.constants(name, &word);
        }
        let ty = self.metal_type_or_block(&word)?;
        let Some(ty) = ty else {
            let name = self.name()?;
            self.attributes()?;
            let fields = self.interface(&word, true)?;
            self.metal.blocks.insert(name, fields);
            return Ok(());
        };
        if self.eat("*") {
            let name = self.name()?;
            self.attributes()?;
            let ty = Type::Buffer(Box::new(ty), !is_read_only);
            self.add(name.clone(), Variable::new(clean_name(&name), ty, Storage::Global), false);
            return Ok(());
        }
        let name = self.name()?;
        let attributes = self.attributes()?;
        self.value_of_system(name, ty, &attributes)
    }

    /// Reads a type, or `None` for the structure with the inputs of the program.
    fn metal_type_or_block(&mut self, word: &Rc<str>) -> Result<Option<Type>> {
        let is_block = self.metal.structures.contains_key(word) && self.tokens.get(self.at + 1).is_some_and(|t| t.name().is_some());
        if is_block {
            self.at += 1;
            return Ok(None);
        }
        self.metal_type().map(Some)
    }

    /// Adds the values which the game sets.
    fn constants(&mut self, block: Rc<str>, structure: &str) -> Result<()> {
        let mut meanings = HashMap::new();
        let mut members = Vec::new();
        for (index, member) in self.metal.structures[structure].clone().into_iter().enumerate() {
            let shown = member.name.strip_prefix(UNUSED).unwrap_or(&member.name);
            let (shown, ty, is_flat) = matrix_type(shown, &member.ty).unwrap_or_else(|| (shown.to_owned(), member.ty.clone(), false));
            let id = self.function.add(Variable::new(clean_name(&shown), ty, Storage::Global));
            // The order says enough, the exact places are not known.
            if !member.name.starts_with(UNUSED) {
                members.push((index as i32, id));
            }
            meanings.insert(member.name, Meaning::Variable(id, is_flat));
        }
        if matches!(&*block, "VGlobals" | "FGlobals" | "Globals") {
            self.globals.extend(members);
        } else {
            self.function.groups.push(Group { name: clean_name(&block), members });
        }
        self.metal.blocks.insert(block, meanings);
        Ok(())
    }

    /// Adds the inputs or outputs of the program, which are the fields of a structure.
    fn interface(&mut self, structure: &str, is_input: bool) -> Result<HashMap<Rc<str>, Meaning>> {
        let members = self.metal.structures.get(structure).cloned().ok_or_else(|| Error::new("unknown inputs or outputs"))?;
        let mut result = HashMap::new();
        for Member { name, ty, attributes } in members {
            let is_target = attributes.has("color");
            if is_target && is_input {
                return Err(Error::new("the former content of the target cannot be read in HLSL"));
            }
            if !matches!(ty, Type::Vector(..)) {
                return Err(unsupported("an array or matrix between the programs"));
            }
            let semantic = if attributes.has("position") {
                "SV_POSITION".to_owned()
            } else if attributes.has("depth") {
                match attributes.value("depth").and_then(Token::name) {
                    Some("greater") => "SV_DepthGreaterEqual",
                    Some("less") => "SV_DepthLessEqual",
                    _ => "SV_Depth",
                }
                .to_owned()
            } else if attributes.has("render_target_array_index") {
                "SV_RenderTargetArrayIndex".to_owned()
            } else if attributes.has("point_size") {
                "PSIZE".to_owned()
            } else if attributes.has("sample_mask") {
                "SV_Coverage".to_owned()
            } else if attributes.has("clip_distance") {
                "SV_ClipDistance0".to_owned()
            } else if let (true, Some(Token::Int(number))) = (is_target, attributes.value("color")) {
                format!("SV_Target{number}")
            } else {
                semantic_of(&name)
            };
            let shown = match semantic.strip_prefix("SV_Target") {
                Some("0") => "color".to_owned(),
                Some(number) => format!("color{number}"),
                None if is_input && !self.is_fragment => input_name(&semantic),
                None => clean_name(&semantic.trim_start_matches("SV_").to_lowercase()),
            };
            let mut variable = Variable::new(shown, ty, if is_input { Storage::Input } else { Storage::Output });
            variable.semantic = semantic;
            if self.is_fragment && is_input {
                variable.modifiers = attributes.modifiers();
            }
            let id = self.function.add(variable);
            result.insert(name, Meaning::Variable(id, false));
        }
        Ok(result)
    }

    /// Adds a parameter which the graphics system sets, such as the number of the corner.
    fn value_of_system(&mut self, name: Rc<str>, ty: Type, attributes: &Attributes) -> Result<()> {
        let known = [
            ("vertex_id", "gl_VertexID"),
            ("instance_id", "gl_InstanceID"),
            ("front_facing", "gl_FrontFacing"),
            ("position", "gl_FragCoord"),
            ("sample_id", "gl_SampleID"),
            ("primitive_id", "gl_PrimitiveID"),
        ];
        // In HLSL, the numbers of corners and instances do not contain the first one.
        let value = if attributes.has("base_vertex") || attributes.has("base_instance") {
            Expr::splat(0, base_of(&ty), 1)
        } else {
            let (_, known) =
                known.iter().find(|(word, _)| attributes.has(word)).ok_or_else(|| unsupported(format!("the parameter {name}")))?;
            self.built_in(known)?
        };
        // The program can change it.
        let id = self.add(name.clone(), Variable::new(clean_name(&name), ty, Storage::Local), false);
        let target = self.function.var(id);
        self.assign(target, value);
        Ok(())
    }

    /// Reads the statements which only programs for Metal have, and says whether there was one.
    pub(super) fn metal_statement(&mut self) -> Result<bool> {
        let word = self.peek().and_then(Token::name).unwrap_or_default();
        if word == "discard_fragment" {
            self.at += 1;
            self.expect("(")?;
            self.expect(")")?;
            self.out.push(Stmt::Discard);
        } else if self.metal.returned.as_deref() == Some(word) && self.depth <= 1 {
            let structure: Rc<str> = word.into();
            self.at += 1;
            let name = self.name()?;
            let fields = self.interface(&structure, false)?;
            self.metal.blocks.insert(name, fields);
        } else if word == "return" && self.results.is_empty() {
            self.at += 1;
            if !self.is_next(";") {
                self.name()?;
            }
            self.out.push(Stmt::Return);
        } else if word == "constexpr" {
            self.fixed_sampler()?;
            return Ok(true);
        } else {
            return Ok(false);
        }
        self.expect(";")?;
        Ok(true)
    }

    /// Reads a field of a parameter or of the result, after its name.
    pub(super) fn field_of_block(&mut self, name: &str) -> Result<(Expr, bool)> {
        self.expect(".")?;
        let field = self.name()?;
        match self.metal.blocks[name].get(&field) {
            Some(Meaning::Variable(id, is_flat)) => Ok((self.function.var(*id), *is_flat)),
            Some(Meaning::Value(value)) => Ok((value.clone(), false)),
            None => Err(Error::new(format!("unknown field {field}"))),
        }
    }

    /// Reads a call of a function which GLSL does not have or which has another name there, after its name.
    pub(super) fn metal_call(&mut self, name: &str) -> Result<Expr> {
        if name == "as_type" {
            self.expect("<")?;
            let ty = self.metal_type()?;
            self.expect(">")?;
            self.expect("(")?;
            let mut arguments = self.arguments()?;
            let value = arguments.pop().filter(|value| value.size() == ty.size() && arguments.is_empty());
            let value = value.ok_or_else(|| unsupported("the bits of a value of another size"))?;
            return Ok(value.with_bits_of(base_of(&ty)));
        }
        let known = RENAMED.iter().find(|(own, _)| *own == name).map_or(name, |(_, known)| known);
        self.expect("(")?;
        let mut arguments = self.arguments()?;
        let wrong = || Error::new(format!("wrong values for the function {name}"));
        let result = match (known, arguments.len()) {
            ("saturate", 1) => {
                arguments.extend([Expr::number(0.0), Expr::number(1.0)]);
                function("clamp", arguments)?
            }
            ("select", 3) => {
                let (condition, yes, no) = (arguments.remove(2), arguments.remove(1), arguments.remove(0));
                let size = yes.size().max(no.size());
                if size == 0 || condition.size() != 1 && condition.size() != size {
                    return Err(wrong());
                }
                let base = no.base();
                Expr::select(fitted(condition, Base::Bool), fitted(yes, base).widened(size), no.widened(size))
            }
            // The width and the first bit come first.
            ("bitFieldExtractU" | "bitFieldExtractI", 3) => {
                arguments.reverse();
                let base = if known.ends_with('U') { Base::UInt } else { Base::Int };
                arguments[0] = fitted(arguments[0].clone(), base);
                function("bitfieldExtract", arguments)?
            }
            ("bitFieldInsert", 4) => {
                arguments.reverse();
                function("bitfieldInsert", arguments)?
            }
            ("saturate" | "select" | "bitFieldExtractU" | "bitFieldExtractI" | "bitFieldInsert", _) => return Err(wrong()),
            _ => function(known, arguments)?,
        };
        Ok(result)
    }

    /// Reads a call of a method of a texture, after its name.
    pub(super) fn metal_method(&mut self, texture: Expr, name: &str, is_depth: bool) -> Result<Expr> {
        let Type::Texture(kind) = texture.ty else { return Err(Error::new("a texture is missing")) };
        self.expect("(")?;
        let (mut values, mut options, mut component) = (Vec::new(), Vec::new(), 0);
        while !self.eat(")") {
            let is_call = self.tokens.get(self.at + 1).is_some_and(|t| t.is("("));
            match self.peek().and_then(Token::name) {
                Some("level" | "bias" | "gradient2d" | "gradient3d" | "gradientcube") if is_call => {
                    let option = self.name()?;
                    self.at += 1;
                    options.push((option, self.arguments()?));
                }
                Some("component") => {
                    self.at += 1;
                    self.expect(":")?;
                    self.expect(":")?;
                    component = "xyzw".find(&*self.name()?).ok_or_else(|| Error::new("an unknown component"))?;
                }
                Some(SHADOW_SAMPLER) => {
                    self.at += 1;
                    values.push(self.sampler(&texture, true)?);
                }
                _ => values.push(self.expression()?),
            }
            if !self.is_next(")") {
                self.expect(",")?;
            }
        }
        let method = |name, arguments, ty| Expr::new(Kind::Method(Box::new(texture.clone()), name, arguments), ty);
        let ty = Type::Vector(kind.base, 4);
        let result = |value: Expr| if is_depth { value.component(0) } else { value };
        let mut values = values.into_iter();
        let missing = || Error::new("a value of a sample is missing");
        if let Some(index) =
            ["get_width", "get_height", "get_depth", "get_array_size", "get_num_mip_levels"].iter().position(|n| *n == name)
        {
            let level = values.next().unwrap_or(Expr::int(0));
            return Ok(method("size", vec![fitted(level, Base::UInt)], Type::Vector(Base::UInt, 4)).component([0, 1, 2, 2, 3][index]));
        }
        // The place, with the number of the texture in an array
        let size = kind.coordinates() - u8::from(kind.is_array);
        let place = |values: &mut dyn Iterator<Item = Expr>, base: Base| -> Result<Expr> {
            let place = fitted(values.next().ok_or_else(missing)?, base);
            if place.size() < size {
                return Err(Error::new("a place in a texture of the wrong size"));
            }
            let all: Vec<u8> = (0..size).collect();
            let mut parts = vec![place.swizzled(&all)];
            if kind.is_array {
                let mut index = values.next().ok_or_else(missing)?;
                // HLSL rounds the number of the texture itself.
                if let (Kind::Call("round", inner), Base::Float) = (&index.kind, base) {
                    index = inner[0].clone();
                }
                parts.push(fitted(index, base));
            }
            Ok(if parts.len() == 1 { parts.remove(0) } else { Expr::construct(parts, base) })
        };
        match name {
            "read" if kind.is_writable => {
                let place = place(&mut values, Base::Int)?;
                return Ok(Expr::new(Kind::Index(Box::new(texture.clone()), Box::new(place)), ty));
            }
            "read" => {
                let place = place(&mut values, Base::Int)?;
                let next = values.next().map(|v| fitted(v, Base::Int));
                let arguments = if kind.is_multisampled {
                    vec![place, next.ok_or_else(missing)?]
                } else if kind.shape == Shape::Buffer {
                    vec![place]
                } else {
                    vec![Expr::construct(vec![place, next.unwrap_or(Expr::int(0))], Base::Int)]
                };
                return Ok(result(method("Load", arguments, ty)));
            }
            "write" => {
                let value = values.next().ok_or_else(missing)?;
                let place = place(&mut values, Base::Int)?;
                let target = Expr::new(Kind::Index(Box::new(texture.clone()), Box::new(place)), ty);
                self.assign(target.clone(), value);
                return Ok(target);
            }
            _ => {}
        }
        let compares = name.ends_with("_compare");
        let mut sampler = values.next().ok_or_else(missing)?;
        if let (Kind::Var(id), true) = (&sampler.kind, compares) {
            self.function.variables[*id].ty = Type::Sampler(true);
            sampler.ty = Type::Sampler(true);
        }
        if !matches!(sampler.ty, Type::Sampler(_)) {
            return Err(Error::new("a sampler is missing"));
        }
        let mut arguments = vec![sampler, place(&mut values, Base::Float)?];
        if compares {
            arguments.push(values.next().ok_or_else(missing)?);
        }
        let mut options = options.into_iter();
        let option = options.next();
        let function = match (name, option.as_ref().map(|(name, values)| (&**name, values.len()))) {
            ("sample", None) => "Sample",
            ("sample", Some(("level", 1))) => "SampleLevel",
            ("sample", Some(("bias", 1))) => "SampleBias",
            ("sample", Some((option, 2))) if option.starts_with("gradient") => "SampleGrad",
            ("sample_compare", None) => "SampleCmp",
            // Unity uses no other level.
            ("sample_compare", Some(("level", 1))) => "SampleCmpLevelZero",
            ("gather", None) => ["GatherRed", "GatherGreen", "GatherBlue", "GatherAlpha"][component],
            ("gather_compare", None) => "GatherCmp",
            _ => return Err(unsupported(format!("the function {name} with these values"))),
        };
        if function != "SampleCmpLevelZero" {
            arguments.extend(option.into_iter().flat_map(|o| o.1));
        }
        if options.next().is_some() {
            return Err(unsupported("a sample with several options"));
        }
        // The offset is the last value.
        arguments.extend(values);
        Ok(match name {
            "sample_compare" => method(function, arguments, Type::FLOAT),
            "sample" => result(method(function, arguments, ty)),
            _ => method(function, arguments, ty),
        })
    }
}
