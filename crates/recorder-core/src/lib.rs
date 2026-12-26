//! Everything `recorder` does apart from its user interface.

pub mod changes;
pub mod display;
mod error;
mod overlay;
pub mod project;
mod remove;
pub mod run;
pub mod session;
pub mod summary;
mod sys;
mod terminal;
mod text;

pub use error::{Error, Result};
pub use text::RawText;
