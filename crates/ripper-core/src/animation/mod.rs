//! Turns animations back into the form which the editor uses.
//!
//! Games contain the curves of a clip as a list of numbers, together with checksums of the paths of the objects and fields which they
//! change. The editor needs one curve for each field, with its name. The states of animator controllers are numbered lists in games. In
//! the editor, each state, transition and blend tree is an object of its own.

mod clip;
mod controller;
mod muscles;
mod names;

pub use clip::fill_clip;
pub use controller::{NEW_OBJECT, NewObject, build_controller};
pub use names::{Names, checksum, name_with_checksum};
