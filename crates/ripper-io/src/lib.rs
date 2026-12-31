//! Reads the files of Unity games: folders and archives, asset bundles, serialized files and the values of their objects.

pub mod bundle;
mod china;
pub mod cipher;
mod error;
pub mod files;
mod reader;
pub mod serialized;
pub mod tpk;
pub mod types;
pub mod value;
mod version;

pub use bytes::Bytes;
pub use error::{Error, Result};
pub use reader::Reader;
pub use value::{Pointer, Value};
pub use version::{ReleaseKind, UnityVersion};
