//! Splits GLSL into words and signs, and replaces macros.

use std::collections::HashMap;
use std::rc::Rc;

use ripper_io::{Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Name(Rc<str>),
    Float(f32),
    Int(u32),
    UInt(u32),
    Sign(&'static str),
}

impl Token {
    pub fn is(&self, sign: &str) -> bool {
        matches!(self, Token::Sign(own) if *own == sign)
    }

    pub fn name(&self) -> Option<&str> {
        if let Token::Name(name) = self { Some(name) } else { None }
    }
}

/// The longer signs come first.
const SIGNS: [&str; 45] = [
    "<<=", ">>=", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "^^", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "(",
    ")", "[", "]", "{", "}", ".", ",", ";", ":", "?", "+", "-", "*", "/", "%", "<", ">", "=", "!", "~", "&", "|", "^",
];

/// More than this is only made by macros which repeat themselves.
const MOST_TOKENS: usize = 1 << 21;

pub fn split(line: &str) -> Result<Vec<Token>> {
    let mut result = Vec::new();
    let mut rest = line.trim_start();
    while let Some(first) = rest.chars().next() {
        let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let starts_number = |text: &str| text.starts_with(|c: char| c.is_ascii_digit());
        let length = if starts_number(rest) || first == '.' && starts_number(&rest[1..]) {
            let (token, length) = number(rest)?;
            result.push(token);
            length
        } else if is_word(first) {
            let length = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
            result.push(Token::Name(rest[..length].into()));
            length
        } else if let Some(sign) = SIGNS.iter().find(|s| rest.starts_with(**s)) {
            result.push(Token::Sign(sign));
            sign.len()
        } else {
            return Err(Error::new(format!("the text has an unknown sign {first:?}")));
        };
        rest = rest[length..].trim_start();
    }
    Ok(result)
}

fn number(text: &str) -> Result<(Token, usize)> {
    let wrong = || Error::new("the text has an unknown number");
    let hexadecimal = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    let (token, mut length) = if let Some(digits) = hexadecimal {
        let length = digits.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(digits.len());
        (Token::Int(u32::from_str_radix(&digits[..length], 16).map_err(|_| wrong())?), length + 2)
    } else {
        let mut previous = ' ';
        let end = text.find(|c: char| {
            let is_part = c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E') || matches!(c, '+' | '-') && matches!(previous, 'e' | 'E');
            previous = c;
            !is_part
        });
        let digits = &text[..end.unwrap_or(text.len())];
        let token = if digits.contains(['.', 'e', 'E']) {
            Token::Float(digits.parse().map_err(|_| wrong())?)
        } else {
            Token::Int(digits.parse().map_err(|_| wrong())?)
        };
        (token, digits.len())
    };
    let token = match (token, text[length..].chars().next()) {
        (Token::Int(value), Some('u' | 'U')) => {
            length += 1;
            Token::UInt(value)
        }
        // An `h` is for half as many bits, in programs for Metal.
        (Token::Int(value), Some('f' | 'F' | 'h' | 'H')) if hexadecimal.is_none() => {
            length += 1;
            Token::Float(value as f32)
        }
        (token @ Token::Float(_), Some('f' | 'F' | 'h' | 'H')) => {
            length += 1;
            token
        }
        (token, _) => token,
    };
    Ok((token, length))
}

fn without_comments(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("/*").into_iter().chain(rest.find("//")).min() {
        result.push_str(&rest[..at]);
        let is_line = rest[at..].starts_with("//");
        rest = &rest[at..];
        let end = if is_line { rest.find('\n') } else { rest[2..].find("*/").map(|e| e + 4) };
        rest = &rest[end.unwrap_or(rest.len())..];
        result.push(' ');
    }
    result.push_str(rest);
    result
}

struct Macro {
    parameters: Option<Vec<String>>,
    body: Vec<Token>,
}

#[derive(Default)]
struct Preprocessor {
    macros: HashMap<String, Macro>,
}

/// Returns the tokens of one stage. The text has all stages, each in an `#ifdef` of its own.
pub fn read(text: &str, stage: &str) -> Result<Vec<Token>> {
    let text = without_comments(&text.replace('\r', "")).replace("\\\n", " ");
    let mut own = Preprocessor::default();
    for name in [stage, "GL_ES", "GL_FRAGMENT_PRECISION_HIGH"] {
        own.define(name, None, vec![Token::Int(1)]);
    }
    let mut result = Vec::new();
    // For each condition: whether it is active, whether a part of it was, and whether it is in an active part
    let mut conditions: Vec<(bool, bool, bool)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let is_active = conditions.last().is_none_or(|c| c.0);
        let Some(directive) = line.strip_prefix('#') else {
            if is_active {
                own.replace(split(line)?, &mut Vec::new(), &mut result)?;
                if result.len() > MOST_TOKENS {
                    return Err(Error::new("the text is too long"));
                }
            }
            continue;
        };
        let directive = directive.trim();
        let (word, rest) = directive.split_at(directive.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(directive.len()));
        let wrong = || Error::new("a condition of the text has no start");
        match word {
            "ifdef" | "ifndef" | "if" => {
                let is_true = is_active
                    && match word {
                        "if" => own.is_true(rest)?,
                        _ => own.macros.contains_key(rest.trim()) == (word == "ifdef"),
                    };
                conditions.push((is_true, is_true, is_active));
            }
            "elif" => {
                let (_, was_true, is_inside) = *conditions.last().ok_or_else(wrong)?;
                let is_true = is_inside && !was_true && own.is_true(rest)?;
                *conditions.last_mut().ok_or_else(wrong)? = (is_true, was_true || is_true, is_inside);
            }
            "else" => {
                let last = conditions.last_mut().ok_or_else(wrong)?;
                *last = (last.2 && !last.1, true, last.2);
            }
            "endif" => {
                conditions.pop().ok_or_else(wrong)?;
            }
            "define" if is_active => own.read_macro(rest)?,
            "undef" if is_active => {
                own.macros.remove(rest.trim());
            }
            "version" if is_active => {
                let number = rest.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(100);
                own.define("__VERSION__", None, vec![Token::Int(number)]);
            }
            "error" if is_active => return Err(Error::new("the text is not for this graphics system")),
            _ => {}
        }
    }
    Ok(result)
}

impl Preprocessor {
    fn define(&mut self, name: &str, parameters: Option<Vec<String>>, body: Vec<Token>) {
        self.macros.insert(name.to_owned(), Macro { parameters, body });
    }

    fn read_macro(&mut self, text: &str) -> Result<()> {
        let text = text.trim();
        let (name, rest) = text.split_at(text.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(text.len()));
        // The parameters follow directly.
        let (parameters, body) = match rest.strip_prefix('(') {
            Some(inner) => {
                let (list, body) = inner.split_once(')').ok_or_else(|| Error::new("a macro is cut off"))?;
                (Some(list.split(',').map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect()), body)
            }
            None => (None, rest),
        };
        // Macros which are not used can have signs which are not known.
        if let Ok(body) = split(body) {
            self.define(name, parameters, body);
        }
        Ok(())
    }

    /// Replaces macros. The hidden ones are being replaced already.
    fn replace(&self, tokens: Vec<Token>, hidden: &mut Vec<String>, result: &mut Vec<Token>) -> Result<()> {
        let mut at = 0;
        while at < tokens.len() {
            let token = &tokens[at];
            at += 1;
            let known = token.name().filter(|name| !hidden.iter().any(|h| h == name)).and_then(|name| Some((name, self.macros.get(name)?)));
            let Some((name, known)) = known else {
                result.push(token.clone());
                continue;
            };
            let body = match &known.parameters {
                None => known.body.clone(),
                Some(_) if !tokens.get(at).is_some_and(|t| t.is("(")) => {
                    result.push(token.clone());
                    continue;
                }
                Some(parameters) => {
                    let (mut arguments, mut level) = (vec![Vec::new()], 0);
                    loop {
                        let token = tokens.get(at).ok_or_else(|| Error::new("a macro is cut off"))?;
                        at += 1;
                        level += i32::from(token.is("(")) - i32::from(token.is(")"));
                        match token {
                            _ if level == 0 => break,
                            token if level == 1 && token.is("(") => {}
                            token if level == 1 && token.is(",") => arguments.push(Vec::new()),
                            token => arguments.last_mut().expect("there is one").push(token.clone()),
                        }
                    }
                    let mut body = Vec::new();
                    for token in &known.body {
                        match token.name().and_then(|name| parameters.iter().position(|p| p == name)) {
                            Some(index) => self.replace(arguments.get(index).cloned().unwrap_or_default(), hidden, &mut body)?,
                            None => body.push(token.clone()),
                        }
                    }
                    body
                }
            };
            if hidden.len() > 50 || result.len() + body.len() > MOST_TOKENS {
                return Err(Error::new("the macros are too deep"));
            }
            hidden.push(name.to_owned());
            self.replace(body, hidden, result)?;
            hidden.pop();
        }
        Ok(())
    }

    fn is_true(&self, text: &str) -> Result<bool> {
        let mut tokens = Vec::new();
        let mut words = split(text)?.into_iter().peekable();
        while let Some(token) = words.next() {
            if token.name() != Some("defined") {
                tokens.push(token);
                continue;
            }
            let has_bracket = words.next_if(|t| t.is("(")).is_some();
            let name = words.next();
            if has_bracket {
                words.next();
            }
            let is_known = name.as_ref().and_then(Token::name).is_some_and(|name| self.macros.contains_key(name));
            tokens.push(Token::Int(is_known.into()));
        }
        let mut replaced = Vec::new();
        self.replace(tokens, &mut Vec::new(), &mut replaced)?;
        let mut at = 0;
        Ok(condition(&replaced, &mut at, 0)? != 0)
    }
}

/// Calculates the condition of an `#if`. Names which are not known are 0.
fn condition(tokens: &[Token], at: &mut usize, level: u8) -> Result<i64> {
    if *at > 1000 {
        return Err(Error::new("a condition is too long"));
    }
    let token = tokens.get(*at).ok_or_else(|| Error::new("a condition is cut off"))?;
    *at += 1;
    let mut value = match token {
        Token::Int(value) | Token::UInt(value) => i64::from(*value),
        Token::Name(_) => 0,
        Token::Sign("!") => i64::from(condition(tokens, at, 9)? == 0),
        Token::Sign("-") => -condition(tokens, at, 9)?,
        Token::Sign("(") => {
            let value = condition(tokens, at, 0)?;
            *at += 1;
            value
        }
        _ => return Err(Error::new("a condition is unknown")),
    };
    while let Some(Token::Sign(sign)) = tokens.get(*at) {
        let own = match *sign {
            "||" => 1,
            "&&" => 2,
            "==" | "!=" => 3,
            "<" | ">" | "<=" | ">=" => 4,
            "+" | "-" => 5,
            _ => break,
        };
        if own <= level {
            break;
        }
        *at += 1;
        let right = condition(tokens, at, own)?;
        value = match *sign {
            "||" => i64::from(value != 0 || right != 0),
            "&&" => i64::from(value != 0 && right != 0),
            "==" => i64::from(value == right),
            "!=" => i64::from(value != right),
            "<" => i64::from(value < right),
            ">" => i64::from(value > right),
            "<=" => i64::from(value <= right),
            ">=" => i64::from(value >= right),
            "+" => value.wrapping_add(right),
            _ => value.wrapping_sub(right),
        };
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_and_macros_are_selected() {
        let text = "#ifdef VERTEX\n#version 300 es\n#define A(x, y) (x + y) // sum\n#define B A(1, 2.5e-1)\n\
            #if defined(GL_ES) && __VERSION__ <= 300 && !defined(C)\nB * 0x1Fu;\n#elif 1\nwrong\n#else\nwrong\n#endif\n\
            #endif\n#ifdef FRAGMENT\n/* two\nlines */ other\n#endif\n";
        let sign = Token::Sign;
        let expected = [sign("("), Token::Int(1), sign("+"), Token::Float(0.25), sign(")"), sign("*"), Token::UInt(31), sign(";")];
        assert_eq!(read(text, "VERTEX").unwrap(), expected);
        assert_eq!(read(text, "FRAGMENT").unwrap(), [Token::Name("other".into())]);
    }

    #[test]
    fn macros_which_use_themselves_end() {
        assert_eq!(read("#define A A + 1\nA", "VERTEX").unwrap().len(), 3);
        assert!(read("#define A(x) x\nA(1", "VERTEX").is_err());
        assert!(read("#endif", "VERTEX").is_err());
    }
}
