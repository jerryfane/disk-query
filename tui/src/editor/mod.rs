//! Text engine. Depends on `crate::types` only.
//!
//! Provides the editable [`Document`] buffer, coalesced undo/redo history,
//! indentation folding, modal [`VimMachine`], multi-language syntax highlighting
//! ([`LanguageRegistry`], [`Highlighted`], [`HighlightCache`]), markdown parsing,
//! and windowed viewport projection (`view`).

pub mod buffer;
pub mod folds;
pub mod highlight;
mod history;
pub mod markdown;
mod textops;
pub mod view;
pub mod vim;

pub use buffer::Document;
pub use highlight::{HighlightCache, Highlighted, LanguageRegistry};
pub use vim::VimMachine;
