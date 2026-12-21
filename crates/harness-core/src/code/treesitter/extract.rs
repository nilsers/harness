use tree_sitter::{Node, Tree};

use super::super::files::slice_utf8_safe;
use super::super::model::*;
use super::{queries, BundledLanguage};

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
pub(super) fn extract_outline(
    lang: BundledLanguage,
    source: &str,
    tree: &Tree,
) -> Vec<OutlineItem> {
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
