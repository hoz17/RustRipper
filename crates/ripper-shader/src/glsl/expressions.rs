//! Reads the expressions of GLSL, and replaces its functions by the ones of HLSL.

use ripper_io::{Error, Result};

use super::tokens::Token;
use super::{Meaning, Reader, metal, unsupported};
use crate::ir::*;
use crate::vulkan::split_index;

/// The operator with this sign, and how strongly it binds
pub fn operator(sign: &str) -> Option<(Binary, u8)> {
    use Binary::*;
    [
        Multiply,
        Divide,
        Remainder,
        Add,
        Subtract,
        ShiftLeft,
        ShiftRight,
        Less,
        LessEqual,
        Greater,
        GreaterEqual,
        Equal,
        NotEqual,
        BitAnd,
        BitXor,
        BitOr,
        And,
        Or,
    ]
    .into_iter()
    .find(|op| op.text().0 == sign)
    .map(|op| (op, op.text().1))
}

/// Converts a value as `int(x)` does.
pub fn fitted(value: Expr, base: Base) -> Expr {
    let (from, size) = (value.base(), value.size());
    if from == base || size == 0 {
        return value;
    }
    let one = if base == Base::Float { 1.0f32.to_bits() } else { 1 };
    if let Kind::Number(bits) = &value.kind {
        let converted = bits.iter().map(|&bits| match (from, base) {
            (_, Base::Bool) => (if from == Base::Float { f32::from_bits(bits) != 0.0 } else { bits != 0 }).into(),
            (Base::Bool, _) => bits * one,
            (Base::Float, Base::Int) => f32::from_bits(bits) as i32 as u32,
            (Base::Float, _) => f32::from_bits(bits) as u32,
            (Base::Int, Base::Float) => (bits as i32 as f32).to_bits(),
            (_, Base::Float) => (bits as f32).to_bits(),
            _ => bits,
        });
        return Expr::new(Kind::Number(converted.collect()), Type::Vector(base, size));
    }
    match (from, base) {
        (_, Base::Bool) => Expr::binary(Binary::NotEqual, value, Expr::splat(0, from, size)),
        (Base::Bool, _) => Expr::select(value, Expr::splat(one, base, size), Expr::splat(0, base, size)),
        (Base::Float, _) | (_, Base::Float) => value.converted(base),
        _ => value.with_bits_of(base),
    }
}

/// Calculates with two values, which can be matrices.
pub fn calculated(op: Binary, left: Expr, right: Expr) -> Result<Expr> {
    let (first, second) = (left.clone(), right.clone());
    let product = |ty| Ok(Expr::call("mul", vec![first, second], ty));
    match (op, &left.ty, &right.ty) {
        (_, Type::Vector(a, first), Type::Vector(b, second)) => {
            if first != second && *first != 1 && *second != 1 {
                return Err(Error::new("values of different sizes"));
            }
            // Only programs for computers mix the types.
            let base = match (*a, *b) {
                (a, _) if matches!(op, Binary::ShiftLeft | Binary::ShiftRight) => return Ok(Expr::binary(op, left, fitted(right, a))),
                (a, b) if a == b => a,
                (Base::Float, _) | (_, Base::Float) => Base::Float,
                _ => Base::UInt,
            };
            Ok(Expr::binary(op, fitted(left, base), fitted(right, base)))
        }
        (Binary::Multiply, Type::Matrix { rows, columns }, Type::Vector(Base::Float, size)) if size == columns => {
            product(Type::floats(*rows))
        }
        (Binary::Multiply, Type::Vector(Base::Float, size), Type::Matrix { rows, columns }) if size == rows => {
            product(Type::floats(*columns))
        }
        (Binary::Multiply, Type::Matrix { rows, columns }, Type::Matrix { rows: middle, columns: last }) if columns == middle => {
            product(Type::Matrix { rows: *rows, columns: *last })
        }
        _ => Err(unsupported("this calculation with a matrix")),
    }
}

/// The components with these names
fn components(names: &str) -> Option<Vec<u8>> {
    let all = ["xyzw", "rgba", "stpq"].into_iter().find(|all| names.chars().all(|c| all.contains(c)))?;
    let found: Vec<u8> = names.chars().filter_map(|c| all.find(c).map(|at| at as u8)).collect();
    (1..=4).contains(&found.len()).then_some(found)
}

impl Reader {
    /// Reads a value which ends before a comma.
    pub fn assigned(&mut self) -> Result<Expr> {
        self.expression()
    }

    pub fn expression(&mut self) -> Result<Expr> {
        self.enter()?;
        let condition = self.binary(0)?;
        let result = if self.eat("?") {
            let yes = self.expression()?;
            self.expect(":")?;
            let no = self.expression()?;
            if yes.size() == 0 || yes.size() != no.size() {
                return Err(unsupported("a choice between these values"));
            }
            let base = if yes.base() == Base::Float || no.base() == Base::Float { Base::Float } else { yes.base() };
            Expr::select(condition, fitted(yes, base), fitted(no, base))
        } else {
            condition
        };
        self.depth -= 1;
        Ok(result)
    }

    fn binary(&mut self, level: u8) -> Result<Expr> {
        let mut left = self.unary()?;
        while let Some(Token::Sign(sign)) = self.peek() {
            let found = if *sign == "^^" { Some((Binary::NotEqual, 3)) } else { operator(sign) };
            let Some((op, own)) = found.filter(|(_, own)| *own > level) else { break };
            self.at += 1;
            let right = self.binary(own)?;
            left = calculated(op, left, right)?;
        }
        Ok(left)
    }

    pub fn unary(&mut self) -> Result<Expr> {
        self.enter()?;
        let op = [("-", Some(Unary::Negate)), ("!", Some(Unary::Not)), ("~", Some(Unary::Invert)), ("+", None)]
            .into_iter()
            .find(|(sign, _)| self.is_next(sign))
            .map(|(_, op)| op);
        let result = match op {
            Some(op) => {
                self.at += 1;
                let value = self.unary()?;
                match (op, &value.kind) {
                    (None, _) => value,
                    (Some(Unary::Negate), Kind::Number(bits)) => {
                        let negated = |b: &u32| if value.base() == Base::Float { b ^ 1 << 31 } else { b.wrapping_neg() };
                        Expr::new(Kind::Number(bits.iter().map(negated).collect()), value.ty.clone())
                    }
                    (Some(Unary::Not), _) => crate::simplify::negated(value),
                    (Some(op), _) => Expr::unary(op, value),
                }
            }
            None => self.postfix()?,
        };
        self.depth -= 1;
        Ok(result)
    }

    /// Reads a value with its fields, components and elements.
    fn postfix(&mut self) -> Result<Expr> {
        let (mut value, mut is_flat) = self.primary()?;
        loop {
            if self.eat("[") {
                let index = fitted(self.expression()?, Base::Int);
                self.expect("]")?;
                value = match &value.ty {
                    Type::Array(matrix, _) if is_flat => {
                        let Type::Matrix { columns, .. } = **matrix else { return Err(Error::new("a matrix is missing")) };
                        let (matrix, column) = split_index(index, columns.into());
                        value.index(matrix).index(column)
                    }
                    ty if ty.element().is_some() => value.index(index),
                    _ => return Err(Error::new("an index of something that has no elements")),
                };
                is_flat = false;
            } else if self.eat(".") {
                let name = self.name()?;
                if matches!(value.ty, Type::Texture(_)) && self.is_next("(") {
                    value = self.metal_method(value, &name, is_flat)?;
                    is_flat = false;
                    continue;
                }
                if let Type::Struct(id) = value.ty {
                    let shown = name.strip_prefix(super::UNUSED).unwrap_or(&name);
                    let shown = super::matrix_name(shown).map_or(shown, |m| m.2);
                    let index = self.function.structures[id].fields.iter().position(|f| f.0 == shown);
                    let index = index.ok_or_else(|| Error::new(format!("unknown field {name}")))?;
                    is_flat = self.flat_fields.contains(&(id, index));
                    value = self.function.field(value, index);
                    continue;
                }
                if &*name == "length" && self.eat("(") {
                    self.expect(")")?;
                    let Type::Array(_, length) = value.ty else { return Err(unsupported("the length of a buffer")) };
                    value = Expr::int(length as i32);
                    continue;
                }
                let wanted = components(&name).filter(|c| c.iter().all(|&c| c < value.size()));
                value = value.swizzled(&wanted.ok_or_else(|| Error::new(format!("unknown components {name}")))?);
            } else {
                return Ok(value);
            }
        }
    }

    pub fn arguments(&mut self) -> Result<Vec<Expr>> {
        let mut result = Vec::new();
        while !self.eat(")") {
            if self.eat_name("void") {
                continue;
            }
            result.push(self.expression()?);
            if !self.is_next(")") {
                self.expect(",")?;
            }
        }
        Ok(result)
    }

    fn primary(&mut self) -> Result<(Expr, bool)> {
        let value = match self.next()? {
            Token::Float(value) => Expr::number(value),
            Token::Int(value) => Expr::int(value as i32),
            Token::UInt(value) => Expr::splat(value, Base::UInt, 1),
            Token::Sign("(") => {
                let value = self.expression()?;
                self.expect(")")?;
                value
            }
            Token::Name(name) if self.is_metal && self.metal.has_block(&name) => return self.field_of_block(&name),
            Token::Name(name) if self.is_metal && metal::is_known(&name) => self.metal_call(&name)?,
            Token::Name(name) => match &*name {
                "true" | "false" => Expr::splat(u32::from(&*name == "true"), Base::Bool, 1),
                _ if self.is_next("(") => {
                    self.at += 1;
                    self.call(&name)?
                }
                _ => match self.scopes.iter().rev().find_map(|scope| scope.get(&name)).cloned() {
                    Some(Meaning::Variable(id, is_flat)) => return Ok((self.function.var(id), is_flat)),
                    Some(Meaning::Value(value)) => value,
                    None => self.built_in(&name)?,
                },
            },
            other => return Err(Error::new(format!("{other:?} instead of a value"))),
        };
        Ok((value, false))
    }

    /// The values which every program has
    pub(super) fn built_in(&mut self, name: &str) -> Result<Expr> {
        let (shown, semantic, ty, is_output) = match name {
            "gl_Position" if !self.is_fragment => ("position", "SV_POSITION", Type::floats(4), true),
            "gl_PointSize" => ("pointSize", "PSIZE", Type::FLOAT, true),
            "gl_Layer" => ("layer", "SV_RenderTargetArrayIndex", Type::Vector(Base::UInt, 1), !self.is_fragment),
            "gl_FragCoord" => ("position", "SV_POSITION", Type::floats(4), false),
            "gl_FragDepth" | "gl_FragDepthEXT" => ("depth", "SV_Depth", Type::FLOAT, true),
            "gl_FragColor" => ("color", "SV_Target0", Type::floats(4), true),
            "gl_FrontFacing" => ("isFrontFace", "SV_IsFrontFace", Type::BOOL, false),
            "gl_VertexID" | "gl_VertexIndex" => ("vertexID", "SV_VertexID", Type::Vector(Base::UInt, 1), false),
            "gl_InstanceID" | "gl_InstanceIndex" => ("instanceID", "SV_InstanceID", Type::Vector(Base::UInt, 1), false),
            "gl_SampleID" => ("sampleIndex", "SV_SampleIndex", Type::Vector(Base::UInt, 1), false),
            "gl_PrimitiveID" => ("primitiveID", "SV_PrimitiveID", Type::Vector(Base::UInt, 1), false),
            _ => return Err(Error::new(format!("unknown name {name}"))),
        };
        let mut variable = Variable::new(shown, ty, if is_output { Storage::Output } else { Storage::Input });
        variable.semantic = semantic.to_owned();
        let id = self.function.add(variable);
        let value = self.function.var(id);
        let value = match name {
            // OpenGL has the reciprocal.
            "gl_FragCoord" => {
                let depth = Expr::binary(Binary::Divide, Expr::number(1.0), value.component(3));
                Expr::construct(vec![value.swizzled(&[0, 1, 2]), depth], Base::Float)
            }
            _ if !is_output && value.base() == Base::UInt => value.with_bits_of(Base::Int),
            _ => value,
        };
        self.scopes[0].insert(name.into(), if is_output { Meaning::Variable(id, false) } else { Meaning::Value(value.clone()) });
        Ok(value)
    }

    fn call(&mut self, name: &str) -> Result<Expr> {
        // Textures for comparisons are only known by the names of their variables.
        let compares = match (self.peek(), self.tokens.get(self.at + 1)) {
            (Some(Token::Name(texture)), Some(next)) if next.is(",") => {
                matches!(self.scopes[0].get(texture), Some(Meaning::Variable(_, true)))
            }
            _ => false,
        };
        let arguments = self.arguments()?;
        if let Some(ty) = self.type_of(name) {
            return constructed(ty, arguments);
        }
        if self.functions.contains_key(name) {
            return self.call_own(name, arguments);
        }
        if matches!(arguments.first(), Some(Expr { ty: Type::Texture(_), .. })) {
            return self.sample(name, arguments, compares);
        }
        function(name, arguments)
    }

    /// The sampler for a texture
    pub(super) fn sampler(&mut self, texture: &Expr, compares: bool) -> Result<Expr> {
        let Kind::Var(id) = texture.kind else { return Err(unsupported("an array of textures")) };
        if let Some(&(sampler, own)) = self.samplers.get(&id)
            && own == compares
        {
            return Ok(self.function.var(sampler));
        }
        // Unity finds settings such as the comparison in the names of additional samplers.
        let is_second = self.samplers.contains_key(&id);
        let name = if is_second && compares {
            "sampler_LinearClampCompare".to_owned()
        } else {
            format!("sampler{}{}", self.function.variables[id].name, if is_second { "_LinearClamp" } else { "" })
        };
        let known = self.function.variables.iter().position(|v| v.name == name);
        let sampler = known.unwrap_or_else(|| self.function.add(Variable::new(name, Type::Sampler(compares), Storage::Global)));
        self.samplers.entry(id).or_insert((sampler, compares));
        Ok(self.function.var(sampler))
    }

    fn sample(&mut self, name: &str, mut arguments: Vec<Expr>, compares: bool) -> Result<Expr> {
        let texture = arguments.remove(0);
        let Type::Texture(kind) = texture.ty else { return Err(Error::new("a texture is missing")) };
        let method = |name, arguments, ty| Expr::new(Kind::Method(Box::new(texture.clone()), name, arguments), ty);
        let ty = Type::Vector(kind.base, 4);
        let count = kind.coordinates();
        let mut arguments = arguments.into_iter();
        let mut next = || arguments.next().ok_or_else(|| Error::new("a value of a sample is missing"));
        if name == "textureSize" {
            let level = if kind.is_multisampled || kind.shape == Shape::Buffer { Expr::int(0) } else { next()? };
            let size = match kind.shape {
                Shape::Cube => 2 + u8::from(kind.is_array),
                _ => count,
            };
            let size = &[0, 1, 2][..size.min(3) as usize];
            return Ok(method("size", vec![fitted(level, Base::UInt)], Type::Vector(Base::UInt, 4)).swizzled(size).with_bits_of(Base::Int));
        }
        let place = next()?;
        if matches!(name, "texelFetch" | "texelFetchOffset") {
            let mut result = vec![place];
            if kind.is_multisampled {
                result.push(next()?);
            } else if kind.shape != Shape::Buffer {
                result = vec![Expr::construct(vec![result.remove(0), next()?], Base::Int)];
            }
            if name.ends_with("Offset") {
                result.push(next()?);
            }
            return Ok(method("Load", result, ty));
        }
        let sampler = self.sampler(&texture, compares)?;
        let all: Vec<u8> = (0..place.size()).collect();
        if place.base() != Base::Float || place.size() < count + u8::from(compares && !name.starts_with("textureGather")) {
            return Err(Error::new("a place in a texture of the wrong size"));
        }
        let mut result = vec![sampler, place.clone().swizzled(&all[..count as usize])];
        if compares && !name.starts_with("textureGather") {
            // The number for the comparison is the last part of the place.
            result.push(place.component(count));
            let function = match name {
                "texture" | "textureOffset" => "SampleCmp",
                "textureLod" | "textureLodOffset" => {
                    next()?;
                    "SampleCmpLevelZero"
                }
                _ => return Err(unsupported(format!("the function {name} with a comparison"))),
            };
            if name.ends_with("Offset") {
                result.push(next()?);
            }
            return Ok(method(function, result, Type::FLOAT));
        }
        let (function, more) = match name {
            "texture" | "texture2D" | "textureCube" | "texture3D" | "texture2DArray" => ("Sample", 0),
            "textureOffset" => ("Sample", 1),
            "textureLod" | "texture2DLod" | "texture2DLodEXT" | "textureCubeLod" | "textureCubeLodEXT" => ("SampleLevel", 1),
            "textureLodOffset" => ("SampleLevel", 2),
            "textureGrad" | "texture2DGradEXT" | "textureCubeGradEXT" => ("SampleGrad", 2),
            "textureGradOffset" => ("SampleGrad", 3),
            "textureGather" if compares => ("GatherCmp", 1),
            "textureGatherOffset" if compares => ("GatherCmp", 2),
            "textureGather" => ("GatherRed", 0),
            "textureGatherOffset" => ("GatherRed", 1),
            _ => return Err(unsupported(format!("the function {name}"))),
        };
        for _ in 0..more {
            result.push(next()?);
        }
        let function = match (function, arguments.next()) {
            (function, None) => function,
            ("Sample", Some(bias)) => {
                // The offset is the last value in HLSL.
                result.insert(2, bias);
                "SampleBias"
            }
            ("GatherRed", Some(Expr { kind: Kind::Number(component), .. })) => {
                ["GatherRed", "GatherGreen", "GatherBlue", "GatherAlpha"][component[0] as usize & 3]
            }
            _ => return Err(Error::new("too many values for a sample")),
        };
        Ok(method(function, result, ty))
    }
}

/// Makes a value of a type from others.
fn constructed(ty: Type, mut arguments: Vec<Expr>) -> Result<Expr> {
    let Type::Vector(base, size) = ty else {
        return Err(unsupported("a matrix or structure made of single values"));
    };
    if arguments.is_empty() || arguments.iter().any(|a| a.size() == 0) {
        return Err(unsupported("a vector made of these values"));
    }
    if arguments.len() == 1 {
        let value = arguments.remove(0);
        if value.size() == 1 {
            return Ok(fitted(value, base).widened(size));
        }
        arguments.push(value);
    }
    let (mut parts, mut left) = (Vec::new(), size);
    for argument in arguments {
        let used = argument.size().min(left);
        if used > 0 {
            let all: Vec<u8> = (0..used).collect();
            parts.push(fitted(argument.swizzled(&all), base));
        }
        left -= used;
    }
    if left > 0 {
        return Err(Error::new("a vector has too few values"));
    }
    Ok(Expr::construct(parts, base))
}

/// The functions of GLSL which have no texture
pub fn function(name: &str, mut arguments: Vec<Expr>) -> Result<Expr> {
    use Base::{Bool, Float, Int, UInt};
    let wrong = || Error::new(format!("wrong values for the function {name}"));
    let size = arguments.iter().map(Expr::size).max().unwrap_or_default();
    if size == 0 || arguments.iter().any(|a| a.size() == 0) {
        return match (name, &arguments[..]) {
            ("transpose", [Expr { ty: Type::Matrix { rows, columns }, .. }]) => {
                let ty = Type::Matrix { rows: *columns, columns: *rows };
                Ok(Expr::call("transpose", arguments, ty))
            }
            _ => Err(unsupported(format!("the function {name} with these values"))),
        };
    }
    let base = arguments[0].base();
    let same = Type::Vector(base, size);
    // Functions which only have another name, and the number of their values
    let known = match name {
        "radians" | "degrees" | "sin" | "cos" | "tan" | "asin" | "acos" | "sinh" | "cosh" | "tanh" | "exp" | "log" | "exp2" | "log2"
        | "sqrt" | "abs" | "sign" | "floor" | "trunc" | "round" | "ceil" | "fwidth" => Some((name, 1)),
        "atan" => Some(if arguments.len() == 2 { ("atan2", 2) } else { ("atan", 1) }),
        "inversesqrt" => Some(("rsqrt", 1)),
        "roundEven" => Some(("round", 1)),
        "fract" => Some(("frac", 1)),
        "dFdx" => Some(("ddx", 1)),
        "dFdy" => Some(("ddy", 1)),
        "pow" | "min" | "max" | "step" => Some((name, 2)),
        "clamp" | "smoothstep" => Some((name, 3)),
        "mix" if arguments.last().is_some_and(|a| a.base() != Bool) => Some(("lerp", 3)),
        _ => None,
    };
    if let Some((name, count)) = known {
        if arguments.len() != count {
            return Err(wrong());
        }
        const NAMES: [&str; 35] = [
            "radians",
            "degrees",
            "sin",
            "cos",
            "tan",
            "asin",
            "acos",
            "sinh",
            "cosh",
            "tanh",
            "exp",
            "log",
            "exp2",
            "log2",
            "sqrt",
            "abs",
            "sign",
            "floor",
            "trunc",
            "round",
            "ceil",
            "fwidth",
            "atan",
            "atan2",
            "rsqrt",
            "frac",
            "ddx",
            "ddy",
            "pow",
            "min",
            "max",
            "step",
            "clamp",
            "smoothstep",
            "lerp",
        ];
        let name = NAMES.into_iter().find(|n| *n == name).ok_or_else(wrong)?;
        let arguments = arguments.into_iter().map(|a| fitted(a, base).widened(size)).collect();
        return Ok(Expr::call(name, arguments, same));
    }
    if let Some(op) = match name {
        "lessThan" => Some(Binary::Less),
        "lessThanEqual" => Some(Binary::LessEqual),
        "greaterThan" => Some(Binary::Greater),
        "greaterThanEqual" => Some(Binary::GreaterEqual),
        "equal" => Some(Binary::Equal),
        "notEqual" => Some(Binary::NotEqual),
        _ => None,
    } {
        let [left, right] = <[Expr; 2]>::try_from(arguments).map_err(|_| wrong())?;
        return calculated(op, left, right);
    }
    let mut next = || if arguments.is_empty() { Err(wrong()) } else { Ok(arguments.remove(0)) };
    let first = next()?;
    let shift = |value: Expr, base| fitted(value, base).widened(size);
    Ok(match name {
        "not" => crate::simplify::negated(first),
        "any" => Expr::call("any", vec![first], Type::BOOL),
        "all" => Expr::call("all", vec![first], Type::BOOL),
        "mix" => {
            let second = next()?;
            Expr::select(next()?, second, first)
        }
        "mod" => {
            let divisor = next()?.widened(size);
            let whole = Expr::call("floor", vec![Expr::binary(Binary::Divide, first.clone(), divisor.clone())], same);
            Expr::binary(Binary::Subtract, first, Expr::binary(Binary::Multiply, divisor, whole))
        }
        "fma" => Expr::binary(Binary::Add, Expr::binary(Binary::Multiply, first, next()?), next()?),
        "dot" => Expr::call("dot", vec![first, next()?], Type::FLOAT),
        "distance" => Expr::call("distance", vec![first, next()?], Type::FLOAT),
        "length" => Expr::call("length", vec![first], Type::FLOAT),
        "normalize" => Expr::call("normalize", vec![first], same),
        "cross" => Expr::call("cross", vec![first, next()?], same),
        "reflect" => Expr::call("reflect", vec![first, next()?], same),
        "isnan" => Expr::call("isnan", vec![first], Type::Vector(Bool, size)),
        "isinf" => Expr::call("isinf", vec![first], Type::Vector(Bool, size)),
        "floatBitsToInt" => first.with_bits_of(Int),
        "floatBitsToUint" => first.with_bits_of(UInt),
        "intBitsToFloat" | "uintBitsToFloat" => first.with_bits_of(Float),
        "bitCount" => Expr::call("countbits", vec![first.with_bits_of(UInt)], Type::Vector(UInt, size)).with_bits_of(Int),
        "bitfieldReverse" => Expr::call("reversebits", vec![first.with_bits_of(UInt)], Type::Vector(UInt, size)).with_bits_of(base),
        "findLSB" => Expr::call("firstbitlow", vec![first.with_bits_of(UInt)], Type::Vector(UInt, size)).with_bits_of(Int),
        "findMSB" => Expr::call("firstbithigh", vec![first], same).with_bits_of(Int),
        "bitfieldExtract" => {
            let (start, count) = (shift(next()?, base), shift(next()?, base));
            if base == UInt {
                Expr::binary(Binary::BitAnd, Expr::binary(Binary::ShiftRight, first, start), lowest(count))
            } else {
                // The bits go to the upper end and back, so the highest one becomes the sign.
                let above = Expr::binary(Binary::Subtract, Expr::splat(32, base, size), count);
                let left = Expr::binary(Binary::Subtract, above.clone(), start);
                Expr::binary(Binary::ShiftRight, Expr::binary(Binary::ShiftLeft, first, left), above)
            }
        }
        "bitfieldInsert" => {
            let (inserted, start, count) = (next()?, shift(next()?, base), shift(next()?, base));
            let bits = Expr::binary(Binary::ShiftLeft, lowest(count), start.clone());
            let inserted = Expr::binary(Binary::BitAnd, Expr::binary(Binary::ShiftLeft, inserted, start), bits.clone());
            Expr::binary(Binary::BitOr, inserted, Expr::binary(Binary::BitAnd, first, Expr::unary(Unary::Invert, bits)))
        }
        "packHalf2x16" => {
            let half = |component| Expr::call("f32tof16", vec![first.component(component)], Type::Vector(UInt, 1));
            Expr::binary(Binary::BitOr, half(0), Expr::binary(Binary::ShiftLeft, half(1), Expr::splat(16, UInt, 1)))
        }
        "unpackHalf2x16" => {
            let half = |bits| Expr::call("f16tof32", vec![bits], Type::FLOAT);
            let upper = Expr::binary(Binary::ShiftRight, first.clone(), Expr::splat(16, UInt, 1));
            Expr::construct(vec![half(first), half(upper)], Float)
        }
        _ => return Err(unsupported(format!("the function {name}"))),
    })
}

/// A number whose lowest bits are set
fn lowest(count: Expr) -> Expr {
    let one = Expr::splat(1, count.base(), count.size());
    Expr::binary(Binary::Subtract, Expr::binary(Binary::ShiftLeft, one.clone(), count), one)
}
