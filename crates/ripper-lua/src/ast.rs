//! The parts of Lua source code.

use std::rc::Rc;

use crate::decompile::Surroundings;
use crate::op::{Operator, UnaryOperator};

#[derive(Clone, Debug, PartialEq)]
pub enum Expression {
    Nil,
    Boolean(bool),
    Integer(i64),
    Float(f64),
    String(Rc<[u8]>),
    /// `...`. As the last value of a list, it stands for all values, so it needs brackets there if only one is used.
    Vararg {
        is_single: bool,
    },
    Name(Rc<str>),
    Index(Box<Expression>, Box<Expression>),
    Call(Box<Call>),
    Function(Rc<Closure>),
    Table(Vec<Field>),
    Binary(Operator, Box<Expression>, Box<Expression>),
    Unary(UnaryOperator, Box<Expression>),
    /// `a .. b .. c`
    Concat(Vec<Expression>),
    /// A function which is taken from an object to call it with the object: `object:name`
    Method(Box<Expression>, Rc<str>),
    /// The first of several values, and one of the following ones. They only exist until they are assigned.
    Several(Box<Expression>, u8),
    Following(u8),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub function: Expression,
    pub arguments: Vec<Expression>,
    /// Whether only one of the results is used, see [`Expression::Vararg`]
    pub is_single: bool,
}

/// A function in the code, which is only read when it is written
#[derive(Clone, Debug, PartialEq)]
pub struct Closure {
    /// The number of the function in the function around
    pub index: u32,
    pub around: Surroundings,
    /// The variable of the function around which has the function itself, if it uses that
    pub own_name: Option<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    Item(Expression),
    Named(Expression, Expression),
    /// The place of an item whose value is only known later
    Reserved,
}

/// A statement with the instruction at which it begins, which is needed to find the places of labels
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub pc: u32,
    pub statement: Statement,
}

pub type Block = Vec<Line>;

#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    Local {
        names: Vec<Rc<str>>,
        values: Vec<Expression>,
        is_closed: bool,
    },
    LocalFunction(Rc<str>, Rc<Closure>),
    Assign {
        targets: Vec<Expression>,
        values: Vec<Expression>,
    },
    Call(Expression),
    Return(Vec<Expression>),
    If {
        arms: Vec<(Expression, Block)>,
        other: Option<Block>,
    },
    While(Expression, Block),
    Repeat(Block, Expression),
    /// `for name = from, to, step do`
    Count {
        name: Rc<str>,
        range: Vec<Expression>,
        body: Block,
    },
    /// `for names in values do`
    Iterate {
        names: Vec<Rc<str>>,
        values: Vec<Expression>,
        body: Block,
    },
    Do(Block),
    Break,
    /// To the instruction with this number
    Goto(u32),
    Label(u32),
}

impl Expression {
    pub fn name(name: &str) -> Self {
        Self::Name(name.into())
    }

    /// Whether the value is always true or false
    pub fn is_boolean(&self) -> bool {
        match self {
            Self::Boolean(_) | Self::Unary(UnaryOperator::Not, _) => true,
            Self::Binary(operator, left, right) => match operator {
                Operator::And | Operator::Or => left.is_boolean() && right.is_boolean(),
                _ => is_comparison(*operator),
            },
            _ => false,
        }
    }

    /// How many `not` the opposite of a condition would have more
    fn cost_of_opposite(&self) -> i32 {
        match self {
            Self::Boolean(_) | Self::Binary(Operator::Equal | Operator::NotEqual, ..) => 0,
            Self::Unary(UnaryOperator::Not, _) => -1,
            Self::Binary(Operator::And | Operator::Or, left, right) => (left.cost_of_opposite() + right.cost_of_opposite()).min(1),
            _ => 1,
        }
    }

    /// The opposite of a condition. It is only correct where nothing but the truth of the value matters.
    pub fn opposite(self) -> Self {
        let cost = self.cost_of_opposite();
        match self {
            Self::Boolean(value) => Self::Boolean(!value),
            Self::Unary(UnaryOperator::Not, value) => *value,
            Self::Binary(Operator::Equal, left, right) => Self::Binary(Operator::NotEqual, left, right),
            Self::Binary(Operator::NotEqual, left, right) => Self::Binary(Operator::Equal, left, right),
            Self::Binary(operator @ (Operator::And | Operator::Or), left, right) if cost < 1 => {
                let operator = if operator == Operator::And { Operator::Or } else { Operator::And };
                Self::Binary(operator, Box::new(left.opposite()), Box::new(right.opposite()))
            }
            other => Self::Unary(UnaryOperator::Not, Box::new(other)),
        }
    }

    pub fn is_constant(&self) -> bool {
        matches!(self, Self::Nil | Self::Boolean(_) | Self::Integer(_) | Self::Float(_) | Self::String(_))
    }

    /// Whether another expression is a part of this one
    pub fn contains(&self, other: &Self) -> bool {
        self == other
            || match self {
                Self::Index(a, b) | Self::Binary(_, a, b) => a.contains(other) || b.contains(other),
                Self::Unary(_, a) | Self::Method(a, _) | Self::Several(a, _) => a.contains(other),
                Self::Call(call) => call.function.contains(other) || call.arguments.iter().any(|a| a.contains(other)),
                Self::Concat(values) => values.iter().any(|v| v.contains(other)),
                _ => false,
            }
    }

    /// Whether reading the value again has no effect and gives the same
    pub fn is_simple(&self) -> bool {
        matches!(self, Self::Nil | Self::Boolean(_) | Self::Integer(_) | Self::Float(_) | Self::String(_) | Self::Name(_))
    }
}

pub fn is_comparison(operator: Operator) -> bool {
    use Operator::*;
    matches!(operator, Equal | NotEqual | Less | LessEqual | Greater | GreaterEqual)
}
