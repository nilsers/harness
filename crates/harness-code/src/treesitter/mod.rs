//! Tree-sitter structural code intelligence: outlines, symbol slices,
//! syntax checks, and workspace navigation. Always fresh, zero install.

pub mod queries;

mod diagnostics;
mod extract;
mod lang;
mod ops;
pub(crate) mod parse;
mod workspace;

pub(crate) use diagnostics::check;

pub use lang::{bundled_language_names, language_for_path, BundledLanguage};
pub use ops::{
    definitions_for, find_identifier_refs, identifier_at, parse_location_target, parse_source,
};
pub(crate) use ops::{enclosing_symbol_at_line, outline, show};
pub(crate) use workspace::{callees, callers, def, impact, impls, map, refs, search};

pub(crate) use parse::parse_file;
