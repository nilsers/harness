//! Tree-sitter structural code intelligence: outlines, symbol slices,
//! syntax checks, and workspace navigation. Always fresh, zero install.

pub mod queries;

use std::path::Path;

use anyhow::{bail, Result};
use tree_sitter::{Node, Parser, Tree};

use super::files::{
    extract_numbered_lines, read_workspace_file, slice_utf8_safe, MAX_PARSE_FILE_BYTES,
};
use super::model::*;

/// Languages with bundled Tree-sitter grammars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BundledLanguage {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    C,
    Cpp,
    Java,
    CSharp,
    Ruby,
    Bash,
}

impl BundledLanguage {
    pub fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Go => "go",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Java => "java",
            Self::CSharp => "csharp",
            Self::Ruby => "ruby",
            Self::Bash => "bash",
        }
    }

    pub fn all() -> &'static [BundledLanguage] {
        &[
            Self::Rust,
            Self::TypeScript,
            Self::Tsx,
            Self::JavaScript,
            Self::Python,
            Self::Go,
            Self::C,
            Self::Cpp,
            Self::Java,
            Self::CSharp,
            Self::Ruby,
            Self::Bash,
        ]
    }
}

pub fn bundled_language_names() -> &'static [&'static str] {
    &[
        "rust",
        "typescript",
        "tsx",
        "javascript",
        "python",
        "go",
        "c",
        "cpp",
        "java",
        "csharp",
        "ruby",
        "bash",
    ]
}

/// Map a workspace-relative path to a bundled grammar.
pub fn language_for_path(rel_path: &str) -> Option<BundledLanguage> {
    let lower = rel_path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if name == "dockerfile" {
        return Some(BundledLanguage::Bash);
    }
    let ext = lower.rsplit_once('.').map(|(_, ext)| ext)?;
    let lang = match ext {
        "rs" => BundledLanguage::Rust,
        "ts" | "mts" | "cts" => BundledLanguage::TypeScript,
        "tsx" => BundledLanguage::Tsx,
        "js" | "jsx" | "mjs" | "cjs" => BundledLanguage::JavaScript,
        "py" | "pyi" => BundledLanguage::Python,
        "go" => BundledLanguage::Go,
        "c" | "h" => BundledLanguage::C,
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => BundledLanguage::Cpp,
        "java" => BundledLanguage::Java,
        "cs" => BundledLanguage::CSharp,
        "rb" | "rake" | "gemspec" => BundledLanguage::Ruby,
        "sh" | "bash" | "zsh" => BundledLanguage::Bash,
        _ => return None,
    };
    Some(lang)
}

fn parse_file(workdir: &Path, rel_path: &str) -> Result<(String, String, Tree)> {
    let content = read_workspace_file(workdir, rel_path, MAX_PARSE_FILE_BYTES)?;
    let lang = language_for_path(rel_path).ok_or_else(|| {
        anyhow::anyhow!(
            "{rel_path}: no bundled Tree-sitter grammar (use `rg` or a SCIP index for this language)"
        )
    })?;
    let mut parser = Parser::new();
    parser
        .set_language(&queries::language(lang))
        .map_err(|e| anyhow::anyhow!("failed to set {} parser: {e}", lang.name()))?;
    let tree = parser
        .parse(&content, None)
        .ok_or_else(|| anyhow::anyhow!("failed to parse {rel_path}"))?;
    Ok((rel_path.to_string(), content, tree))
}

fn direct_child_by_field<'a>(node: Node<'a>, field: &str) -> Option<Node<'a>> {
    node.child_by_field_name(field)
}

fn node_text<'a>(source: &'a str, node: Node<'_>) -> &'a str {
    let range = node.byte_range();
    source.get(range).unwrap_or_default()
}

/// Resolve the name node of a definition per language.
fn name_node(lang: BundledLanguage, item: Node<'_>) -> Option<Node<'_>> {
    if item.kind() == "namespace_definition" {
        return item.named_child(0);
    }
    if item.kind() == "pair" {
        return direct_child_by_field(item, "key");
    }
    if item.kind() == "variable_declarator" {
        return direct_child_by_field(item, "name");
    }
    if item.kind() == "field_declaration"
        || item.kind() == "type_spec"
        || item.kind() == "const_spec"
        || item.kind() == "var_spec"
    {
        return item.named_child(0);
    }
    if item.kind() == "declaration" {
        let declarator = direct_child_by_field(item, "declarator")?;
        return match declarator.kind() {
            "function_declarator" | "pointer_declarator" => {
                direct_child_by_field(declarator, "declarator")
            }
            "identifier" => Some(declarator),
            _ => None,
        };
    }
    if item.kind() == "function_signature_item" || item.kind() == "function_item" {
        let field = if lang == BundledLanguage::Rust {
            "name"
        } else {
            "declarator"
        };
        if let Some(name) = direct_child_by_field(item, field) {
            return Some(name);
        }
    }
    if lang == BundledLanguage::Bash {
        return item.named_child(1);
    }
    direct_child_by_field(item, "name")
}

fn is_definition_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "function_signature_item"
            | "function_declaration"
            | "generator_function_declaration"
            | "function_definition"
            | "method_declaration"
            | "method_definition"
            | "method_signature"
            | "abstract_method_signature"
            | "method"
            | "singleton_method"
            | "constructor_declaration"
            | "local_function_statement"
            | "pair"
            | "lexical_declaration"
            | "arrow_function"
            | "function_expression"
    )
}

fn is_container_kind(lang: BundledLanguage, kind: &str) -> bool {
    match lang {
        BundledLanguage::Rust => matches!(
            kind,
            "struct_item" | "enum_item" | "trait_item" | "mod_item" | "union_item" | "impl_item"
        ),
        BundledLanguage::TypeScript | BundledLanguage::Tsx | BundledLanguage::JavaScript => {
            matches!(
                kind,
                "class_declaration" | "abstract_class_declaration" | "interface_declaration"
            )
        }
        BundledLanguage::Python
        | BundledLanguage::Java
        | BundledLanguage::CSharp
        | BundledLanguage::Ruby => matches!(
            kind,
            "class_definition"
                | "class_declaration"
                | "class"
                | "module"
                | "interface_declaration"
                | "record_declaration"
        ),
        _ => false,
    }
}

fn container_sep(lang: BundledLanguage) -> &'static str {
    match lang {
        BundledLanguage::Rust | BundledLanguage::Cpp | BundledLanguage::C => "::",
        _ => ".",
    }
}

fn text_of(node: Option<Node<'_>>, source: &str) -> String {
    node.map(|n| node_text(source, n).to_string())
        .unwrap_or_default()
}

/// Name node of a container, which differs for Rust `impl` blocks.
fn container_name_node(lang: BundledLanguage, node: Node<'_>) -> Option<Node<'_>> {
    if lang == BundledLanguage::Rust && node.kind() == "impl_item" {
        return node.child_by_field_name("type");
    }
    name_node(lang, node)
}

/// Container ancestry, outermost first.
fn container_chain(lang: BundledLanguage, item: Node<'_>) -> Vec<Node<'_>> {
    let mut chain = Vec::new();
    let mut parent = item.parent();
    while let Some(node) = parent {
        if is_container_kind(lang, node.kind()) {
            chain.push(node);
        }
        parent = node.parent();
    }
    chain.reverse();
    chain
}

/// Qualified display name: `Container::member` or `Container.member`.
fn qualified_name(lang: BundledLanguage, item: Node<'_>, source: &str) -> String {
    let name = text_of(name_node(lang, item), source);
    if name.is_empty() || !is_definition_kind(item.kind()) {
        return name;
    }
    let containers = container_chain(lang, item);
    if let Some(outermost) = containers.first() {
        let container = text_of(container_name_node(lang, *outermost), source);
        if !container.is_empty() {
            return format!("{container}{}{name}", container_sep(lang));
        }
    }
    name
}

/// Map a definition AST node kind to a symbol kind.
fn kind_of_node(lang: BundledLanguage, item: Node<'_>) -> SymbolKind {
    match item.kind() {
        "function_item"
        | "function_signature_item"
        | "function_declaration"
        | "generator_function_declaration"
        | "function_definition"
        | "arrow_function"
        | "function_expression" => SymbolKind::Function,
        "method_declaration"
        | "method_definition"
        | "method_signature"
        | "abstract_method_signature"
        | "method"
        | "singleton_method"
        | "constructor_declaration"
        | "pair"
        | "local_function_statement" => SymbolKind::Method,
        "struct_item" | "struct_specifier" | "struct_declaration" => SymbolKind::Struct,
        "class_declaration"
        | "abstract_class_declaration"
        | "class_definition"
        | "class_specifier"
        | "class"
        | "record_declaration" => SymbolKind::Class,
        "enum_item" | "enum_declaration" | "enum_specifier" => SymbolKind::Enum,
        "interface_declaration" => SymbolKind::Interface,
        "trait_item" => SymbolKind::Trait,
        "mod_item" | "module" | "namespace_definition" => SymbolKind::Module,
        "const_item"
        | "constant_item"
        | "type_item"
        | "const_declaration"
        | "type_alias_declaration" => SymbolKind::Constant,
        "static_item"
        | "var_declaration"
        | "var_spec"
        | "lexical_declaration"
        | "variable_declarator" => SymbolKind::Variable,
        "macro_definition" => SymbolKind::Macro,
        _ => match lang {
            BundledLanguage::Go if item.kind() == "type_spec" => go_type_spec_kind(item),
            _ => SymbolKind::Other,
        },
    }
}

/// Kind of a Go `type_spec`, which wraps the underlying type node.
fn go_type_spec_kind(item: Node<'_>) -> SymbolKind {
    let mut cursor = item.walk();
    for child in item.named_children(&mut cursor) {
        match child.kind() {
            "struct_type" => return SymbolKind::Struct,
            "interface_type" => return SymbolKind::Interface,
            _ => {}
        }
    }
    SymbolKind::Other
}

/// Extract definitions from a parsed file, sorted by start line.
fn extract_outline(lang: BundledLanguage, source: &str, tree: &Tree) -> Vec<OutlineItem> {
    let queries = match queries::compiled(lang) {
        Ok(queries) => queries,
        Err(_) => return Vec::new(),
    };
    let item_node_idx =
        match queries::capture_index(queries, queries::QueryWhich::Defs, "item.node") {
            Some(idx) => idx,
            None => return Vec::new(),
        };
    let mut items = Vec::new();
    let mut seen_ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for (_pattern_index, captures) in queries::run_matches(
        queries,
        queries::QueryWhich::Defs,
        tree.root_node(),
        source.as_bytes(),
    ) {
        let item = match captures.iter().find(|c| c.index == item_node_idx) {
            Some(cap) => cap.node,
            None => continue,
        };
        let name = text_of(name_node(lang, item), source);
        if name.is_empty() {
            continue;
        }
        let range = item.byte_range();
        if seen_ranges.contains(&range) {
            continue;
        }
        seen_ranges.push(range);
        let kind = kind_of_node(lang, item);
        let qualified = qualified_name(lang, item, source);
        let signature = node_text(source, item)
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        items.push(OutlineItem {
            kind,
            name,
            qualified_name: if qualified.is_empty() {
                None
            } else {
                Some(qualified)
            },
            span: LineSpan {
                start_line: item.start_position().row + 1,
                end_line: item.end_position().row + 1,
            },
            signature: slice_utf8_safe(&signature, 200).to_string(),
        });
    }
    items.sort_by_key(|item| (item.span.start_line, item.span.end_line));
    items
}

/// Outline of one file.
pub fn outline(workdir: &Path, rel_path: &str, limit: usize) -> Result<FileOutline> {
    let (path, source, tree) = parse_file(workdir, rel_path)?;
    let lang =
        language_for_path(&path).ok_or_else(|| anyhow::anyhow!("{path}: no bundled grammar"))?;
    let items = extract_outline(lang, &source, &tree);
    let truncated_count = items.len().saturating_sub(limit);
    Ok(FileOutline {
        path,
        items: items.into_iter().take(limit).collect(),
        truncated_count,
    })
}

/// Show a symbol or line as an exact AST slice.
pub fn show(
    workdir: &Path,
    rel_path: &str,
    selector: &ShowSelector,
    max_lines: usize,
) -> Result<SymbolSlice> {
    let (path, source, tree) = parse_file(workdir, rel_path)?;
    let lang =
        language_for_path(&path).ok_or_else(|| anyhow::anyhow!("{path}: no bundled grammar"))?;
    let outline = extract_outline(lang, &source, &tree);
    if outline.is_empty() {
        bail!("{path}: no definitions found");
    }
    let chosen = match selector {
        ShowSelector::Line(line) => outline
            .iter()
            .filter(|item| item.span.start_line <= *line && *line <= item.span.end_line)
            .min_by_key(|item| item.span.end_line - item.span.start_line)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("{path}:{line}: no definition contains line {line}"))?,
        ShowSelector::Symbol(target) => {
            let normalized = target.trim();
            outline
                .iter()
                .find(|item| {
                    item.qualified_name.as_deref() == Some(normalized) || item.name == normalized
                })
                .cloned()
                .or_else(|| {
                    outline
                        .iter()
                        .rev()
                        .find(|item| {
                            item.qualified_name.as_deref().is_some_and(|q| {
                                q.ends_with(&format!("::{normalized}"))
                                    || q.ends_with(&format!(".{normalized}"))
                            })
                        })
                        .cloned()
                })
                .ok_or_else(|| anyhow::anyhow!("{path}: symbol `{target}` not found"))?
        }
    };
    let (text, truncated_lines) = extract_numbered_lines(
        &source,
        chosen.span.start_line,
        chosen.span.end_line,
        max_lines.max(1),
    );
    Ok(SymbolSlice {
        path,
        kind: chosen.kind,
        name: chosen.name,
        qualified_name: chosen.qualified_name,
        span: chosen.span,
        text,
        truncated_lines,
    })
}

fn collect_diagnostics(
    rel_path: &str,
    source: &str,
    node: Node<'_>,
    diagnostics: &mut Vec<SyntaxDiagnostic>,
) {
    if node.is_error() || node.is_missing() {
        let kind = if node.is_error() { "ERROR" } else { "MISSING" };
        let excerpt = source
            .lines()
            .nth(node.start_position().row)
            .unwrap_or_default()
            .trim()
            .to_string();
        diagnostics.push(SyntaxDiagnostic {
            path: rel_path.to_string(),
            line: node.start_position().row + 1,
            column: node.start_position().column + 1,
            kind: kind.to_string(),
            node_kind: node.kind().to_string(),
            excerpt: slice_utf8_safe(&excerpt, 160).to_string(),
        });
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_diagnostics(rel_path, source, child, diagnostics);
    }
}

/// Syntax check files, reporting ERROR/MISSING nodes.
pub fn check(workdir: &Path, rel_paths: &[String]) -> Result<SyntaxCheckResult> {
    let mut files = Vec::new();
    let mut total_errors = 0;
    for rel_path in rel_paths {
        let (path, source, tree) = parse_file(workdir, rel_path)?;
        let mut diagnostics = Vec::new();
        collect_diagnostics(&path, &source, tree.root_node(), &mut diagnostics);
        total_errors += diagnostics.len();
        files.push(FileSyntaxCheck { path, diagnostics });
    }
    Ok(SyntaxCheckResult {
        files,
        total_errors,
    })
}

/// Parse a workspace file and return its tree, source, and language.
pub fn parse_source(
    workdir: &Path,
    rel_path: &str,
) -> Result<(String, String, Tree, BundledLanguage)> {
    let (path, content, tree) = parse_file(workdir, rel_path)?;
    let lang =
        language_for_path(&path).ok_or_else(|| anyhow::anyhow!("{path}: no bundled grammar"))?;
    Ok((path, content, tree, lang))
}

/// Definition names of a parsed file.
pub fn definitions_for(lang: BundledLanguage, source: &str, tree: &Tree) -> Vec<OutlineItem> {
    extract_outline(lang, source, tree)
}

/// Find identifier occurrences with a given name. Comments and string
/// literals never match because only identifier nodes are queried.
pub fn find_identifier_refs(
    lang: BundledLanguage,
    source: &str,
    tree: &Tree,
    name: &str,
) -> Vec<(usize, usize)> {
    let queries = match queries::compiled(lang) {
        Ok(queries) => queries,
        Err(_) => return Vec::new(),
    };
    let idx = match queries::capture_index(queries, queries::QueryWhich::Refs, "ref.name") {
        Some(idx) => idx,
        None => return Vec::new(),
    };
    let mut hits = Vec::new();
    for (_pattern_index, captures) in queries::run_matches(
        queries,
        queries::QueryWhich::Refs,
        tree.root_node(),
        source.as_bytes(),
    ) {
        for cap in &captures {
            if cap.index != idx {
                continue;
            }
            let matches = cap
                .node
                .utf8_text(source.as_bytes())
                .map(|t| t == name)
                .unwrap_or(false);
            if matches {
                hits.push((
                    cap.node.start_position().row + 1,
                    cap.node.start_position().column + 1,
                ));
            }
        }
    }
    hits
}

fn offset_of_line_col(source: &str, line: usize, col: usize) -> Option<usize> {
    if line == 0 {
        return None;
    }
    let mut line_no = 1;
    for (idx, ch) in source.char_indices() {
        if line_no == line {
            let line_start = source[..idx].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let mut cursor = line_start;
            for (offset, ch) in source[line_start..].char_indices() {
                if ch == '\n' {
                    break;
                }
                if offset + ch.len_utf8() >= col {
                    cursor = line_start + offset;
                    break;
                }
                cursor = line_start + offset + ch.len_utf8();
            }
            return Some(cursor.min(source.len()));
        }
        if ch == '\n' {
            line_no += 1;
        }
    }
    if line_no == line {
        return Some(source.len());
    }
    None
}

/// Identifier at a 1-based line/column cursor location.
pub fn identifier_at(
    lang: BundledLanguage,
    source: &str,
    tree: &Tree,
    line: usize,
    col: usize,
) -> Option<String> {
    let _ = lang;
    let offset = offset_of_line_col(source, line, col)?;
    let mut node = tree
        .root_node()
        .named_descendant_for_byte_range(offset, offset)?;
    loop {
        if matches!(
            node.kind(),
            "identifier"
                | "type_identifier"
                | "field_identifier"
                | "property_identifier"
                | "constant"
                | "scoped_identifier"
                | "qualified_identifier"
                | "variable_name"
                | "command_name"
        ) {
            return node.utf8_text(source.as_bytes()).ok().map(str::to_string);
        }
        node = node.parent()?;
        if node.kind() == "source_file" {
            return None;
        }
    }
}

/// Parse a `file:line[:col]` target into its parts.
pub fn parse_location_target(target: &str) -> Option<(String, usize, usize)> {
    let (path, rest) = target.rsplit_once(':')?;
    let mut parts = rest.split(':');
    let line = parts.next()?.parse::<usize>().ok()?;
    if line == 0 || path.is_empty() {
        return None;
    }
    let col = match parts.next() {
        Some(col) => col.parse::<usize>().ok()?,
        None => 1,
    };
    Some((path.to_string(), line, col.max(1)))
}
