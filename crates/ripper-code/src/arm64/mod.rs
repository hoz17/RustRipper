//! Recovers methods from the ARM64 code which IL2CPP creates.

pub mod blocks;
mod calls;
pub(crate) mod cleanup;
pub mod decoder;
mod execute;
pub mod helpers;
pub mod layout;
pub mod lifter;
mod memory;
mod pads;
pub mod program;
mod regions;
mod splice;
mod structs;
pub mod value;
mod vectors;
mod walks;
