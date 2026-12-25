//! Symbol-key parsing and document cache helpers for SCIP queries.

use std::collections::HashMap;
use std::path::Path;
use std::time::SystemTime;

use super::model::{PositionEncoding, ScipIndex, ScipRange, SymbolRoles};
use crate::files::{read_workspace_file, slice_utf8_safe};
use crate::model::{LineSpan, SymbolKind};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum SymbolKey {
    Global(String),
    Local {
        index_id: usize,
        doc_id: usize,
        symbol: String,
    },
}

pub(super) fn parse_symbol_key(symbol: &str) -> SymbolKey {
    if let Some(rest) = symbol.strip_prefix("local ") {
        let mut parts = rest.splitn(3, ' ');
        let (Some(index_id), Some(doc_id), Some(sym)) = (
            parts.next().and_then(|p| p.parse::<usize>().ok()),
            parts.next().and_then(|p| p.parse::<usize>().ok()),
            parts.next(),
        ) else {
            return SymbolKey::Global(symbol.to_string());
        };
        return SymbolKey::Local {
            index_id,
            doc_id,
            symbol: sym.to_string(),
        };
    }
    SymbolKey::Global(symbol.to_string())
}

pub(super) fn symbol_short_name(symbol: &str) -> &str {
    match symbol.split_once(" ") {
        Some((_, tail)) => tail,
        None => symbol,
    }
}

/// Last identifier segment of a SCIP id, tolerating ids without a `:`
/// descriptor separator. rust-analyzer emits ids like
/// `rust-analyzer cargo harness 1.9.0 code/scip/indexer/run_indexers().`;
/// the short name is the text after the last `/`, with descriptor suffixes
/// such as `()` removed.
pub(super) fn symbol_last_identifier(symbol: &str) -> &str {
    let short = symbol_short_name(symbol);
    let tail = short.rsplit('/').next().unwrap_or(short);
    match tail.split_once('(') {
        Some((head, _)) => head,
        None => tail,
    }
}

pub(super) fn symbol_descriptive_name(symbol: &str) -> &str {
    match symbol.rsplit_once('/') {
        Some((_, tail)) => tail,
        None => symbol,
    }
}

/// Last path segment of a SCIP id, e.g. `Animal` for `scheme h#./a.rs:Animal`.
pub(super) fn symbol_identifier_name(symbol: &str) -> &str {
    match symbol.rsplit_once(':') {
        Some((_, tail)) => tail,
        None => symbol_last_identifier(symbol),
    }
}

/// Strip trailing SCIP descriptor suffixes: `()` for functions and methods,
/// `#` for types (rust-analyzer emits `Greeter#`, `shapes/Animal#`).
pub(super) fn strip_descriptor_suffix(segment: &str) -> &str {
    let trimmed = segment.split('(').next().unwrap_or(segment);
    trimmed.strip_suffix('#').unwrap_or(trimmed)
}

/// Compare a SCIP id with a bare name: `scheme h#./a.rs:alpha().` matches
/// `alpha`, `alpha()`, and `alpha().` because descriptors are ignored.
pub(super) fn symbol_name_matches(symbol: &str, name: &str) -> bool {
    let identifier = symbol_identifier_name(symbol);
    strip_descriptor_suffix(identifier) == name
}

/// A loaded document with its owning index metadata.

#[derive(Debug, Clone)]
pub(super) struct LoadedDoc {
    pub(super) rel_path: String,
    pub(super) index_mtime: Option<SystemTime>,
    pub(super) encoding: PositionEncoding,
    /// Definition occurrences (with roles) for this document.
    pub(super) definitions: Vec<ScipOccurrenceEntry>,
    /// All occurrences (with roles) for this document.
    pub(super) occurrences: Vec<ScipOccurrenceEntry>,
    /// Symbol info keyed by symbol string.
    pub(super) symbols: HashMap<String, ScipSymbolInfoEntry>,
    /// Maps document position in `ScipWorkspace::docs` for local keys.
    pub(super) symbol_index: usize,
}

#[derive(Debug, Clone)]
pub(super) struct ScipOccurrenceEntry {
    pub(super) range: ScipRange,
    pub(super) enclosing_range: Option<ScipRange>,
    pub(super) symbol: String,
    pub(super) roles: SymbolRoles,
    pub(super) span: LineSpan,
}

#[derive(Debug, Clone)]
pub(super) struct ScipSymbolInfoEntry {
    pub(super) display_name: String,
    pub(super) kind: u32,
    pub(super) signature_documentation: String,
    pub(super) enclosing_symbol: String,
    pub(super) relationships: Vec<ScipRelEntry>,
}

#[derive(Debug, Clone)]
pub(super) struct ScipRelEntry {
    pub(super) symbol: String,
    pub(super) is_implementation: bool,
    pub(super) is_type_definition: bool,
}

pub(super) fn normalize_rel_path(rel: &str, root_prefix: Option<&str>) -> String {
    let cleaned = rel.trim_start_matches("./");
    match root_prefix {
        Some(prefix) => {
            let prefix = prefix.trim_matches('/');
            let prefix = prefix.trim_end_matches('/');
            if prefix.is_empty() {
                return cleaned.to_string();
            }
            match cleaned.strip_prefix(prefix) {
                Some(rest) => rest.trim_start_matches('/').to_string(),
                None => cleaned.to_string(),
            }
        }
        None => cleaned.to_string(),
    }
}

pub(super) fn mtime_of(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

pub(super) fn doc_is_stale(doc: &LoadedDoc, workdir: &Path) -> bool {
    let doc_mtime = match mtime_of(&workdir.join(&doc.rel_path)) {
        Some(mtime) => mtime,
        None => return true,
    };
    match doc.index_mtime {
        Some(index_mtime) => doc_mtime > index_mtime,
        None => true,
    }
}

pub(super) fn encoding_from_index(
    index: &ScipIndex,
    doc: &super::model::ScipDocument,
) -> PositionEncoding {
    match doc.position_encoding {
        PositionEncoding::Unspecified => index.metadata.text_document_encoding,
        other => other,
    }
}

pub(super) fn scip_kind_to_symbol_kind(kind: u32) -> SymbolKind {
    match kind {
        0 => SymbolKind::Other,
        2 => SymbolKind::Other,        // Object
        4 => SymbolKind::Variable,     // Property
        6..=7 => SymbolKind::Function, // Method / Function
        8..=9 => SymbolKind::Variable, // Constructor / Field -> Variable-ish
        10 => SymbolKind::Class,
        11..=13 => SymbolKind::Trait, // Interface / MethodInterface / VirtualInterface
        14 => SymbolKind::Other,      // TypeAlias
        15 => SymbolKind::Enum,
        16 => SymbolKind::Constant, // EnumMember
        17 => SymbolKind::Constant,
        18 => SymbolKind::Struct,
        19 => SymbolKind::Other,    // Event
        20 => SymbolKind::Other,    // Union
        21 => SymbolKind::Other,    // TypeParameter
        22 => SymbolKind::Variable, // Parameter
        _ => SymbolKind::Other,
    }
}

pub(super) fn range_to_span(range: &ScipRange) -> LineSpan {
    LineSpan {
        start_line: range.start_line as usize + 1,
        end_line: range.end_line.max(range.start_line) as usize + 1,
    }
}

pub(super) fn user_col_to_bytes(line: &str, col: usize, encoding: PositionEncoding) -> usize {
    let max = line.len();
    match encoding {
        PositionEncoding::Utf16 => {
            let mut utf16_units = 0usize;
            for (byte_idx, ch) in line.char_indices() {
                if utf16_units >= col {
                    return byte_idx;
                }
                utf16_units += ch.len_utf16();
            }
            max
        }
        PositionEncoding::Utf32 | PositionEncoding::Unspecified | PositionEncoding::Utf8 => {
            col.min(max)
        }
    }
}

pub(super) fn line_excerpt(workdir: &Path, doc: &LoadedDoc, range: &ScipRange) -> String {
    let source = match read_workspace_file(workdir, &doc.rel_path, 1 << 20) {
        Ok(source) => source,
        Err(_) => return String::new(),
    };
    let line = match source.lines().nth(range.start_line as usize) {
        Some(line) => line,
        None => return String::new(),
    };
    let byte_col = user_col_to_bytes(line, range.start_col as usize, doc.encoding);
    let rest = &line[byte_col.min(line.len())..];
    slice_utf8_safe(rest.trim_start(), 160).to_string()
}
