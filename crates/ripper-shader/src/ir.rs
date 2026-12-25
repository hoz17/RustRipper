//! The form in which programs are changed before they are written: statements with typed expressions.
//!
//! The programs for all graphics systems are read into this form, so that everything which makes them readable is needed once.

/// The kind of a number
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Base {
    Float,
    Int,
    UInt,
    Bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    /// A vector with up to four components. One component is a number.
    Vector(Base, u8),
    /// A matrix of floating point numbers. An index gives a column, as in the compiled programs.
    Matrix {
        rows: u8,
        columns: u8,
    },
    /// An array and its length, or 0 if that is not known
    Array(Box<Type>, u32),
    /// The number of a structure in the program
    Struct(usize),
    Texture(TextureType),
    /// Whether the sampler compares
    Sampler(bool),
    /// A buffer of elements, and whether it can be written
    Buffer(Box<Type>, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureType {
    pub shape: Shape,
    pub is_array: bool,
    pub is_multisampled: bool,
    pub is_writable: bool,
    pub base: Base,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Line,
    Plane,
    Volume,
    Cube,
    Buffer,
}

impl TextureType {
    /// The number of components of a place in the texture
    pub fn coordinates(&self) -> u8 {
        let shape = match self.shape {
            Shape::Line | Shape::Buffer => 1,
            Shape::Plane => 2,
            Shape::Volume | Shape::Cube => 3,
        };
        shape + self.is_array as u8
    }
}

impl Type {
    pub const FLOAT: Type = Type::Vector(Base::Float, 1);
    pub const BOOL: Type = Type::Vector(Base::Bool, 1);

    pub fn floats(size: u8) -> Type {
        Type::Vector(Base::Float, size)
    }

    /// The number of components of a vector, or 0
    pub fn size(&self) -> u8 {
        if let Type::Vector(_, size) = self { *size } else { 0 }
    }

    pub fn base(&self) -> Option<Base> {
        if let Type::Vector(base, _) = self { Some(*base) } else { None }
    }

    /// The type of the elements which an index gives
    pub fn element(&self) -> Option<Type> {
        match self {
            Type::Vector(base, _) => Some(Type::Vector(*base, 1)),
            Type::Matrix { rows, .. } => Some(Type::floats(*rows)),
            Type::Array(element, _) | Type::Buffer(element, _) => Some((**element).clone()),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unary {
    Negate,
    /// `!` of a truth value
    Not,
    /// `~` of a whole number
    Invert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binary {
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
}

impl Binary {
    /// The text and how strongly it binds
    pub fn text(self) -> (&'static str, u8) {
        match self {
            Binary::Multiply => ("*", 11),
            Binary::Divide => ("/", 11),
            Binary::Remainder => ("%", 11),
            Binary::Add => ("+", 10),
            Binary::Subtract => ("-", 10),
            Binary::ShiftLeft => ("<<", 9),
            Binary::ShiftRight => (">>", 9),
            Binary::Less => ("<", 8),
            Binary::LessEqual => ("<=", 8),
            Binary::Greater => (">", 8),
            Binary::GreaterEqual => (">=", 8),
            Binary::Equal => ("==", 7),
            Binary::NotEqual => ("!=", 7),
            Binary::BitAnd => ("&", 6),
            Binary::BitXor => ("^", 5),
            Binary::BitOr => ("|", 4),
            Binary::And => ("&&", 3),
            Binary::Or => ("||", 2),
        }
    }

    pub fn is_comparison(self) -> bool {
        matches!(self.text().1, 7 | 8)
    }

    /// The comparison which is true if this one is not. This is not right for numbers which are not a number.
    pub fn opposite(self) -> Option<Binary> {
        Some(match self {
            Binary::Less => Binary::GreaterEqual,
            Binary::LessEqual => Binary::Greater,
            Binary::Greater => Binary::LessEqual,
            Binary::GreaterEqual => Binary::Less,
            Binary::Equal => Binary::NotEqual,
            Binary::NotEqual => Binary::Equal,
            _ => return None,
        })
    }
}

pub type VarId = usize;

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: Kind,
    pub ty: Type,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// The bits of the components of a vector
    Number(Vec<u32>),
    Var(VarId),
    /// A field of a structure
    Field(Box<Expr>, usize),
    Index(Box<Expr>, Box<Expr>),
    Swizzle(Box<Expr>, Vec<u8>),
    Unary(Unary, Box<Expr>),
    /// Works for each component. Both sides have the same size.
    Binary(Binary, Box<Expr>, Box<Expr>),
    /// The condition has one component, or as many as the values.
    Select(Box<Expr>, Box<Expr>, Box<Expr>),
    /// Converts numbers to the type.
    Convert(Box<Expr>),
    /// Uses the same bits as another type.
    Bits(Box<Expr>),
    /// A vector from smaller ones
    Construct(Vec<Expr>),
    /// A function of HLSL
    Call(&'static str, Vec<Expr>),
    /// A function of a texture or buffer
    Method(Box<Expr>, &'static str, Vec<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    /// Writes a variable, or some components, elements or fields of it.
    Assign(Expr, Expr),
    /// A call which does more than computing a value
    Do(Expr),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    Loop(Vec<Stmt>),
    /// The value, and the cases with their numbers. No number stands for the default. Each case ends with a break.
    Switch(Expr, Vec<(Vec<Option<u32>>, Vec<Stmt>)>),
    Break,
    Continue,
    Discard,
    Return,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    Local,
    Input,
    Output,
    /// Values, textures, samplers and buffers which the game sets
    Global,
}

#[derive(Clone, Debug)]
pub struct Variable {
    pub name: String,
    pub ty: Type,
    pub storage: Storage,
    /// The meaning of an input or output
    pub semantic: String,
    /// Words before the type, such as `nointerpolation`
    pub modifiers: &'static str,
    /// The first value of a local variable, for tables of constants
    pub table: Vec<Expr>,
}

impl Variable {
    pub fn new(name: impl Into<String>, ty: Type, storage: Storage) -> Self {
        Self { name: name.into(), ty, storage, semantic: String::new(), modifiers: "", table: Vec::new() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Structure {
    pub name: String,
    pub fields: Vec<(String, Type)>,
}

/// A constant buffer: the variables in it with their places
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    /// The name, or nothing for values which are in no buffer
    pub name: String,
    pub members: Vec<(i32, VarId)>,
}

/// One program, for example the vertex program of a pass
#[derive(Clone, Debug, Default)]
pub struct Function {
    pub variables: Vec<Variable>,
    pub structures: Vec<Structure>,
    pub groups: Vec<Group>,
    pub body: Vec<Stmt>,
    /// Lines before the function, such as `[earlydepthstencil]`
    pub attributes: Vec<String>,
}

impl Function {
    pub fn add(&mut self, variable: Variable) -> VarId {
        self.variables.push(variable);
        self.variables.len() - 1
    }

    pub fn var(&self, id: VarId) -> Expr {
        Expr { kind: Kind::Var(id), ty: self.variables[id].ty.clone() }
    }

    pub fn field(&self, value: Expr, field: usize) -> Expr {
        let ty = match value.ty {
            Type::Struct(id) => self.structures[id].fields[field].1.clone(),
            _ => Type::FLOAT,
        };
        Expr { kind: Kind::Field(Box::new(value), field), ty }
    }
}

impl Expr {
    pub fn new(kind: Kind, ty: Type) -> Self {
        Self { kind, ty }
    }

    pub fn number(value: f32) -> Self {
        Self::new(Kind::Number(vec![value.to_bits()]), Type::FLOAT)
    }

    pub fn int(value: i32) -> Self {
        Self::new(Kind::Number(vec![value as u32]), Type::Vector(Base::Int, 1))
    }

    /// The same number for each component
    pub fn splat(value: u32, base: Base, size: u8) -> Self {
        Self::new(Kind::Number(vec![value; size as usize]), Type::Vector(base, size))
    }

    pub fn size(&self) -> u8 {
        self.ty.size()
    }

    pub fn base(&self) -> Base {
        self.ty.base().unwrap_or(Base::Float)
    }

    pub fn unary(op: Unary, value: Expr) -> Self {
        let ty = value.ty.clone();
        Self::new(Kind::Unary(op, Box::new(value)), ty)
    }

    /// Makes both sides equally large if one of them is a single number.
    pub fn binary(op: Binary, left: Expr, right: Expr) -> Self {
        let size = left.size().max(right.size());
        let (left, right) = (left.widened(size), right.widened(size));
        let ty = if op.is_comparison() { Type::Vector(Base::Bool, size) } else { left.ty.clone() };
        Self::new(Kind::Binary(op, Box::new(left), Box::new(right)), ty)
    }

    pub fn select(condition: Expr, yes: Expr, no: Expr) -> Self {
        let size = yes.size().max(no.size()).max(condition.size());
        let (yes, no) = (yes.widened(size), no.widened(size));
        let ty = yes.ty.clone();
        Self::new(Kind::Select(Box::new(condition), Box::new(yes), Box::new(no)), ty)
    }

    pub fn call(name: &'static str, arguments: Vec<Expr>, ty: Type) -> Self {
        Self::new(Kind::Call(name, arguments), ty)
    }

    /// Repeats a single number.
    pub fn widened(self, size: u8) -> Self {
        if self.size() == 1 && size > 1 { self.swizzled(&vec![0; size as usize]) } else { self }
    }

    /// Converts the numbers if they are of another kind.
    pub fn converted(self, base: Base) -> Self {
        if self.base() == base {
            return self;
        }
        let ty = Type::Vector(base, self.size());
        Self::new(Kind::Convert(Box::new(self)), ty)
    }

    /// Uses the bits as another kind of number.
    pub fn with_bits_of(self, base: Base) -> Self {
        if self.base() == base {
            return self;
        }
        let ty = Type::Vector(base, self.size());
        match self.kind {
            Kind::Number(bits) if self.ty.base() != Some(Base::Bool) => Self::new(Kind::Number(bits), ty),
            // asint(asfloat(x)) is x.
            Kind::Bits(inner) if inner.base() == base => *inner,
            Kind::Bits(inner) => Self::new(Kind::Bits(inner), ty),
            kind => Self::new(Kind::Bits(Box::new(Self::new(kind, self.ty))), ty),
        }
    }

    pub fn index(self, index: Expr) -> Self {
        let ty = self.ty.element().unwrap_or(Type::FLOAT);
        if let (Type::Vector(..), Kind::Number(bits)) = (&self.ty, &index.kind) {
            return self.swizzled(&[bits[0].min(3) as u8]);
        }
        Self::new(Kind::Index(Box::new(self), Box::new(index)), ty)
    }

    /// Selects components. This goes into expressions which work for each component.
    pub fn swizzled(self, components: &[u8]) -> Self {
        let Type::Vector(base, size) = self.ty else { return self };
        if components.len() == size as usize && components.iter().enumerate().all(|(i, &c)| i == c as usize) {
            return self;
        }
        let ty = Type::Vector(base, components.len() as u8);
        let kind = match self.kind {
            Kind::Number(bits) => Kind::Number(components.iter().map(|&c| bits[(c as usize).min(bits.len() - 1)]).collect()),
            Kind::Swizzle(value, inner) => {
                let combined: Vec<u8> = components.iter().map(|&c| inner[(c as usize).min(inner.len() - 1)]).collect();
                return value.swizzled(&combined);
            }
            // A single number which is repeated is computed once.
            kind if size == 1 => Kind::Swizzle(Box::new(Self::new(kind, self.ty)), components.to_vec()),
            kind @ (Kind::Var(_) | Kind::Field(..) | Kind::Index(..)) => {
                Kind::Swizzle(Box::new(Self::new(kind, self.ty)), components.to_vec())
            }
            kind if components.len() > 1 && components.iter().all(|&c| c == components[0]) => {
                let one = Self::new(kind, self.ty).swizzled(&components[..1]);
                return Self::new(Kind::Swizzle(Box::new(one), vec![0; components.len()]), ty);
            }
            Kind::Unary(op, value) => Kind::Unary(op, Box::new(value.swizzled(components))),
            Kind::Binary(op, left, right) => Kind::Binary(op, Box::new(left.swizzled(components)), Box::new(right.swizzled(components))),
            Kind::Select(condition, yes, no) => {
                let condition = if condition.size() > 1 { condition.swizzled(components) } else { *condition };
                Kind::Select(Box::new(condition), Box::new(yes.swizzled(components)), Box::new(no.swizzled(components)))
            }
            Kind::Convert(value) => Kind::Convert(Box::new(value.swizzled(components))),
            Kind::Bits(value) => Kind::Bits(Box::new(value.swizzled(components))),
            Kind::Construct(parts) => return construct_from(&parts, components, base),
            Kind::Call(name, arguments) if is_componentwise(name) => {
                Kind::Call(name, arguments.into_iter().map(|a| if a.size() > 1 { a.swizzled(components) } else { a }).collect())
            }
            kind => Kind::Swizzle(Box::new(Self::new(kind, self.ty)), components.to_vec()),
        };
        Self::new(kind, ty)
    }

    /// The part of an expression which gives one component
    pub fn component(&self, component: u8) -> Self {
        self.clone().swizzled(&[component])
    }

    /// Puts vectors together, and joins components of the same vector.
    pub fn construct(parts: Vec<Expr>, base: Base) -> Self {
        let mut flat: Vec<Expr> = Vec::new();
        for part in parts {
            match part.kind {
                Kind::Construct(inner) => inner.into_iter().for_each(|p| join_part(&mut flat, p)),
                _ => join_part(&mut flat, part),
            }
        }
        if flat.len() == 1 {
            return flat.remove(0);
        }
        let size = flat.iter().map(Expr::size).sum();
        Self::new(Kind::Construct(flat), Type::Vector(base, size))
    }

    /// Calls a function with all direct parts.
    pub fn for_each<'a>(&'a self, action: &mut impl FnMut(&'a Expr)) {
        match &self.kind {
            Kind::Number(_) | Kind::Var(_) => {}
            Kind::Field(a, _) | Kind::Swizzle(a, _) | Kind::Unary(_, a) | Kind::Convert(a) | Kind::Bits(a) => action(a),
            Kind::Index(a, b) | Kind::Binary(_, a, b) => [a, b].into_iter().for_each(|e| action(e)),
            Kind::Select(a, b, c) => [a, b, c].into_iter().for_each(|e| action(e)),
            Kind::Construct(parts) | Kind::Call(_, parts) => parts.iter().for_each(action),
            Kind::Method(object, _, arguments) => {
                action(object);
                arguments.iter().for_each(action);
            }
        }
    }

    /// Calls a function with all direct parts, which can be changed.
    pub fn for_each_mut(&mut self, action: &mut impl FnMut(&mut Expr)) {
        match &mut self.kind {
            Kind::Number(_) | Kind::Var(_) => {}
            Kind::Field(a, _) | Kind::Swizzle(a, _) | Kind::Unary(_, a) | Kind::Convert(a) | Kind::Bits(a) => action(a),
            Kind::Index(a, b) | Kind::Binary(_, a, b) => [a, b].into_iter().for_each(|e| action(e)),
            Kind::Select(a, b, c) => [a, b, c].into_iter().for_each(|e| action(e)),
            Kind::Construct(parts) | Kind::Call(_, parts) => parts.iter_mut().for_each(action),
            Kind::Method(object, _, arguments) => {
                action(object);
                arguments.iter_mut().for_each(action);
            }
        }
    }

    /// The number of operations, as a measure for how long the text is
    pub fn weight(&self) -> usize {
        let mut result = match &self.kind {
            Kind::Number(_) | Kind::Var(_) | Kind::Field(..) | Kind::Swizzle(..) => 0,
            _ => 1,
        };
        self.for_each(&mut |part| result += part.weight());
        result
    }
}

/// Adds a part of a vector. Numbers after numbers, and components of the same value, become one part.
fn join_part(parts: &mut Vec<Expr>, next: Expr) {
    if let Some(last) = parts.last_mut() {
        if let (Kind::Number(a), Kind::Number(b)) = (&mut last.kind, &next.kind) {
            a.extend(b);
            let size = a.len() as u8;
            last.ty = Type::Vector(last.base(), size);
            return;
        }
        // The same value is only computed once if its components are next to each other.
        let split = |e: &Expr| match &e.kind {
            Kind::Swizzle(value, components) => Some(((**value).clone(), components.clone())),
            Kind::Var(_) | Kind::Field(..) | Kind::Index(..) => Some((e.clone(), (0..e.size()).collect())),
            _ => None,
        };
        if let (Some((a, first)), Some((b, second))) = (split(last), split(&next))
            && a == b
        {
            let all: Vec<u8> = first.into_iter().chain(second).collect();
            *last = a.swizzled(&all);
            return;
        }
        if last.size() == 1 && next.size() == 1 && *last == next && last.weight() > 0 {
            *last = next.swizzled(&[0, 0]);
            return;
        }
    }
    parts.push(next);
}

fn construct_from(parts: &[Expr], components: &[u8], base: Base) -> Expr {
    let places: Vec<(usize, u8)> = parts.iter().enumerate().flat_map(|(i, p)| (0..p.size()).map(move |c| (i, c))).collect();
    let wanted: Vec<Expr> = components
        .iter()
        .map(|&c| {
            let (part, component) = places[(c as usize).min(places.len() - 1)];
            parts[part].component(component)
        })
        .collect();
    Expr::construct(wanted, base)
}

/// Functions whose result has the same size as the arguments, and which work for each component
pub fn is_componentwise(name: &str) -> bool {
    matches!(
        name,
        "abs"
            | "acos"
            | "asin"
            | "atan"
            | "atan2"
            | "ceil"
            | "clamp"
            | "cos"
            | "cosh"
            | "countbits"
            | "ddx"
            | "ddx_coarse"
            | "ddx_fine"
            | "ddy"
            | "ddy_coarse"
            | "ddy_fine"
            | "exp"
            | "exp2"
            | "f16tof32"
            | "f32tof16"
            | "firstbithigh"
            | "firstbitlow"
            | "floor"
            | "fmod"
            | "frac"
            | "fwidth"
            | "isinf"
            | "isnan"
            | "ldexp"
            | "lerp"
            | "log"
            | "log2"
            | "mad"
            | "max"
            | "min"
            | "pow"
            | "reversebits"
            | "round"
            | "rsqrt"
            | "saturate"
            | "sign"
            | "sin"
            | "sinh"
            | "smoothstep"
            | "sqrt"
            | "step"
            | "tan"
            | "tanh"
            | "trunc"
    )
}

/// Calls a function with all statements, those in blocks too.
pub fn for_each_statement<'a>(body: &'a [Stmt], action: &mut impl FnMut(&'a Stmt)) {
    for statement in body {
        action(statement);
        match statement {
            Stmt::If(_, yes, no) => {
                for_each_statement(yes, action);
                for_each_statement(no, action);
            }
            Stmt::Loop(body) => for_each_statement(body, action),
            Stmt::Switch(_, cases) => cases.iter().for_each(|(_, body)| for_each_statement(body, action)),
            _ => {}
        }
    }
}

impl Stmt {
    /// The expressions of the statement itself, without those in its blocks
    pub fn for_each_expr<'a>(&'a self, action: &mut impl FnMut(&'a Expr)) {
        match self {
            Stmt::Assign(target, value) => {
                action(target);
                action(value);
            }
            Stmt::Do(value) | Stmt::If(value, ..) | Stmt::Switch(value, _) => action(value),
            _ => {}
        }
    }

    pub fn for_each_expr_mut(&mut self, action: &mut impl FnMut(&mut Expr)) {
        match self {
            Stmt::Assign(target, value) => {
                action(target);
                action(value);
            }
            Stmt::Do(value) | Stmt::If(value, ..) | Stmt::Switch(value, _) => action(value),
            _ => {}
        }
    }

    /// The blocks in the statement
    pub fn blocks_mut(&mut self) -> Vec<&mut Vec<Stmt>> {
        match self {
            Stmt::If(_, yes, no) => vec![yes, no],
            Stmt::Loop(body) => vec![body],
            Stmt::Switch(_, cases) => cases.iter_mut().map(|(_, body)| body).collect(),
            _ => Vec::new(),
        }
    }
}
