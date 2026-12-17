//! Workspace file access helpers: path normalization, traversal guards,
//! and UTF-8 boundary safe line/slice extraction.

use std::path::{Component, Path};

use anyhow::{bail, Result};

/// Hard cap for parsing any single file.
pub const MAX_PARSE_FILE_BYTES: usize = 1024 * 1024;

/// Default cap for reading a workspace file as text.
pub const DEFAULT_FILE_READ_BYTES: usize = 2 * 1024 * 1024;

/// Normalize a workspace-relative path: `\` → `/`, strip leading `./`,
/// reject absolute paths and `..` traversal components.
pub fn normalize_rel_path(path: &str) -> Result<String> {
    let replaced = path.replace('\\', "/");
    let candidate = replaced.strip_prefix("./").unwrap_or(&replaced);
    let candidate = candidate.trim_start_matches('/');
    if Path::new(&replaced).is_absolute() {
        bail!("absolute paths are not allowed: {path}");
    }
    let mut cleaned = String::new();
    let mut saw_component = false;
    for component in Path::new(candidate).components() {
        match component {
            Component::Normal(part) => {
                if saw_component {
                    cleaned.push('/');
                }
                cleaned.push_str(&part.to_string_lossy());
                saw_component = true;
            }
            Component::CurDir => {}
            Component::ParentDir => bail!("path traversal is not allowed: {path}"),
            Component::Prefix(..) | Component::RootDir => {
                bail!("absolute paths are not allowed: {path}")
            }
        }
    }
    if cleaned.is_empty() {
        bail!("empty or invalid path: {path}");
    }
    Ok(cleaned)
}

/// Read a workspace file with a size cap and boundary check.
pub fn read_workspace_file(workdir: &Path, rel_path: &str, max_bytes: usize) -> Result<String> {
    let rel = normalize_rel_path(rel_path)?;
    let full = workdir.join(&rel);
    let metadata = std::fs::metadata(&full)
        .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", full.display()))?;
    if metadata.len() as usize > max_bytes {
        bail!(
            "{} is too large to parse ({} bytes > {max_bytes} byte cap)",
            rel,
            metadata.len()
        );
    }
    let bytes =
        std::fs::read(&full).map_err(|e| anyhow::anyhow!("cannot read {}: {e}", full.display()))?;
    String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("{rel} is not valid UTF-8 text"))
}

/// Slice a line to at most `max_bytes`, never splitting a UTF-8 character.
pub fn slice_utf8_safe(line: &str, max_bytes: usize) -> &str {
    if line.len() <= max_bytes {
        return line;
    }
    let mut end = max_bytes.min(line.len());
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

/// Extract 1-based inclusive lines with `cat -n` style numbering.
/// Returns the numbered text and the number of omitted lines.
pub fn extract_numbered_lines(
    content: &str,
    start_line: usize,
    end_line: usize,
    max_lines: usize,
) -> (String, usize) {
    if start_line == 0 || end_line < start_line {
        return (String::new(), 0);
    }
    let mut out = String::new();
    let mut emitted = 0usize;
    let mut omitted = 0usize;
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if line_no < start_line {
            continue;
        }
        if line_no > end_line {
            break;
        }
        if emitted >= max_lines {
            omitted += 1;
            continue;
        }
        out.push_str(&format!("{line_no:>6} │ {}\n", slice_utf8_safe(line, 500)));
        emitted += 1;
    }
    (out, omitted)
}

/// Line number of a 0-based byte offset (1-based result).
pub fn line_of_offset(content: &str, offset: usize) -> usize {
    let offset = offset.min(content.len());
    let mut line = 1;
    for (idx, ch) in content.char_indices() {
        if idx >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
        }
    }
    line
}

/// Column (1-based, in chars) of a 0-based byte offset within its line.
pub fn column_of_offset(content: &str, offset: usize) -> usize {
    let offset = offset.min(content.len());
    let line_start = content[..offset]
        .rfind('\n')
        .map(|idx| idx + 1)
        .unwrap_or(0);
    content[line_start..offset].chars().count() + 1
}
