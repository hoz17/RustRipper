//! The code of a Unity game: reads its types and turns them back into source code.

pub mod arm64;
pub mod ast;
pub mod binary;
pub mod decompile;
pub mod dotnet;
pub mod expression;
pub mod il;
pub mod il2cpp;
pub mod load;
pub mod loaded;
pub mod metadata;
pub mod model;
pub mod names;
pub mod needs;
pub mod packages;
pub mod proxies;
pub mod registry;
pub mod repair;
pub mod script_types;
pub mod shuffled;
pub mod source;
pub mod sources;
mod unmanaged;
pub mod unwind;

pub use load::{GameSource, Opened, open};
