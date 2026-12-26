//! Versioned binary sidecar cache for large SCIP index files.
//!
//! Encodes the decoded index payload into a compact `.hcache` file with a
//! string interning table and a SHA-256 integrity checksum. Cache misses,
//! version mismatches, and corruption silently fall back to decoding the
//! source `.scip` file; the cache never fails a user query.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::model::{
    decode_index, PositionEncoding, ScipDocument, ScipIndex, ScipMetadata, ScipOccurrence,
    ScipRange, ScipRelationship, ScipSymbolDocumentation, ScipSymbolInfo, ScipSymbolKind,
    ScipToolInfo, SymbolRoles,
};
use crate::crypto::sha256_bytes;

static SIDECAR_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Magic prefix plus format version marker.
pub const SIDECAR_MAGIC: &[u8; 8] = b"HSCIP01\0";
/// Sidecar cache format version; bump when the payload layout changes.
pub const SIDECAR_VERSION: u32 = 3;
/// Minimum source `.scip` size that justifies a sidecar cache.
pub const SIDECAR_CACHE_MIN_BYTES: u64 = 2 * 1024 * 1024;
/// Fixed header size: magic (8) + version (4) + len (8) + mtime secs (8) +
/// mtime nanos (4) + checksum (32).
pub const HEADER_LEN: usize = 64;
/// Sidecar cache file extension.
pub const SIDECAR_EXT: &str = "hcache";

fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_str(out: &mut Vec<u8>, value: &str) {
    write_u64(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

fn write_range_opt(out: &mut Vec<u8>, value: Option<&ScipRange>) {
    match value {
        Some(range) => {
            out.push(1);
            write_range(out, range);
        }
        None => out.push(0),
    }
}

fn write_bool(out: &mut Vec<u8>, value: bool) {
    out.push(u8::from(value));
}

fn read_str(bytes: &[u8], pos: &mut usize) -> Option<String> {
    let len = read_u64(bytes, pos)? as usize;
    if len > bytes.len().saturating_sub(*pos) {
        return None;
    }
    let value = std::str::from_utf8(&bytes[*pos..*pos + len]).ok()?;
    *pos += len;
    Some(value.to_string())
}

fn read_range_opt(bytes: &[u8], pos: &mut usize) -> Option<Option<ScipRange>> {
    let present = *bytes.get(*pos)?;
    *pos += 1;
    match present {
        0 => Some(None),
        1 => Some(Some(read_range(bytes, pos)?)),
        _ => None,
    }
}

fn read_bool(bytes: &[u8], pos: &mut usize) -> Option<bool> {
    match *bytes.get(*pos)? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn read_u32(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    if *pos + 4 > bytes.len() {
        return None;
    }
    let value = u32::from_le_bytes([
        bytes[*pos],
        bytes[*pos + 1],
        bytes[*pos + 2],
        bytes[*pos + 3],
    ]);
    *pos += 4;
    Some(value)
}

fn read_u64(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    if *pos + 8 > bytes.len() {
        return None;
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes[*pos..*pos + 8]);
    *pos += 8;
    Some(u64::from_le_bytes(buf))
}

fn write_range(out: &mut Vec<u8>, range: &ScipRange) {
    write_u32(out, range.start_line);
    write_u32(out, range.start_col);
    write_u32(out, range.end_line);
    write_u32(out, range.end_col);
}

fn read_range(bytes: &[u8], pos: &mut usize) -> Option<ScipRange> {
    Some(ScipRange {
        start_line: read_u32(bytes, pos)?,
        start_col: read_u32(bytes, pos)?,
        end_line: read_u32(bytes, pos)?,
        end_col: read_u32(bytes, pos)?,
    })
}

fn encoding_to_u8(encoding: PositionEncoding) -> u8 {
    match encoding {
        PositionEncoding::Unspecified => 0,
        PositionEncoding::Utf8 => 1,
        PositionEncoding::Utf16 => 2,
        PositionEncoding::Utf32 => 3,
    }
}

fn encoding_from_u8(value: u8) -> Option<PositionEncoding> {
    match value {
        0 => Some(PositionEncoding::Unspecified),
        1 => Some(PositionEncoding::Utf8),
        2 => Some(PositionEncoding::Utf16),
        3 => Some(PositionEncoding::Utf32),
        _ => None,
    }
}

fn kind_to_u64(kind: &ScipSymbolKind) -> u64 {
    match kind {
        ScipSymbolKind::Unspecified => 0,
        ScipSymbolKind::Array => 1,
        ScipSymbolKind::Singleton => 2,
        ScipSymbolKind::Object => 3,
        ScipSymbolKind::Property => 4,
        ScipSymbolKind::Method => 5,
        ScipSymbolKind::Function => 6,
        ScipSymbolKind::Constructor => 7,
        ScipSymbolKind::Field => 8,
        ScipSymbolKind::Variable => 9,
        ScipSymbolKind::Class => 10,
        ScipSymbolKind::Interface => 11,
        ScipSymbolKind::MethodInterface => 12,
        ScipSymbolKind::VirtualInterface => 13,
        ScipSymbolKind::TypeAlias => 14,
        ScipSymbolKind::Enum => 15,
        ScipSymbolKind::EnumMember => 16,
        ScipSymbolKind::Constant => 17,
        ScipSymbolKind::Struct => 18,
        ScipSymbolKind::Event => 19,
        ScipSymbolKind::Union => 20,
        ScipSymbolKind::TypeParameter => 21,
        ScipSymbolKind::Parameter => 22,
        ScipSymbolKind::Other(n) => (1u64 << 32) | u64::from(*n),
    }
}

fn kind_from_u64(value: u64) -> ScipSymbolKind {
    if value >> 32 == 1 {
        return ScipSymbolKind::Other(value as u32);
    }
    match value {
        0 => ScipSymbolKind::Unspecified,
        1 => ScipSymbolKind::Array,
        2 => ScipSymbolKind::Singleton,
        3 => ScipSymbolKind::Object,
        4 => ScipSymbolKind::Property,
        5 => ScipSymbolKind::Method,
        6 => ScipSymbolKind::Function,
        7 => ScipSymbolKind::Constructor,
        8 => ScipSymbolKind::Field,
        9 => ScipSymbolKind::Variable,
        10 => ScipSymbolKind::Class,
        11 => ScipSymbolKind::Interface,
        12 => ScipSymbolKind::MethodInterface,
        13 => ScipSymbolKind::VirtualInterface,
        14 => ScipSymbolKind::TypeAlias,
        15 => ScipSymbolKind::Enum,
        16 => ScipSymbolKind::EnumMember,
        17 => ScipSymbolKind::Constant,
        18 => ScipSymbolKind::Struct,
        19 => ScipSymbolKind::Event,
        20 => ScipSymbolKind::Union,
        21 => ScipSymbolKind::TypeParameter,
        22 => ScipSymbolKind::Parameter,
        _ => ScipSymbolKind::Unspecified,
    }
}

fn mtime_parts(mtime: std::time::SystemTime) -> (u64, u32) {
    match mtime.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => (duration.as_secs(), duration.subsec_nanos()),
        Err(_) => (0, 0),
    }
}

fn mtime_from_parts(secs: u64, nanos: u32) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::new(secs, nanos)
}

/// Encode a decoded index into sidecar payload bytes.
pub fn encode_sidecar(index: &ScipIndex) -> Vec<u8> {
    use std::collections::HashMap;

    let mut out = Vec::new();
    let mut table: Vec<String> = Vec::new();
    let mut ids: HashMap<String, u64> = HashMap::new();

    write_u32(&mut out, index.metadata.version);
    write_u32(
        &mut out,
        encoding_to_u8(index.metadata.text_document_encoding) as u32,
    );
    write_str(&mut out, &index.metadata.project_root);
    match &index.metadata.tool {
        Some(tool) => {
            out.push(1);
            write_str(&mut out, &tool.name);
            write_str(&mut out, &tool.version);
        }
        None => out.push(0),
    }
    write_u64(&mut out, index.documents.len() as u64);
    for doc in &index.documents {
        write_str(&mut out, &doc.relative_path);
        write_u32(&mut out, encoding_to_u8(doc.position_encoding) as u32);
        write_str(&mut out, &doc.language);
        write_u64(&mut out, doc.occurrences.len() as u64);
        for occ in &doc.occurrences {
            write_range(&mut out, &occ.range);
            let id = match ids.get(&occ.symbol) {
                Some(id) => *id,
                None => {
                    let id = table.len() as u64;
                    table.push(occ.symbol.clone());
                    ids.insert(occ.symbol.clone(), id);
                    id
                }
            };
            write_u64(&mut out, id);
            write_u32(&mut out, occ.roles.0);
            write_u32(&mut out, occ.syntax_kind);
            write_range_opt(&mut out, occ.enclosing_range.as_ref());
        }
        write_u64(&mut out, doc.symbols.len() as u64);
        for info in &doc.symbols {
            let symbol_id = match ids.get(&info.symbol) {
                Some(id) => *id,
                None => {
                    let id = table.len() as u64;
                    table.push(info.symbol.clone());
                    ids.insert(info.symbol.clone(), id);
                    id
                }
            };
            write_u64(&mut out, symbol_id);
            write_str(&mut out, &info.documentation.text);
            write_str(&mut out, &info.display_name);
            write_u64(&mut out, kind_to_u64(&info.kind));
            write_str(&mut out, &info.signature_documentation.text);
            let enclosing_id = match ids.get(&info.enclosing_symbol) {
                Some(id) => *id,
                None => {
                    let id = table.len() as u64;
                    table.push(info.enclosing_symbol.clone());
                    ids.insert(info.enclosing_symbol.clone(), id);
                    id
                }
            };
            write_u64(&mut out, enclosing_id);
            write_u64(&mut out, info.relationships.len() as u64);
            for rel in &info.relationships {
                let rel_id = match ids.get(&rel.symbol) {
                    Some(id) => *id,
                    None => {
                        let id = table.len() as u64;
                        table.push(rel.symbol.clone());
                        ids.insert(rel.symbol.clone(), id);
                        id
                    }
                };
                write_u64(&mut out, rel_id);
                write_bool(&mut out, rel.is_reference);
                write_bool(&mut out, rel.is_implementation);
                write_bool(&mut out, rel.is_type_definition);
                write_bool(&mut out, rel.is_definition);
            }
        }
    }
    write_u64(&mut out, table.len() as u64);
    for value in &table {
        write_str(&mut out, value);
    }
    out
}

struct RawOccurrence {
    range: ScipRange,
    symbol_id: u64,
    roles: SymbolRoles,
    syntax_kind: u32,
    enclosing_range: Option<ScipRange>,
}

struct RawRelationship {
    symbol_id: u64,
    is_reference: bool,
    is_implementation: bool,
    is_type_definition: bool,
    is_definition: bool,
}

struct RawSymbol {
    symbol_id: u64,
    documentation: String,
    display_name: String,
    kind: ScipSymbolKind,
    signature_documentation: String,
    enclosing_id: u64,
    relationships: Vec<RawRelationship>,
}

struct RawDocument {
    relative_path: String,
    position_encoding: PositionEncoding,
    language: String,
    occurrences: Vec<RawOccurrence>,
    symbols: Vec<RawSymbol>,
}

/// Decode sidecar payload bytes into a `ScipIndex`; `None` when malformed.
pub fn decode_sidecar(bytes: &[u8]) -> Option<ScipIndex> {
    let mut pos = 0usize;

    let version = read_u32(bytes, &mut pos)?;
    let text_document_encoding = encoding_from_u8(read_u32(bytes, &mut pos)? as u8)?;
    let project_root = read_str(bytes, &mut pos)?;
    let tool = match *bytes.get(pos)? {
        0 => {
            pos += 1;
            None
        }
        1 => {
            pos += 1;
            Some(ScipToolInfo {
                name: read_str(bytes, &mut pos)?,
                version: read_str(bytes, &mut pos)?,
                arguments: Vec::new(),
            })
        }
        _ => return None,
    };
    let metadata = ScipMetadata {
        version,
        tool,
        project_root,
        text_document_encoding,
    };

    let doc_count = read_u64(bytes, &mut pos)?;
    if doc_count > 1_000_000 {
        return None;
    }
    let mut raw_docs: Vec<RawDocument> = Vec::new();

    for _ in 0..doc_count {
        let relative_path = read_str(bytes, &mut pos)?;
        let position_encoding = encoding_from_u8(read_u32(bytes, &mut pos)? as u8)?;
        let language = read_str(bytes, &mut pos)?;

        let occ_count = read_u64(bytes, &mut pos)?;
        if occ_count > 10_000_000 {
            return None;
        }
        let mut occurrences = Vec::with_capacity(usize::try_from(occ_count).ok()?);
        for _ in 0..occ_count {
            let range = read_range(bytes, &mut pos)?;
            let symbol_id = read_u64(bytes, &mut pos)?;
            let roles = SymbolRoles(read_u32(bytes, &mut pos)?);
            let syntax_kind = read_u32(bytes, &mut pos)?;
            let enclosing_range = read_range_opt(bytes, &mut pos)?;
            occurrences.push(RawOccurrence {
                range,
                symbol_id,
                roles,
                syntax_kind,
                enclosing_range,
            });
        }

        let sym_count = read_u64(bytes, &mut pos)?;
        if sym_count > 10_000_000 {
            return None;
        }
        let mut symbols = Vec::with_capacity(usize::try_from(sym_count).ok()?);
        for _ in 0..sym_count {
            let symbol_id = read_u64(bytes, &mut pos)?;
            let documentation = read_str(bytes, &mut pos)?;
            let display_name = read_str(bytes, &mut pos)?;
            let kind = kind_from_u64(read_u64(bytes, &mut pos)?);
            let signature_documentation = read_str(bytes, &mut pos)?;
            let enclosing_id = read_u64(bytes, &mut pos)?;
            let rel_count = read_u64(bytes, &mut pos)?;
            if rel_count > 10_000_000 {
                return None;
            }
            let mut relationships = Vec::with_capacity(usize::try_from(rel_count).ok()?);
            for _ in 0..rel_count {
                let rel_id = read_u64(bytes, &mut pos)?;
                relationships.push(RawRelationship {
                    symbol_id: rel_id,
                    is_reference: read_bool(bytes, &mut pos)?,
                    is_implementation: read_bool(bytes, &mut pos)?,
                    is_type_definition: read_bool(bytes, &mut pos)?,
                    is_definition: read_bool(bytes, &mut pos)?,
                });
            }
            symbols.push(RawSymbol {
                symbol_id,
                documentation,
                display_name,
                kind,
                signature_documentation,
                enclosing_id,
                relationships,
            });
        }
        raw_docs.push(RawDocument {
            relative_path,
            position_encoding,
            language,
            occurrences,
            symbols,
        });
    }

    let table_count = read_u64(bytes, &mut pos)?;
    if table_count > 10_000_000 {
        return None;
    }
    let mut table: Vec<String> = Vec::with_capacity(usize::try_from(table_count).ok()?);
    for _ in 0..table_count {
        table.push(read_str(bytes, &mut pos)?);
    }
    if pos != bytes.len() {
        return None;
    }

    let resolve = |id: u64| -> Option<String> { table.get(usize::try_from(id).ok()?).cloned() };

    let documents = raw_docs
        .into_iter()
        .map(|doc| {
            let RawDocument {
                relative_path,
                position_encoding,
                language,
                occurrences,
                symbols,
            } = doc;
            let mut resolved_occurrences: Vec<ScipOccurrence> =
                Vec::with_capacity(occurrences.len());
            for RawOccurrence {
                range,
                symbol_id,
                roles,
                syntax_kind,
                enclosing_range,
            } in occurrences
            {
                let symbol = match resolve(symbol_id) {
                    Some(symbol) => symbol,
                    None => return None,
                };
                resolved_occurrences.push(ScipOccurrence {
                    range,
                    symbol,
                    roles,
                    syntax_kind,
                    enclosing_range,
                });
            }
            let mut resolved_symbols: Vec<ScipSymbolInfo> = Vec::with_capacity(symbols.len());
            for RawSymbol {
                symbol_id,
                documentation,
                display_name,
                kind,
                signature_documentation,
                enclosing_id,
                relationships,
            } in symbols
            {
                let symbol = match resolve(symbol_id) {
                    Some(symbol) => symbol,
                    None => return None,
                };
                let enclosing_symbol = match resolve(enclosing_id) {
                    Some(enclosing) => enclosing,
                    None => return None,
                };
                let mut resolved_rels = Vec::with_capacity(relationships.len());
                for RawRelationship {
                    symbol_id: rel_id,
                    is_reference,
                    is_implementation,
                    is_type_definition,
                    is_definition,
                } in relationships
                {
                    let rel_symbol = match resolve(rel_id) {
                        Some(rel_symbol) => rel_symbol,
                        None => return None,
                    };
                    resolved_rels.push(ScipRelationship {
                        symbol: rel_symbol,
                        is_reference,
                        is_implementation,
                        is_type_definition,
                        is_definition,
                    });
                }
                resolved_symbols.push(ScipSymbolInfo {
                    symbol,
                    documentation: ScipSymbolDocumentation {
                        text: documentation,
                    },
                    relationships: resolved_rels,
                    kind,
                    display_name,
                    signature_documentation: ScipSymbolDocumentation {
                        text: signature_documentation,
                    },
                    enclosing_symbol,
                });
            }
            Some(ScipDocument {
                relative_path,
                occurrences: resolved_occurrences,
                symbols: resolved_symbols,
                language,
                position_encoding,
            })
        })
        .collect::<Option<Vec<ScipDocument>>>()?;

    Some(ScipIndex {
        metadata,
        documents,
        external_symbols: Vec::new(),
    })
}

/// Cache file path for one source `.scip` file.
pub fn sidecar_path(source: &Path) -> PathBuf {
    let name = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "index".to_string());
    source.with_file_name(format!("{name}.{SIDECAR_EXT}"))
}

/// Encode, checksum, and atomically write the sidecar cache for a source file.
pub fn write_sidecar(source: &Path, mtime: std::time::SystemTime, index: &ScipIndex) -> bool {
    let source_len = source.metadata().map(|m| m.len()).unwrap_or(0);
    write_sidecar_with_meta(source, source_len, mtime, index)
}

fn write_sidecar_with_meta(
    source: &Path,
    source_len: u64,
    mtime: std::time::SystemTime,
    index: &ScipIndex,
) -> bool {
    let payload = encode_sidecar(index);
    let checksum = sha256_bytes(&payload);
    let (secs, nanos) = mtime_parts(mtime);

    let mut file = Vec::with_capacity(HEADER_LEN + payload.len());
    file.extend_from_slice(SIDECAR_MAGIC);
    write_u32(&mut file, SIDECAR_VERSION);
    write_u64(&mut file, source_len);
    write_u64(&mut file, secs);
    write_u32(&mut file, nanos);
    file.extend_from_slice(&checksum);
    file.extend_from_slice(&payload);

    let target = sidecar_path(source);
    let seq = SIDECAR_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = target.with_extension(format!(
        "tmp.{}.{}.{}",
        std::process::id(),
        seq,
        SIDECAR_EXT
    ));
    if std::fs::write(&tmp, &file).is_err() {
        return false;
    }
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

fn load_sidecar_matching(
    source: &Path,
    expected_len: u64,
    expected_mtime: std::time::SystemTime,
) -> Option<ScipIndex> {
    let raw = std::fs::read(sidecar_path(source)).ok()?;
    if raw.len() < HEADER_LEN {
        return None;
    }
    if &raw[..8] != SIDECAR_MAGIC {
        return None;
    }
    let mut pos = 8usize;
    let version = read_u32(&raw, &mut pos)?;
    if version != SIDECAR_VERSION {
        return None;
    }
    let source_len = read_u64(&raw, &mut pos)?;
    let secs = read_u64(&raw, &mut pos)?;
    let nanos = read_u32(&raw, &mut pos)?;
    if pos + 32 > raw.len() {
        return None;
    }
    let checksum = &raw[pos..pos + 32];
    pos += 32;

    if expected_len != source_len || expected_mtime != mtime_from_parts(secs, nanos) {
        return None;
    }

    let payload = &raw[pos..];
    if sha256_bytes(payload) != *checksum {
        return None;
    }

    decode_sidecar(payload)
}

/// Load a cached index when the source is large enough and the cache is a
/// valid, current hit. Corruption, truncation, and stale metadata return
/// `None` so callers can decode the source and rewrite the cache.
pub fn load_sidecar(source: &Path) -> Option<ScipIndex> {
    let source_meta = std::fs::metadata(source).ok()?;
    let source_mtime = source_meta.modified().ok()?;
    load_sidecar_matching(source, source_meta.len(), source_mtime)
}

/// Try the sidecar cache for one discovered index file; fall back to decoding
/// the source from a single open file descriptor so the sidecar header always
/// matches the exact decoded payload bytes.
pub fn load_index_with_cache(source: &Path) -> Option<ScipIndex> {
    let mut file = std::fs::File::open(source).ok()?;
    let meta = file.metadata().ok()?;
    let len = meta.len();
    let mtime = meta.modified().ok();
    if len >= SIDECAR_CACHE_MIN_BYTES {
        if let Some(mtime) = mtime {
            if let Some(index) = load_sidecar_matching(source, len, mtime) {
                return Some(index);
            }
        }
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.read_to_end(&mut bytes).ok()?;
    let index = decode_index(&bytes).ok()?;
    if bytes.len() as u64 == len && len >= SIDECAR_CACHE_MIN_BYTES {
        if let Some(mtime) = mtime {
            let path_unchanged = std::fs::metadata(source)
                .ok()
                .and_then(|cur| Some((cur.len(), cur.modified().ok()?)))
                == Some((len, mtime));
            let fd_unchanged = file
                .metadata()
                .ok()
                .and_then(|cur| Some((cur.len(), cur.modified().ok()?)))
                == Some((len, mtime));
            if path_unchanged && fd_unchanged {
                write_sidecar_with_meta(source, len, mtime, &index);
            }
        }
    }
    Some(index)
}
