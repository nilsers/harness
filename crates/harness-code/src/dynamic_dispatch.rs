//! Query-time dynamic-dispatch boundary detection.
//!
//! When static reference or call-graph queries return zero or very few hits,
//! scans comment- and string-blanked source bodies for dynamic dispatch sites
//! (reflection, `getattr`, computed member calls, trait-object dispatch, etc.)
//! so callers do not mistake dynamically invoked code for dead code.

use std::collections::HashSet;
use std::path::Path;

use crate::corpus::{classify_file, FileTier};
use crate::files::{
    line_of_offset, list_workspace_files, read_workspace_file, slice_utf8_safe,
    MAX_PARSE_FILE_BYTES, MAX_WORKSPACE_FILES,
};
use crate::model::DynamicDispatchWarning;
use crate::treesitter::{language_for_path, BundledLanguage};

/// Maximum number of dynamic-dispatch warnings returned per query.
pub const MAX_WARNINGS: usize = 5;

/// Blank comment bodies and string-literal interiors with ASCII spaces while
/// preserving newlines, quote delimiters, and exact byte offsets.
pub fn strip_comments_and_strings(lang: BundledLanguage, source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let hash_comments = matches!(
        lang,
        BundledLanguage::Python | BundledLanguage::Ruby | BundledLanguage::Bash
    );
    let c_comments = !hash_comments;
    let rust_lifetimes = lang == BundledLanguage::Rust;
    let backtick_strings = matches!(
        lang,
        BundledLanguage::TypeScript
            | BundledLanguage::Tsx
            | BundledLanguage::JavaScript
            | BundledLanguage::Go
            | BundledLanguage::Bash
    );
    let triple_quotes = lang == BundledLanguage::Python;

    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];

        // Line comments: `//` or `#`.
        if (c_comments && b == b'/' && bytes.get(i + 1) == Some(&b'/'))
            || (hash_comments && b == b'#')
        {
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
            continue;
        }

        // Block comments: `/* ... */`.
        if c_comments && b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            out[i] = b' ';
            out[i + 1] = b' ';
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    break;
                }
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            continue;
        }

        // Python triple-quoted strings.
        if triple_quotes
            && (b == b'"' || b == b'\'')
            && bytes.get(i + 1) == Some(&b)
            && bytes.get(i + 2) == Some(&b)
        {
            let q = b;
            i += 3;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    if bytes[i] != b'\n' {
                        out[i] = b' ';
                    }
                    if bytes[i + 1] != b'\n' {
                        out[i + 1] = b' ';
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == q && bytes.get(i + 1) == Some(&q) && bytes.get(i + 2) == Some(&q) {
                    i += 3;
                    break;
                }
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            continue;
        }

        // Rust char literals vs lifetimes: `'x'`, `'\n'`, `'\''` only.
        if rust_lifetimes && b == b'\'' {
            if let Some(end) = rust_char_literal_end(bytes, i) {
                for slot in out.iter_mut().take(end).skip(i + 1) {
                    if *slot != b'\n' {
                        *slot = b' ';
                    }
                }
                i = end + 1;
                continue;
            }
            i += 1;
            continue;
        }

        // Regular quoted strings: `"..."`, `'...'`, `` `...` ``.
        if b == b'"' || b == b'\'' || (backtick_strings && b == b'`') {
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    if bytes[i] != b'\n' {
                        out[i] = b' ';
                    }
                    if bytes[i + 1] != b'\n' {
                        out[i + 1] = b' ';
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' && q != b'`' {
                    i += 1;
                    break;
                }
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            continue;
        }

        i += 1;
    }

    String::from_utf8(out).unwrap_or_else(|_| source.to_string())
}

/// If `bytes[start]` begins a Rust char literal (`'a'`, `'\n'`, `'\u{7f}'`),
/// return the byte index of the closing `'`. Lifetimes like `'a` return `None`.
fn rust_char_literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'\'') {
        return None;
    }
    let next = *bytes.get(start + 1)?;
    if next == b'\'' || next == b'\n' {
        return None;
    }
    if next == b'\\' {
        // Escaped char literal: scan up to 12 bytes on the same line.
        let mut idx = start + 2;
        if idx < bytes.len() {
            idx += 1;
        }
        let limit = (start + 14).min(bytes.len());
        while idx < limit {
            if bytes[idx] == b'\n' {
                return None;
            }
            if bytes[idx] == b'\'' {
                return Some(idx);
            }
            idx += 1;
        }
        return None;
    }
    // Single UTF-8 scalar followed immediately by `'`.
    let ch_len = utf8_char_width(next);
    let close = start + 1 + ch_len;
    if bytes.get(close) == Some(&b'\'') {
        Some(close)
    } else {
        None
    }
}

fn utf8_char_width(first_byte: u8) -> usize {
    if first_byte < 0x80 {
        1
    } else if first_byte & 0xE0 == 0xC0 {
        2
    } else if first_byte & 0xF0 == 0xE0 {
        3
    } else {
        4
    }
}

struct DispatchPattern {
    form: &'static str,
    label: &'static str,
    needle: &'static str,
    langs: &'static [BundledLanguage],
}

const JS_TS: &[BundledLanguage] = &[
    BundledLanguage::TypeScript,
    BundledLanguage::Tsx,
    BundledLanguage::JavaScript,
];
const PY: &[BundledLanguage] = &[BundledLanguage::Python];
const RB: &[BundledLanguage] = &[BundledLanguage::Ruby];
const JVM_CS_GO: &[BundledLanguage] = &[
    BundledLanguage::Java,
    BundledLanguage::CSharp,
    BundledLanguage::Go,
];
const C_CPP: &[BundledLanguage] = &[BundledLanguage::C, BundledLanguage::Cpp];
const RUST: &[BundledLanguage] = &[BundledLanguage::Rust];

const PATTERNS: &[DispatchPattern] = &[
    DispatchPattern {
        form: "getattr",
        label: "dynamic attribute lookup",
        needle: "getattr(",
        langs: PY,
    },
    DispatchPattern {
        form: "setattr",
        label: "dynamic attribute mutation",
        needle: "setattr(",
        langs: PY,
    },
    DispatchPattern {
        form: "globals-dispatch",
        label: "globals() table dispatch",
        needle: "globals()[",
        langs: PY,
    },
    DispatchPattern {
        form: "locals-dispatch",
        label: "locals() table dispatch",
        needle: "locals()[",
        langs: PY,
    },
    DispatchPattern {
        form: "importlib",
        label: "dynamic module import",
        needle: "import_module(",
        langs: PY,
    },
    DispatchPattern {
        form: "reflect-call",
        label: "Reflect dynamic dispatch",
        needle: "Reflect.apply(",
        langs: JS_TS,
    },
    DispatchPattern {
        form: "reflect-get",
        label: "Reflect property lookup",
        needle: "Reflect.get(",
        langs: JS_TS,
    },
    DispatchPattern {
        form: "eval",
        label: "dynamic eval",
        needle: "eval(",
        langs: JS_TS,
    },
    DispatchPattern {
        form: "ruby-send",
        label: "dynamic method send",
        needle: ".send(",
        langs: RB,
    },
    DispatchPattern {
        form: "ruby-public-send",
        label: "dynamic method public_send",
        needle: ".public_send(",
        langs: RB,
    },
    DispatchPattern {
        form: "ruby-const-get",
        label: "dynamic constant lookup",
        needle: "const_get(",
        langs: RB,
    },
    DispatchPattern {
        form: "reflection-method",
        label: "reflection method lookup",
        needle: ".getMethod(",
        langs: JVM_CS_GO,
    },
    DispatchPattern {
        form: "reflection-method",
        label: "reflection method lookup",
        needle: ".getDeclaredMethod(",
        langs: JVM_CS_GO,
    },
    DispatchPattern {
        form: "reflection-method",
        label: "reflection method lookup",
        needle: ".MethodByName(",
        langs: JVM_CS_GO,
    },
    DispatchPattern {
        form: "reflection-method",
        label: "reflection method lookup",
        needle: ".GetMethod(",
        langs: JVM_CS_GO,
    },
    DispatchPattern {
        form: "dlsym",
        label: "dynamic symbol lookup",
        needle: "dlsym(",
        langs: C_CPP,
    },
    DispatchPattern {
        form: "dlsym",
        label: "dynamic symbol lookup",
        needle: "GetProcAddress(",
        langs: C_CPP,
    },
    DispatchPattern {
        form: "trait-object",
        label: "Rust trait-object dynamic dispatch",
        needle: "dyn ",
        langs: RUST,
    },
];

/// Scan a 1-based line range within `source` for dynamic-dispatch boundaries.
pub fn scan_body_boundaries(
    lang: BundledLanguage,
    path: &str,
    source: &str,
    start_line: usize,
    end_line: usize,
) -> Vec<DynamicDispatchWarning> {
    let stripped = strip_comments_and_strings(lang, source);
    let mut warnings = Vec::new();
    let mut seen: HashSet<(String, Option<String>)> = HashSet::new();

    // 1. Named language patterns.
    for pat in PATTERNS {
        if !pat.langs.contains(&lang) {
            continue;
        }
        let mut offset = 0usize;
        while let Some(rel) = stripped[offset..].find(pat.needle) {
            let abs = offset + rel;
            offset = abs + pat.needle.len();

            if !boundary_before(&stripped, abs, pat.needle) {
                continue;
            }
            let line = line_of_offset(source, abs);
            if line < start_line || line > end_line {
                continue;
            }
            let tail = line_tail(source, abs);
            let key = extract_first_quoted_key(tail).or_else(|| {
                if lang == BundledLanguage::Ruby {
                    extract_ruby_symbol_key(tail)
                } else {
                    None
                }
            });
            let dedupe_key = (pat.form.to_string(), key.clone());
            if !seen.insert(dedupe_key) {
                continue;
            }
            warnings.push(DynamicDispatchWarning {
                form: pat.form.to_string(),
                label: pat.label.to_string(),
                path: path.to_string(),
                line,
                excerpt: line_excerpt_at(source, line),
                key,
            });
            if warnings.len() >= MAX_WARNINGS {
                return warnings;
            }
        }
    }

    // 2. Computed bracket member calls `ident[expr](` in JS/TS/Python.
    if JS_TS.contains(&lang) || PY.contains(&lang) {
        scan_computed_calls(
            &stripped,
            source,
            path,
            start_line,
            end_line,
            &mut seen,
            &mut warnings,
        );
    }

    warnings.sort_by_key(|w| w.line);
    warnings.truncate(MAX_WARNINGS);
    warnings
}

/// Scan workspace source files for dynamic-dispatch sites that reference
/// `target_name` as a string/symbol key (e.g. `getattr(x, "target_name")`,
/// `handlers["target_name"]()`).
pub fn scan_workspace_string_dispatch(
    workdir: &Path,
    target_name: &str,
    limit: usize,
) -> Vec<DynamicDispatchWarning> {
    let target = target_name.trim();
    if target.len() < 2 {
        return Vec::new();
    }
    let Ok(paths) = list_workspace_files(workdir, None, MAX_WORKSPACE_FILES) else {
        return Vec::new();
    };
    let cap = limit.min(MAX_WARNINGS);
    let mut warnings = Vec::new();
    let mut seen: HashSet<(String, usize, String)> = HashSet::new();

    for path in paths {
        let Some(lang) = language_for_path(&path) else {
            continue;
        };
        let Ok(source) = read_workspace_file(workdir, &path, MAX_PARSE_FILE_BYTES) else {
            continue;
        };
        if classify_file(&path, Some(&source)) == FileTier::FixtureOrGenerated {
            continue;
        }
        if !source.contains(target) {
            continue;
        }
        let line_count = source.lines().count().max(1);
        for warning in scan_body_boundaries(lang, &path, &source, 1, line_count) {
            let matches_key = warning.key.as_deref() == Some(target);
            if !matches_key {
                continue;
            }
            if seen.insert((warning.path.clone(), warning.line, warning.form.clone())) {
                warnings.push(warning);
                if warnings.len() >= cap {
                    return warnings;
                }
            }
        }
    }
    warnings
}

fn scan_computed_calls(
    stripped: &str,
    source: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
    seen: &mut HashSet<(String, Option<String>)>,
    warnings: &mut Vec<DynamicDispatchWarning>,
) {
    let bytes = stripped.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && warnings.len() < MAX_WARNINGS {
        if bytes[i] == b'[' && i > 0 && is_ident_char(bytes[i - 1]) {
            // Find matching `]` on the same line.
            let mut j = i + 1;
            let mut depth = 1usize;
            while j < bytes.len() && bytes[j] != b'\n' && depth > 0 {
                match bytes[j] {
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if depth == 0 {
                let mut k = j;
                while k < bytes.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                    k += 1;
                }
                if bytes.get(k) == Some(&b'(') {
                    let line = line_of_offset(source, i);
                    if line >= start_line && line <= end_line {
                        let bracket_orig = source.get(i..j).unwrap_or_default();
                        let key = extract_first_quoted_key(bracket_orig);
                        let dedupe_key = ("computed-call".to_string(), key.clone());
                        if seen.insert(dedupe_key) {
                            warnings.push(DynamicDispatchWarning {
                                form: "computed-call".to_string(),
                                label: "computed member call".to_string(),
                                path: path.to_string(),
                                line,
                                excerpt: line_excerpt_at(source, line),
                                key,
                            });
                        }
                    }
                    i = k + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn boundary_before(text: &str, pos: usize, needle: &str) -> bool {
    if pos == 0 {
        return true;
    }
    let first = needle.as_bytes().first().copied().unwrap_or(b' ');
    if !is_ident_char(first) {
        return true;
    }
    let prev = text.as_bytes()[pos - 1];
    !is_ident_char(prev)
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn line_tail(source: &str, abs: usize) -> &str {
    let mut start = abs.min(source.len());
    while start > 0 && !source.is_char_boundary(start) {
        start -= 1;
    }
    let rest = &source[start..];
    match rest.find('\n') {
        Some(nl) => &rest[..nl],
        None => rest,
    }
}

fn line_excerpt_at(source: &str, line: usize) -> String {
    let text = source
        .lines()
        .nth(line.saturating_sub(1))
        .unwrap_or_default()
        .trim();
    slice_utf8_safe(text, 160).to_string()
}

fn extract_first_quoted_key(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let q = bytes[i];
        if q == b'"' || q == b'\'' || q == b'`' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == q {
                    let candidate = text.get(start..j)?;
                    if (2..=64).contains(&candidate.len())
                        && candidate.bytes().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-')
                        })
                    {
                        return Some(candidate.to_string());
                    }
                    break;
                }
                j += 1;
            }
            i = j + 1;
            continue;
        }
        i += 1;
    }
    None
}

fn extract_ruby_symbol_key(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b':' && (i == 0 || bytes[i - 1] != b':') && is_ident_char(bytes[i + 1]) {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len()
                && (is_ident_char(bytes[j]) || bytes[j] == b'?' || bytes[j] == b'!')
            {
                j += 1;
            }
            let candidate = text.get(start..j)?;
            if (2..=64).contains(&candidate.len()) {
                return Some(candidate.to_string());
            }
        }
        i += 1;
    }
    None
}
