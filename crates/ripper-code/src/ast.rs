//! The code of methods as it is written in C#.

use std::sync::Arc;

use crate::model::*;

/// The number of a variable or parameter in [`MethodBody::variables`]
pub type VarId = u32;

/// Statements which run one after the other.
pub type Block = Vec<Stmt>;

/// A method of the game by its type and its position there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MethodId {
    pub owner: TypeId,
    /// The number in the methods of the type
    pub index: u32,
}

/// A parameter or local variable of a method.
#[derive(Clone, Debug, PartialEq)]
pub struct Variable {
    pub name: String,
    pub var_type: Type,
    /// The variable is not in the code of the game, but only holds a value for a short time.
    pub is_temporary: bool,
    /// What can be done with the target if this is a reference
    pub reference: ReferenceKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReferenceKind {
    #[default]
    Ref,
    /// The target cannot be changed.
    In,
    /// The target has no value before.
    Out,
}

impl ReferenceKind {
    /// The kind for the flags of a parameter
    pub fn new(flags: u16) -> Self {
        match flags & (parameter_flags::IN | parameter_flags::OUT) {
            parameter_flags::IN => Self::In,
            parameter_flags::OUT => Self::Out,
            _ => Self::Ref,
        }
    }

    /// The keyword in front of a parameter
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Ref => "ref ",
            Self::In => "in ",
            Self::Out => "out ",
        }
    }
}

/// The code of a method, ready to be written.
#[derive(Clone, Debug, Default)]
pub struct MethodBody {
    /// The parameters come first.
    pub variables: Vec<Variable>,
    pub block: Block,
    pub is_async: bool,
    /// The call of another constructor
    pub constructor_call: Option<ConstructorCall>,
    /// Whether the code uses pointers
    pub is_unsafe: bool,
}

/// The call of another constructor before the body, `: base(...)` or `: this(...)`.
#[derive(Clone, Debug)]
pub struct ConstructorCall {
    pub is_base: bool,
    pub method: Arc<MethodRef>,
    pub arguments: Vec<Expr>,
    /// How many statements were in front of it
    pub position: usize,
}

/// The bodies of all methods of a type
#[derive(Clone, Debug, Default)]
pub struct TypeBodies {
    /// By the number of the method in the type
    pub methods: std::collections::HashMap<u32, MethodBody>,
    /// The first values of fields by the number of the field
    pub fields: std::collections::HashMap<u32, MethodBody>,
}

/// A method which is called. The types are those at the place of the call.
#[derive(Clone, Debug, PartialEq)]
pub struct MethodRef {
    pub owner: Type,
    pub name: Arc<str>,
    pub id: Option<MethodId>,
    /// The type arguments of the method
    pub arguments: Vec<Type>,
    pub parameters: Vec<Type>,
    pub result: Type,
    pub is_static: bool,
    /// Whether the type arguments are clear from the values of the parameters
    pub is_inferred: bool,
}

/// A field as code uses it, with the type arguments of its owner.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldRef {
    pub owner: Type,
    pub name: Arc<str>,
    pub id: Option<(TypeId, u32)>,
    pub field_type: Type,
    pub is_static: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Negate,
    /// `!`
    Not,
    /// `~`
    Complement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    ShiftLeft,
    ShiftRight,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    Equal,
    NotEqual,
    And,
    Xor,
    Or,
    AndAlso,
    OrElse,
    Coalesce,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Constant(Constant),
    /// A number as a value of an enumeration
    Enum(Type, i64),
    Default(Type),
    This,
    Base,
    Variable(VarId),
    Field(Option<Box<Expr>>, Arc<FieldRef>),
    /// The value of a property or an indexer, by its accessor
    Property(Option<Box<Expr>>, Arc<MethodRef>, Vec<Expr>),
    Call(Option<Box<Expr>>, Arc<MethodRef>, Vec<Expr>),
    /// A call of a delegate
    Invoke(Box<Expr>, Arc<MethodRef>, Vec<Expr>),
    New(Arc<MethodRef>, Vec<Expr>, Vec<Initializer>),
    NewArray(Type, Vec<Expr>, Option<Vec<Expr>>),
    Element(Box<Expr>, Vec<Expr>),
    Length(Box<Expr>),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
    /// `a = b` or `a += b`
    Assign(Option<BinaryOp>, Box<Expr>, Box<Expr>),
    /// `a++`, or `++a` if the first value is true. The second is true for `--`.
    Increment(bool, bool, Box<Expr>),
    Cast(Type, Box<Expr>),
    As(Box<Expr>, Type),
    Is(Box<Expr>, Type, Option<VarId>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `a?.b`: the object, and the rest in which [`Expr::Receiver`] is the object
    NullConditional(Box<Expr>, Box<Expr>),
    Receiver,
    TypeOf(Type),
    SizeOf(Type),
    /// The address of a variable, field or element
    AddressOf(Box<Expr>),
    /// The value at an address
    Dereference(Box<Expr>, Type),
    /// A method as a delegate of a type
    Delegate(Type, Option<Box<Expr>>, Arc<MethodRef>),
    Lambda(Arc<Lambda>),
    /// A task and the type of its result
    Await(Box<Expr>, Type),
    /// Several values at once, such as `(1, 2)`
    Tuple(Vec<Expr>),
    /// Texts and values in turn
    Interpolated(Vec<Interpolation>),
    StackAlloc(Type, Box<Expr>),
    Throw(Box<Expr>),
    /// Something without an equivalent in C#
    Unknown(Arc<str>, Type, Vec<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Interpolation {
    Text(String),
    Value(Expr, Option<i32>, Option<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Initializer {
    /// A field or property
    Member(Arc<str>, Expr),
    /// The arguments of `Add`
    Element(Vec<Expr>),
    /// `[index] = value`
    Index(Vec<Expr>, Expr),
}

/// A lambda expression with its own body.
#[derive(Clone, Debug, PartialEq)]
pub struct Lambda {
    pub delegate: Type,
    pub parameters: Vec<VarId>,
    pub block: Block,
    pub is_async: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Expr(Expr),
    Declare(VarId, Option<Expr>),
    If(Expr, Block, Block),
    While(Expr, Block),
    DoWhile(Block, Expr),
    For(Vec<Stmt>, Option<Expr>, Vec<Expr>, Block),
    Foreach(VarId, Expr, Block),
    /// The labels of each part, of which `None` is `default`
    Switch(Expr, Vec<(Vec<Option<Expr>>, Block)>),
    Return(Option<Expr>),
    YieldReturn(Expr),
    YieldBreak,
    Throw(Option<Expr>),
    Break,
    Continue,
    Goto(u32),
    Label(u32),
    Try(Block, Vec<Catch>, Option<Block>),
    Using(Option<VarId>, Expr, Block),
    /// `fixed (T* a = &b) { … }`
    Fixed(VarId, Expr, Block),
    Lock(Expr, Block),
    LocalFunction(Arc<LocalFunction>),
    Comment(String),
}

/// A `catch` clause.
#[derive(Clone, Debug, PartialEq)]
pub struct Catch {
    /// Nothing if all exceptions are caught
    pub exception: Option<Type>,
    pub variable: Option<VarId>,
    pub filter: Option<Expr>,
    pub block: Block,
}

/// A function which is declared inside of a method.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalFunction {
    pub name: String,
    pub result: Type,
    pub parameters: Vec<VarId>,
    pub block: Block,
    pub is_static: bool,
    pub is_async: bool,
}

impl Expr {
    pub const NULL: Expr = Expr::Constant(Constant::Null);

    pub fn int(value: i32) -> Self {
        Expr::Constant(Constant::I32(value))
    }

    pub fn bool(value: bool) -> Self {
        Expr::Constant(Constant::Bool(value))
    }

    /// The value of a constant integer.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Expr::Constant(constant) => constant.as_i64(),
            Expr::Enum(_, value) => Some(*value),
            _ => None,
        }
    }

    /// Calls a function with all direct parts of an expression, in the order in which they are calculated.
    pub fn parts_mut<'a>(&'a mut self, action: &mut dyn FnMut(&'a mut Expr)) {
        use Expr::*;
        match self {
            Constant(_) | Enum(..) | Default(_) | This | Base | Variable(_) | Receiver | TypeOf(_) | SizeOf(_) | Lambda(_) => {}
            Field(target, _) | Delegate(_, target, _) => target.iter_mut().for_each(|t| action(t)),
            Property(target, _, arguments) | Call(target, _, arguments) => {
                target.iter_mut().for_each(|t| action(t));
                arguments.iter_mut().for_each(action);
            }
            Invoke(target, _, arguments) | Element(target, arguments) => {
                action(target);
                arguments.iter_mut().for_each(action);
            }
            New(_, arguments, initializers) => {
                arguments.iter_mut().for_each(&mut *action);
                for initializer in initializers {
                    match initializer {
                        Initializer::Member(_, value) => action(value),
                        Initializer::Element(values) => values.iter_mut().for_each(&mut *action),
                        Initializer::Index(index, value) => {
                            index.iter_mut().for_each(&mut *action);
                            action(value);
                        }
                    }
                }
            }
            NewArray(_, sizes, items) => sizes.iter_mut().chain(items.iter_mut().flatten()).for_each(action),
            Tuple(items) | Unknown(_, _, items) => items.iter_mut().for_each(action),
            Length(inner)
            | Unary(_, inner)
            | Increment(_, _, inner)
            | Cast(_, inner)
            | As(inner, _)
            | Is(inner, ..)
            | AddressOf(inner)
            | Dereference(inner, _)
            | Await(inner, _)
            | Throw(inner)
            | StackAlloc(_, inner) => action(inner),
            Binary(_, a, b) | Assign(_, a, b) | NullConditional(a, b) => {
                action(a);
                action(b);
            }
            Conditional(a, b, c) => {
                action(a);
                action(b);
                action(c);
            }
            Interpolated(parts) => parts.iter_mut().for_each(|part| {
                if let Interpolation::Value(value, ..) = part {
                    action(value);
                }
            }),
        }
    }

    /// Calls a function with all direct parts of an expression, in the order in which they are calculated.
    pub fn parts<'a>(&'a self, action: &mut dyn FnMut(&'a Expr)) {
        use Expr::*;
        match self {
            Constant(_) | Enum(..) | Default(_) | This | Base | Variable(_) | Receiver | TypeOf(_) | SizeOf(_) | Lambda(_) => {}
            Field(target, _) | Delegate(_, target, _) => target.iter().for_each(|t| action(t)),
            Property(target, _, arguments) | Call(target, _, arguments) => {
                target.iter().for_each(|t| action(t));
                arguments.iter().for_each(action);
            }
            Invoke(target, _, arguments) | Element(target, arguments) => {
                action(target);
                arguments.iter().for_each(action);
            }
            New(_, arguments, initializers) => {
                arguments.iter().for_each(&mut *action);
                for initializer in initializers {
                    match initializer {
                        Initializer::Member(_, value) => action(value),
                        Initializer::Element(values) => values.iter().for_each(&mut *action),
                        Initializer::Index(index, value) => {
                            index.iter().for_each(&mut *action);
                            action(value);
                        }
                    }
                }
            }
            NewArray(_, sizes, items) => sizes.iter().chain(items.iter().flatten()).for_each(action),
            Tuple(items) | Unknown(_, _, items) => items.iter().for_each(action),
            Length(inner)
            | Unary(_, inner)
            | Increment(_, _, inner)
            | Cast(_, inner)
            | As(inner, _)
            | Is(inner, ..)
            | AddressOf(inner)
            | Dereference(inner, _)
            | Await(inner, _)
            | Throw(inner)
            | StackAlloc(_, inner) => action(inner),
            Binary(_, a, b) | Assign(_, a, b) | NullConditional(a, b) => {
                action(a);
                action(b);
            }
            Conditional(a, b, c) => {
                action(a);
                action(b);
                action(c);
            }
            Interpolated(parts) => parts.iter().for_each(|part| {
                if let Interpolation::Value(value, ..) = part {
                    action(value);
                }
            }),
        }
    }

    /// Calls a function with the expression and everything in it. Lambda expressions are not entered.
    pub fn visit<'a>(&'a self, action: &mut dyn FnMut(&'a Expr)) {
        action(self);
        self.parts(&mut |part| part.visit(action));
    }

    /// Changes the expression and everything in it, beginning with the smallest parts.
    pub fn transform(&mut self, action: &mut dyn FnMut(&mut Expr)) {
        self.parts_mut(&mut |part| part.transform(action));
        action(self);
    }
}

impl Stmt {
    /// Calls a function with the expressions which belong directly to a statement.
    pub fn expressions_mut<'a>(&'a mut self, action: &mut dyn FnMut(&'a mut Expr)) {
        match self {
            Stmt::Expr(value)
            | Stmt::Declare(_, Some(value))
            | Stmt::If(value, ..)
            | Stmt::While(value, _)
            | Stmt::DoWhile(_, value)
            | Stmt::Foreach(_, value, _)
            | Stmt::Return(Some(value))
            | Stmt::YieldReturn(value)
            | Stmt::Throw(Some(value))
            | Stmt::Using(_, value, _)
            | Stmt::Fixed(_, value, _)
            | Stmt::Lock(value, _) => action(value),
            Stmt::Switch(value, parts) => {
                action(value);
                parts.iter_mut().flat_map(|p| p.0.iter_mut().flatten()).for_each(action);
            }
            Stmt::For(_, condition, steps, _) => condition.iter_mut().chain(steps).for_each(action),
            Stmt::Try(_, catches, _) => catches.iter_mut().filter_map(|c| c.filter.as_mut()).for_each(action),
            _ => {}
        }
    }

    /// Calls a function with the blocks of a statement.
    pub fn blocks_mut<'a>(&'a mut self, action: &mut dyn FnMut(&'a mut Block)) {
        match self {
            Stmt::If(_, a, b) => {
                action(a);
                action(b);
            }
            Stmt::While(_, block)
            | Stmt::DoWhile(block, _)
            | Stmt::Foreach(_, _, block)
            | Stmt::Using(_, _, block)
            | Stmt::Fixed(_, _, block)
            | Stmt::Lock(_, block) => action(block),
            Stmt::For(start, _, _, block) => {
                action(start);
                action(block);
            }
            Stmt::Switch(_, parts) => parts.iter_mut().for_each(|p| action(&mut p.1)),
            Stmt::Try(block, catches, finally) => {
                action(block);
                catches.iter_mut().for_each(|c| action(&mut c.block));
                finally.iter_mut().for_each(action);
            }
            _ => {}
        }
    }

    /// Calls a function for the expressions of a statement, but not for those in nested statements.
    pub fn expressions<'a>(&'a self, action: &mut dyn FnMut(&'a Expr)) {
        match self {
            Stmt::Expr(value)
            | Stmt::Declare(_, Some(value))
            | Stmt::If(value, ..)
            | Stmt::While(value, _)
            | Stmt::DoWhile(_, value)
            | Stmt::Foreach(_, value, _)
            | Stmt::Return(Some(value))
            | Stmt::YieldReturn(value)
            | Stmt::Throw(Some(value))
            | Stmt::Using(_, value, _)
            | Stmt::Fixed(_, value, _)
            | Stmt::Lock(value, _) => action(value),
            Stmt::Switch(value, parts) => {
                action(value);
                parts.iter().flat_map(|p| p.0.iter().flatten()).for_each(action);
            }
            Stmt::For(_, condition, steps, _) => condition.iter().chain(steps).for_each(action),
            Stmt::Try(_, catches, _) => catches.iter().filter_map(|c| c.filter.as_ref()).for_each(action),
            _ => {}
        }
    }

    /// Calls a function for the blocks which a statement contains.
    pub fn blocks<'a>(&'a self, action: &mut dyn FnMut(&'a Block)) {
        match self {
            Stmt::If(_, a, b) => {
                action(a);
                action(b);
            }
            Stmt::While(_, block)
            | Stmt::DoWhile(block, _)
            | Stmt::Foreach(_, _, block)
            | Stmt::Using(_, _, block)
            | Stmt::Fixed(_, _, block)
            | Stmt::Lock(_, block) => action(block),
            Stmt::For(start, _, _, block) => {
                action(start);
                action(block);
            }
            Stmt::Switch(_, parts) => parts.iter().for_each(|p| action(&p.1)),
            Stmt::Try(block, catches, finally) => {
                action(block);
                catches.iter().for_each(|c| action(&c.block));
                finally.iter().for_each(action);
            }
            _ => {}
        }
    }
}
