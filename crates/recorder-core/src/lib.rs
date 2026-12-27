//! Everything `recorder` does apart from its user interface.

pub mod changes;
pub mod claude;
mod commands;
pub mod diff;
pub mod display;
mod error;
pub mod helper;
pub mod history;
mod journal;
pub mod keep;
pub mod log;
mod overlay;
pub mod project;
mod remove;
pub mod run;
pub mod session;
mod stage;
pub mod summary;
mod sys;
mod terminal;
mod text;
mod tree;

pub use error::{Error, Result};
pub use text::RawText;
