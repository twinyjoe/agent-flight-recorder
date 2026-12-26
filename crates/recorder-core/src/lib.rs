//! Everything `recorder` does apart from its user interface.

pub mod display;
mod error;
pub mod session;
mod text;

pub use error::{Error, Result};
pub use text::RawText;
