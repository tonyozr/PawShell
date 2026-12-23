//! Wallpaper files, whatever the platform thinks of them.
//!
//! A platform (or the config) names a file; this crate finds out what it is
//! and gives its pictures. Ordinary pictures and HEIC/HEIF files have one.
//! Apple's dynamic wallpapers are HEIC files with several, and with
//! metadata that says when each is shown: by light or dark look, by the
//! time of day, or by where the sun is.
//!
//! The parts do not know of each other, nor any of them of a platform or
//! of GPUI:
//! - [`heif`]: the container and its pictures;
//! - [`metadata`]: Apple's metadata, from the file's XMP;
//! - [`choice`]: which picture now, and when to look again;
//! - [`sun`]: where the sun is;
//! - [`Source`]: a file, opened: it ties them together.

pub mod choice;
pub mod heif;
pub mod metadata;
mod source;
pub mod sun;

pub use choice::{Choice, Conditions};
pub use metadata::Dynamic;
pub use source::Source;
