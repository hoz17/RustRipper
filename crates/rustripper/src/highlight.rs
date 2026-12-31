//! Finds out which parts of source code are keywords, texts, comments and so on.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    CSharp,
    Shader,
    Lua,
    Yaml,
    Json,
    Plain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Keyword,
    Type,
    String,
    Number,
    Comment,
    Function,
    Key,
}

/// What a line needs to know about the lines before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineState {
    #[default]
    Normal,
    /// In a comment which can have many lines.
    Comment,
    /// In a text which can have many lines.
    Text,
}

impl Language {
    pub fn from_path(path: &str) -> Self {
        let path = path.to_lowercase();
        // Unity does not know the extension `.lua`, so the names of the files have another one after it.
        if [".lua", ".lua.txt", ".lua.bytes"].iter().any(|end| path.ends_with(end)) {
            return Self::Lua;
        }
        match path.rsplit_once('.').map_or("", |(_, e)| e) {
            "cs" => Self::CSharp,
            "shader" | "cginc" | "hlsl" | "compute" | "glsl" => Self::Shader,
            "json" | "asmdef" | "asmref" => Self::Json,
            "txt" | "bytes" | "csv" | "xml" | "html" | "md" | "ttf" | "otf" => Self::Plain,
            _ => Self::Yaml,
        }
    }
}

const CSHARP: &str = " abstract as async await base bool break byte case catch char checked class const continue decimal default delegate do double else enum event explicit extern false finally fixed float for foreach get goto if implicit in init int interface internal is lock long nameof namespace new null object operator out override params partial private protected public readonly record ref return sbyte sealed set short sizeof stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using value var virtual void volatile when where while yield ";
const SHADER: &str = " Shader Properties SubShader Pass Tags LOD Cull ZWrite ZTest Blend BlendOp ColorMask Offset Stencil Fallback CustomEditor Name Range Color Vector Float Int Integer Off On HLSLPROGRAM ENDHLSL CGPROGRAM ENDCG HLSLINCLUDE CGINCLUDE GLSLPROGRAM ENDGLSL UsePass GrabPass Lighting Fog AlphaToMask if else for while do return struct void in out inout const static uniform cbuffer sampler SamplerState discard clip break continue switch case default true false precision highp mediump lowp layout varying attribute ";

const LUA: &str = " and break do else elseif end false for function goto if in local nil not or repeat return then true until while self ";

pub fn highlight(line: &str, language: Language, state: LineState) -> (Vec<(Range<usize>, Token)>, LineState) {
    match language {
        Language::CSharp => code(line, state, CSHARP, true),
        Language::Shader => code(line, state, SHADER, false),
        Language::Lua => lua(line, state),
        Language::Yaml => (yaml(line), LineState::Normal),
        Language::Json => (json(line), LineState::Normal),
        Language::Plain => (Vec::new(), LineState::Normal),
    }
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 128
}

fn word_end(bytes: &[u8], start: usize) -> usize {
    bytes[start..].iter().position(|&b| !is_word(b)).map_or(bytes.len(), |length| start + length)
}

/// The end of a number with its sign, fraction, exponent and suffix.
fn number_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() {
        let is_part = is_word(bytes[end])
            || bytes[end] == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
            || matches!(bytes[end], b'-' | b'+') && matches!(bytes[end - 1], b'e' | b'E') && !bytes[start..].starts_with(b"0x");
        if !is_part {
            break;
        }
        end += 1;
    }
    end
}

/// The end of a text in quotation marks, which can contain escaped ones.
fn quote_end(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut end = start + 1;
    while end < bytes.len() {
        match bytes[end] {
            b'\\' => end += 1,
            b if b == quote => return end + 1,
            _ => {}
        }
        end += 1;
    }
    bytes.len()
}

/// The end of a text in which two quotation marks mean one.
fn verbatim_end(bytes: &[u8], mut position: usize) -> Option<usize> {
    while position < bytes.len() {
        if bytes[position] == b'"' {
            if bytes.get(position + 1) != Some(&b'"') {
                return Some(position + 1);
            }
            position += 1;
        }
        position += 1;
    }
    None
}

fn lua(line: &str, mut state: LineState) -> (Vec<(Range<usize>, Token)>, LineState) {
    let bytes = line.as_bytes();
    let mut result: Vec<(Range<usize>, Token)> = Vec::new();
    let mut position = 0;
    loop {
        let start = position;
        if state != LineState::Normal {
            let end = line.get(position..).and_then(|rest| rest.find("]]")).map(|length| position + length + 2);
            let token = if state == LineState::Comment { Token::Comment } else { Token::String };
            result.push((start..end.unwrap_or(bytes.len()), token));
            let Some(end) = end else { return (result, state) };
            position = end;
            state = LineState::Normal;
        }
        let Some(&byte) = bytes.get(position) else { return (result, state) };
        let start = position;
        let rest = &bytes[position..];
        if rest.starts_with(b"--[[") {
            state = LineState::Comment;
        } else if rest.starts_with(b"[[") {
            state = LineState::Text;
        } else if rest.starts_with(b"--") {
            result.push((start..bytes.len(), Token::Comment));
            return (result, state);
        } else if matches!(byte, b'"' | b'\'') {
            position = quote_end(bytes, position);
            result.push((start..position, Token::String));
        } else if byte.is_ascii_digit() {
            position = number_end(bytes, position);
            result.push((start..position, Token::Number));
        } else if is_word(byte) {
            position = word_end(bytes, position);
            if LUA.contains(&format!(" {} ", &line[start..position])) {
                result.push((start..position, Token::Keyword));
            } else if line[position..].trim_start().starts_with(['(', '{', '"']) {
                result.push((start..position, Token::Function));
            }
        } else {
            position += 1;
        }
    }
}

fn code(line: &str, mut state: LineState, keywords: &str, has_verbatim: bool) -> (Vec<(Range<usize>, Token)>, LineState) {
    let bytes = line.as_bytes();
    let mut result: Vec<(Range<usize>, Token)> = Vec::new();
    let mut position = 0;
    while position < bytes.len() || state != LineState::Normal {
        let start = position;
        match state {
            LineState::Comment => {
                let end = line.get(position..).and_then(|rest| rest.find("*/")).map(|length| position + length + 2);
                result.push((start..end.unwrap_or(bytes.len()), Token::Comment));
                let Some(end) = end else { return (result, state) };
                position = end;
                state = LineState::Normal;
                continue;
            }
            LineState::Text => {
                let end = verbatim_end(bytes, position);
                result.push((start..end.unwrap_or(bytes.len()), Token::String));
                let Some(end) = end else { return (result, state) };
                position = end;
                state = LineState::Normal;
                continue;
            }
            LineState::Normal => {}
        }
        let rest = &bytes[position..];
        if rest.starts_with(b"//") {
            result.push((start..bytes.len(), Token::Comment));
            break;
        }
        if rest.starts_with(b"/*") {
            state = LineState::Comment;
            // The next step looks for the end, which cannot be directly behind the start.
            position += 2;
            result.push((start..position, Token::Comment));
            continue;
        }
        if has_verbatim && (rest.starts_with(b"@\"") || rest.starts_with(b"$@\"") || rest.starts_with(b"@$\"")) {
            position += rest.iter().position(|&b| b == b'"').unwrap_or(0) + 1;
            result.push((start..position, Token::String));
            state = LineState::Text;
            continue;
        }
        match rest[0] {
            b'"' | b'\'' => {
                position = quote_end(bytes, position);
                result.push((start..position, Token::String));
            }
            b'#' if result.is_empty() && line[..position].trim().is_empty() => {
                position = word_end(bytes, position + 1);
                result.push((start..position, Token::Keyword));
            }
            b'0'..=b'9' => {
                position = number_end(bytes, position);
                result.push((start..position, Token::Number));
            }
            byte if is_word(byte) => {
                position = word_end(bytes, position);
                let word = &line[start..position];
                if keywords.contains(&format!(" {word} ")) {
                    result.push((start..position, Token::Keyword));
                } else if line[position..].trim_start().starts_with('(') && !line[..start].trim_end().ends_with("new") {
                    result.push((start..position, Token::Function));
                } else if is_type(word, has_verbatim) && !line[..start].ends_with('.') {
                    result.push((start..position, Token::Type));
                }
            }
            _ => position += 1,
        }
    }
    (result, state)
}

fn is_type(word: &str, is_csharp: bool) -> bool {
    if is_csharp {
        return word.starts_with(|c: char| c.is_ascii_uppercase()) && word.contains(|c: char| c.is_ascii_lowercase());
    }
    let base = word.trim_end_matches(|c: char| c.is_ascii_digit() || c == 'x');
    matches!(
        base,
        "float"
            | "half"
            | "fixed"
            | "int"
            | "uint"
            | "bool"
            | "vec"
            | "ivec"
            | "uvec"
            | "bvec"
            | "mat"
            | "double"
            | "sampler"
            | "Texture"
            | "SamplerState"
    )
}

fn yaml(line: &str) -> Vec<(Range<usize>, Token)> {
    if line.starts_with("---") || line.starts_with('%') {
        return vec![(0..line.len(), Token::Keyword)];
    }
    let start = line.len() - line.trim_start_matches([' ', '-']).len();
    let mut result = Vec::new();
    let mut value = start;
    if !line[start..].starts_with(['{', '"', '\'']) {
        let end = line[start..].find(": ").or_else(|| line.ends_with(':').then(|| line.len() - 1 - start));
        if let Some(end) = end {
            result.push((start..start + end, Token::Key));
            value = start + end + 1;
        }
    }
    value += line[value..].len() - line[value..].trim_start().len();
    let text = &line[value..];
    if text.starts_with('{') {
        // Several fields in one line, such as {x: 1, y: 2}
        let bytes = line.as_bytes();
        let mut position = value;
        while position < bytes.len() {
            let start = position;
            if is_word(bytes[position]) || matches!(bytes[position], b'-' | b'.') {
                position =
                    bytes[position..].iter().position(|b| matches!(b, b':' | b',' | b'}' | b' ')).map_or(bytes.len(), |l| position + l);
                let is_key = bytes.get(position) == Some(&b':');
                result.push((start..position, if is_key { Token::Key } else { value_token(&line[start..position]) }));
            }
            position += 1;
        }
    } else if !text.is_empty() {
        result.push((value..line.len(), value_token(text)));
    }
    result
}

fn value_token(text: &str) -> Token {
    if text.parse::<f64>().is_ok() { Token::Number } else { Token::String }
}

fn json(line: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = line.as_bytes();
    let mut result = Vec::new();
    let mut position = 0;
    while position < bytes.len() {
        let start = position;
        match bytes[position] {
            b'"' => {
                position = quote_end(bytes, position);
                let is_key = line[position..].trim_start().starts_with(':');
                result.push((start..position, if is_key { Token::Key } else { Token::String }));
            }
            b'-' | b'0'..=b'9' => {
                position = number_end(bytes, position + 1);
                result.push((start..position, Token::Number));
            }
            byte if is_word(byte) => {
                position = word_end(bytes, position);
                result.push((start..position, Token::Keyword));
            }
            _ => position += 1,
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(line: &str, language: Language) -> Vec<(&str, Token)> {
        highlight(line, language, LineState::Normal).0.into_iter().map(|(range, token)| (&line[range], token)).collect()
    }

    #[test]
    fn csharp_code_is_split_into_tokens() {
        let expected = [
            ("return", Token::Keyword),
            ("new", Token::Keyword),
            ("Color", Token::Type),
            ("1.5f", Token::Number),
            ("\"a\\\"b\"", Token::String),
            ("Run", Token::Function),
            ("// end", Token::Comment),
        ];
        assert_eq!(tokens(r#"return new Color(1.5f, "a\"b", Run()); // end"#, Language::CSharp), expected);
    }

    #[test]
    fn lua_code_is_split_into_tokens() {
        let expected = [
            ("local", Token::Keyword),
            ("0x1F", Token::Number),
            ("print", Token::Function),
            ("'a\\'b'", Token::String),
            ("-- end", Token::Comment),
        ];
        assert_eq!(tokens(r"local a = 0x1F + print('a\'b') -- end", Language::Lua), expected);
        // Comments and texts with brackets go on in the next lines.
        for start in ["--[[ a", "x = [[ a"] {
            let (_, state) = highlight(start, Language::Lua, LineState::Normal);
            assert_ne!(state, LineState::Normal);
            assert_eq!(highlight("b ]] return", Language::Lua, state).1, LineState::Normal);
        }
        for path in ["a.lua", "a.lua.txt", "A.LUA.bytes"] {
            assert_eq!(Language::from_path(path), Language::Lua);
        }
    }

    #[test]
    fn comments_and_texts_can_have_many_lines() {
        let (_, state) = highlight("a /* b", Language::CSharp, LineState::Normal);
        assert_eq!(state, LineState::Comment);
        let (parts, state) = highlight("c */ int", Language::CSharp, state);
        assert_eq!((parts[0].0.clone(), parts[1].1, state), (0..4, Token::Keyword, LineState::Normal));
        let (_, state) = highlight("x = @\"one", Language::CSharp, LineState::Normal);
        assert_eq!(state, LineState::Text);
        assert_eq!(highlight("two\"\" three\";", Language::CSharp, state).1, LineState::Normal);
        assert_eq!(highlight("", Language::CSharp, LineState::Comment).1, LineState::Comment);
    }

    #[test]
    fn yaml_has_keys_and_values() {
        assert_eq!(tokens("  - m_Name: some text", Language::Yaml), [("m_Name", Token::Key), ("some text", Token::String)]);
        assert_eq!(
            tokens("  a: {x: 1, y: b}", Language::Yaml)[1..],
            [("x", Token::Key), ("1", Token::Number), ("y", Token::Key), ("b", Token::String)]
        );
        assert_eq!(tokens("m_List:", Language::Yaml), [("m_List", Token::Key)]);
    }

    #[test]
    fn json_keys_differ_from_texts() {
        assert_eq!(
            tokens(r#""a": "b", "c": -1.5e-3, true"#, Language::Json).iter().map(|t| t.1).collect::<Vec<_>>(),
            [Token::Key, Token::String, Token::Key, Token::Number, Token::Keyword]
        );
    }
}
