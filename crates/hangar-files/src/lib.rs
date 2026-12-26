//! Copies files from one computer to another, as `cp` would on one: [`Found`] writes a tar archive, and [`Target`]
//! reads it. The command and the agent can each be either side.
//!
//! In the archive, a path starts with the number of what was named to be copied. What that is called stays out of it.
//!
//! What is copied belongs to who copies it, as new files would, and may be run if it could be before. An archive from a
//! bay isn't trusted: nothing in it can lead to another place than the target.

mod found;
mod target;

use std::ffi::OsStr;
use std::path::{Component, Path};

pub use found::Found;
pub use target::Target;

/// What a copy of this is called in a folder. None if all that is in it goes right into the folder, as for `.` or `src/.`.
pub fn name(path: &Path) -> Option<&OsStr> {
    // Not a component, except at the start.
    if path.as_os_str().as_encoded_bytes().ends_with(b"/.") {
        return None;
    }
    match path.components().next_back() {
        Some(Component::Normal(name)) => Some(name),
        _ => None,
    }
}
