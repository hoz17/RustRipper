//! Turns compiled Lua files into source code.

mod ast;
pub mod chunk;
mod decompile;
mod locals;
pub mod op;
mod print;
mod unlock;

use std::borrow::Cow;

use chunk::Chunk;

/// The source code of a file
pub struct Source {
    pub text: String,
    /// How many functions could not be turned into source code. They have their instructions as comments.
    pub failed: usize,
    /// Why the first of them could not be
    pub first_error: Option<String>,
}

/// A compiled file, without what a game did to it against other programs
pub struct Compiled<'a> {
    /// The file as the compiler of Lua creates it
    pub data: Cow<'a, [u8]>,
    /// Whether a few bytes of the file were changed. Then the same is likely for all files of the game.
    pub is_repaired: bool,
    chunk: Chunk,
}

impl<'a> Compiled<'a> {
    /// Opens a compiled file. The result is empty for everything else, such as source code.
    pub fn open(data: &'a [u8]) -> Option<Self> {
        Self::open_like(data, false)
    }

    /// Opens a compiled file. Whether other files of the game were repaired decides about files which could be right or not.
    pub fn open_like(data: &'a [u8], are_others_repaired: bool) -> Option<Self> {
        let unlock::Found { data, chunk, is_repaired } = unlock::unlock(data, are_others_repaired)?;
        Some(Self { data, is_repaired, chunk })
    }

    pub fn source(&self) -> Source {
        let mut printer = print::Printer::new(self.chunk.version, !self.chunk.main.has_names());
        printer.main(&self.chunk.main);
        let mut text = printer.out;
        text.push('\n');
        Source { text, failed: printer.failed, first_error: printer.first_error }
    }
}

/// Whether a file is compiled for LuaJIT, whose instructions are completely different
pub fn is_lua_jit(data: &[u8]) -> bool {
    data.starts_with(b"\x1bLJ")
}
