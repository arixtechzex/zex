//! Zex front end: spans, tokens, lexer, AST, parser and diagnostics.

pub mod annots;
pub mod ast;
pub mod build;
pub mod codes;
pub mod diag;
pub mod extras;
pub mod graph;
pub mod lexer;
pub mod limits;
pub mod manifest;
pub mod migrate;
pub mod parser;
pub mod printer;
pub mod span;
pub mod token;
pub mod toml;

pub use diag::{Diagnostic, Diags, Severity};
pub use span::{FileId, SourceMap, Span};
