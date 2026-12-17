//! Typed SCIP data model and protobuf decoders for `.scip` index files.
//!
//! Field numbers follow the `scip.proto` schema:
//! Index=1..3, Metadata=1..4, ToolInfo=1..3, Document=1..6,
//! Occurrence=1..10, SymbolInformation=1..7, Relationship=1..5.

use anyhow::Result;

use super::proto::{WireReader, WIRE_LEN, WIRE_VARINT};

/// Character encoding of source positions in an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionEncoding {
    Unspecified,
    Utf8,
    Utf16,
    Utf32,
}

impl Default for PositionEncoding {
    fn default() -> Self {
        Self::Unspecified
    }
}

impl PositionEncoding {
    fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::Utf8,
            2 => Self::Utf16,
            3 => Self::Utf32,
            _ => Self::Unspecified,
        }
    }
}

/// Which tool produced the index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScipToolInfo {
    pub name: String,
    pub version: String,
    pub arguments: Vec<String>,
}

/// Index metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScipMetadata {
    pub version: u32,
    pub tool: Option<ScipToolInfo>,
    pub project_root: String,
    pub text_document_encoding: PositionEncoding,
}

/// A zero-based half-open 0-based range in the document's position encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScipRange {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

/// SCIP symbol roles bitmask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SymbolRoles(pub u32);

impl SymbolRoles {
    pub const DEFINITION: u32 = 1;
    pub const IMPORT: u32 = 2;
    pub const WRITE_ACCESS: u32 = 4;
    pub const READ_ACCESS: u32 = 8;
    pub const GENERATED: u32 = 16;

    pub fn is_definition(self) -> bool {
        self.0 & Self::DEFINITION != 0
    }

    pub fn is_import(self) -> bool {
        self.0 & Self::IMPORT != 0
    }

    pub fn is_write_access(self) -> bool {
        self.0 & Self::WRITE_ACCESS != 0
    }

    pub fn is_read_access(self) -> bool {
        self.0 & Self::READ_ACCESS != 0
    }

    pub fn is_generated(self) -> bool {
        self.0 & Self::GENERATED != 0
    }
}

/// One occurrence (reference or definition) of a symbol in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipOccurrence {
    pub range: ScipRange,
    pub symbol: String,
    pub roles: SymbolRoles,
    pub syntax_kind: u32,
    pub enclosing_range: Option<ScipRange>,
    /// Typed ranges for override documentation (occurrence fields 7..=10).
    pub override_ranges: Vec<ScipRange>,
}

/// Kinds from `SymbolInformation.Kind` (partial, rest map to Other).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScipSymbolKind {
    Unspecified,
    Array,
    Singleton,
    Object,
    Property,
    Method,
    Function,
    Constructor,
    Field,
    Variable,
    Class,
    Interface,
    MethodInterface,
    VirtualInterface,
    TypeAlias,
    Enum,
    EnumMember,
    Constant,
    Struct,
    Event,
    Union,
    TypeParameter,
    Parameter,
    Other(u32),
}

impl Default for ScipSymbolKind {
    fn default() -> Self {
        Self::Unspecified
    }
}

/// A relationship between two symbols.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipRelationship {
    pub symbol: String,
    pub is_reference: bool,
    pub is_implementation: bool,
    pub is_type_definition: bool,
    pub is_definition: bool,
}

/// Documentation attached to a symbol definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScipSymbolDocumentation {
    pub text: String,
}

/// Definitions and relationships for one symbol.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScipSymbolInfo {
    pub symbol: String,
    pub documentation: ScipSymbolDocumentation,
    pub relationships: Vec<ScipRelationship>,
    pub kind: ScipSymbolKind,
    pub display_name: String,
    pub signature_documentation: ScipSymbolDocumentation,
    pub enclosing_symbol: String,
}

/// One indexed source document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipDocument {
    pub relative_path: String,
    pub occurrences: Vec<ScipOccurrence>,
    pub symbols: Vec<ScipSymbolInfo>,
    pub language: String,
    pub position_encoding: PositionEncoding,
}

/// A decoded `.scip` index file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScipIndex {
    pub metadata: ScipMetadata,
    pub documents: Vec<ScipDocument>,
    /// Field 3: external symbol strings, unused by queries.
    pub external_symbols: Vec<String>,
}

fn parse_range_3(values: &[i32]) -> Option<ScipRange> {
    match values {
        [start_line, start_col, end_line] => Some(ScipRange {
            start_line: *start_line as u32,
            start_col: *start_col as u32,
            end_line: *end_line as u32,
            end_col: end_line.saturating_add(1) as u32,
        }),
        _ => None,
    }
}

fn parse_range_4(values: &[i32]) -> Option<ScipRange> {
    match values {
        [start_line, start_col, end_line, end_col] => Some(ScipRange {
            start_line: *start_line as u32,
            start_col: *start_col as u32,
            end_line: *end_line as u32,
            end_col: *end_col as u32,
        }),
        _ => None,
    }
}

fn decode_tool_info(bytes: &[u8]) -> Result<ScipToolInfo> {
    let mut info = ScipToolInfo::default();
    let mut reader = WireReader::new(bytes);
    reader.for_each_field(|reader, field, wire_type| match (field, wire_type) {
        (1, WIRE_VARINT | WIRE_LEN) => {
            info.name = reader.read_string()?;
            Ok(())
        }
        (2, WIRE_VARINT | WIRE_LEN) => {
            info.version = reader.read_string()?;
            Ok(())
        }
        (3, WIRE_LEN) => {
            info.arguments.push(reader.read_string()?);
            Ok(())
        }
        _ => reader.skip_field(wire_type),
    })?;
    Ok(info)
}

fn decode_metadata(bytes: &[u8]) -> Result<ScipMetadata> {
    let mut meta = ScipMetadata::default();
    let mut reader = WireReader::new(bytes);
    reader.for_each_field(|reader, field, wire_type| match (field, wire_type) {
        (1, WIRE_VARINT) => {
            meta.version = reader.read_u32()?;
            Ok(())
        }
        (2, WIRE_LEN) => {
            meta.tool = Some(decode_tool_info(reader.read_bytes()?)?);
            Ok(())
        }
        (3, WIRE_VARINT | WIRE_LEN) => {
            meta.project_root = reader.read_string()?;
            Ok(())
        }
        (4, WIRE_VARINT) => {
            meta.text_document_encoding = PositionEncoding::from_i32(reader.read_i32()?);
            Ok(())
        }
        _ => reader.skip_field(wire_type),
    })?;
    Ok(meta)
}

fn decode_occurrence(bytes: &[u8]) -> Result<ScipOccurrence> {
    let mut occ = ScipOccurrence {
        range: ScipRange {
            start_line: 0,
            start_col: 0,
            end_line: 0,
            end_col: 0,
        },
        symbol: String::new(),
        roles: SymbolRoles::default(),
        syntax_kind: 0,
        enclosing_range: None,
        override_ranges: Vec::new(),
    };
    let mut range_values: Vec<i32> = Vec::new();
    let mut enclosing_values: Vec<i32> = Vec::new();
    let mut reader = WireReader::new(bytes);
    reader.for_each_field(|reader, field, wire_type| match (field, wire_type) {
        (1, wt @ (WIRE_VARINT | WIRE_LEN)) => {
            reader.read_i32_field(wt, &mut range_values)?;
            Ok(())
        }
        (2, WIRE_VARINT | WIRE_LEN) => {
            occ.symbol = reader.read_string()?;
            Ok(())
        }
        (3, WIRE_VARINT) => {
            occ.roles = SymbolRoles(reader.read_u32()?);
            Ok(())
        }
        (4, WIRE_VARINT) => {
            occ.syntax_kind = reader.read_u32()?;
            Ok(())
        }
        (5, wt @ (WIRE_VARINT | WIRE_LEN)) => {
            reader.read_i32_field(wt, &mut enclosing_values)?;
            Ok(())
        }
        (7..=10, wt @ (WIRE_VARINT | WIRE_LEN)) => {
            let mut values = Vec::new();
            reader.read_i32_field(wt, &mut values)?;
            if let Some(range) = parse_range_4(&values).or_else(|| parse_range_3(&values)) {
                occ.override_ranges.push(range);
            }
            Ok(())
        }
        _ => reader.skip_field(wire_type),
    })?;
    if let Some(range) = parse_range_4(&range_values).or_else(|| parse_range_3(&range_values)) {
        occ.range = range;
    }
    if let Some(range) = parse_range_3(&enclosing_values) {
        occ.enclosing_range = Some(range);
    }
    Ok(occ)
}

fn decode_relationship(bytes: &[u8]) -> Result<ScipRelationship> {
    let mut rel = ScipRelationship {
        symbol: String::new(),
        is_reference: false,
        is_implementation: false,
        is_type_definition: false,
        is_definition: false,
    };
    let mut reader = WireReader::new(bytes);
    reader.for_each_field(|reader, field, wire_type| match (field, wire_type) {
        (1, WIRE_VARINT | WIRE_LEN) => {
            rel.symbol = reader.read_string()?;
            Ok(())
        }
        (2, WIRE_VARINT) => {
            rel.is_reference = reader.read_u32()? != 0;
            Ok(())
        }
        (3, WIRE_VARINT) => {
            rel.is_implementation = reader.read_u32()? != 0;
            Ok(())
        }
        (4, WIRE_VARINT) => {
            rel.is_type_definition = reader.read_u32()? != 0;
            Ok(())
        }
        (5, WIRE_VARINT) => {
            rel.is_definition = reader.read_u32()? != 0;
            Ok(())
        }
        _ => reader.skip_field(wire_type),
    })?;
    Ok(rel)
}

fn decode_symbol_info(bytes: &[u8]) -> Result<ScipSymbolInfo> {
    let mut info = ScipSymbolInfo::default();
    let mut reader = WireReader::new(bytes);
    reader.for_each_field(|reader, field, wire_type| match (field, wire_type) {
        (1, WIRE_VARINT | WIRE_LEN) => {
            info.symbol = reader.read_string()?;
            Ok(())
        }
        (2, WIRE_LEN) => {
            let bytes = reader.read_bytes()?;
            let mut nested = WireReader::new(bytes);
            nested.for_each_field(|nested, inner, inner_type| match (inner, inner_type) {
                (1, WIRE_VARINT | WIRE_LEN) => {
                    info.documentation.text = nested.read_string()?;
                    Ok(())
                }
                _ => nested.skip_field(inner_type),
            })?;
            Ok(())
        }
        (3, WIRE_LEN) => {
            info.relationships
                .push(decode_relationship(reader.read_bytes()?)?);
            Ok(())
        }
        (4, WIRE_VARINT) => {
            info.kind = ScipSymbolKind::Other(reader.read_u32()?);
            Ok(())
        }
        (5, WIRE_VARINT | WIRE_LEN) => {
            info.display_name = reader.read_string()?;
            Ok(())
        }
        (6, WIRE_LEN) => {
            let bytes = reader.read_bytes()?;
            let mut nested = WireReader::new(bytes);
            nested.for_each_field(|nested, inner, inner_type| match (inner, inner_type) {
                (1, WIRE_VARINT | WIRE_LEN) => {
                    info.signature_documentation.text = nested.read_string()?;
                    Ok(())
                }
                _ => nested.skip_field(inner_type),
            })?;
            Ok(())
        }
        (7, WIRE_VARINT | WIRE_LEN) => {
            info.enclosing_symbol = reader.read_string()?;
            Ok(())
        }
        _ => reader.skip_field(wire_type),
    })?;
    Ok(info)
}

fn decode_document(bytes: &[u8]) -> Result<ScipDocument> {
    let mut doc = ScipDocument {
        relative_path: String::new(),
        occurrences: Vec::new(),
        symbols: Vec::new(),
        language: String::new(),
        position_encoding: PositionEncoding::Unspecified,
    };
    let mut reader = WireReader::new(bytes);
    reader.for_each_field(|reader, field, wire_type| match (field, wire_type) {
        (1, WIRE_VARINT | WIRE_LEN) => {
            doc.relative_path = reader.read_string()?;
            Ok(())
        }
        (2, WIRE_LEN) => {
            doc.occurrences
                .push(decode_occurrence(reader.read_bytes()?)?);
            Ok(())
        }
        (3, WIRE_LEN) => {
            doc.symbols.push(decode_symbol_info(reader.read_bytes()?)?);
            Ok(())
        }
        (4, WIRE_VARINT | WIRE_LEN) => {
            doc.language = reader.read_string()?;
            Ok(())
        }
        (5, WIRE_VARINT | WIRE_LEN) => Ok(()),
        (6, WIRE_VARINT) => {
            doc.position_encoding = PositionEncoding::from_i32(reader.read_i32()?);
            Ok(())
        }
        _ => reader.skip_field(wire_type),
    })?;
    Ok(doc)
}

/// Decode a `.scip` index file payload into a typed [`ScipIndex`].
pub fn decode_index(bytes: &[u8]) -> Result<ScipIndex> {
    let mut index = ScipIndex::default();
    let mut reader = WireReader::new(bytes);
    reader.for_each_field(|reader, field, wire_type| match (field, wire_type) {
        (1, WIRE_LEN) => {
            index.metadata = decode_metadata(reader.read_bytes()?)?;
            Ok(())
        }
        (2, WIRE_LEN) => {
            index.documents.push(decode_document(reader.read_bytes()?)?);
            Ok(())
        }
        (3, WIRE_VARINT | WIRE_LEN) => {
            index.external_symbols.push(reader.read_string()?);
            Ok(())
        }
        _ => reader.skip_field(wire_type),
    })?;
    Ok(index)
}
