//! Everything `recorder` does apart from its user interface.

pub mod changes;
pub mod display;
mod error;
mod overlay;
pub mod project;
pub mod run;
pub mod session;
pub mod summary;
mod sys;
mod text;

pub use error::{Error, Result};
pub use text::RawText;
