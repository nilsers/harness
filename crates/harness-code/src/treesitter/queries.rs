//! Per-language Tree-sitter queries for definition extraction, references,
//! and structural impl/inheritance lookup. Compiled queries are cached.

use std::sync::OnceLock;

use anyhow::Result;
use tree_sitter::{Language, Node, Query, QueryCapture, QueryCursor, StreamingIterator};

use super::BundledLanguage;

/// Compiled query bundle for one bundled language.
pub struct LanguageQueries {
    /// Captures `@item.node` and `@item.name` (when the grammar supports it).
    defs: Query,
    /// Captures `@ref.name`.
    refs: Query,
    /// Captures `@impl.subject`, `@impl.target`, `@impl.node`.
    impls: Query,
}

pub fn def_query_source(lang: BundledLanguage) -> &'static str {
    match lang {
        BundledLanguage::Rust => {
            r#"
            [
              (function_item) @item
              (struct_item) @item
              (enum_item) @item
              (trait_item) @item
              (union_item) @item
              (mod_item name: (_)) @item
              (macro_definition) @item
              (type_item) @item
              (const_item) @item
              (static_item) @item
              (function_signature_item) @item
            ] @item.node
        "#
        }
        BundledLanguage::TypeScript | BundledLanguage::Tsx => {
            r#"
            [
              (function_declaration) @item
              (generator_function_declaration) @item
              (class_declaration) @item
              (abstract_class_declaration) @item
              (interface_declaration) @item
              (enum_declaration) @item
              (type_alias_declaration) @item
              (method_definition) @item
              (method_signature) @item
              (abstract_method_signature) @item
              (lexical_declaration (variable_declarator
                value: [
                  (arrow_function) @item
                  (function_expression) @item
                ]))
              (variable_declarator
                name: (_) @item)
              (pair
                key: (property_identifier) @item
                value: [(arrow_function) (function_expression)])
            ] @item.node
        "#
        }
        BundledLanguage::JavaScript => {
            r#"
            [
              (function_declaration) @item
              (generator_function_declaration) @item
              (class_declaration) @item
              (method_definition) @item
              (lexical_declaration (variable_declarator
                value: [
                  (arrow_function) @item
                  (function_expression) @item
                ]))
              (pair
                key: (property_identifier) @item
                value: [(arrow_function) (function_expression)])
            ] @item.node
        "#
        }
        BundledLanguage::Python => {
            r#"
            [
              (function_definition) @item
              (class_definition) @item
            ] @item.node
        "#
        }
        BundledLanguage::Go => {
            r#"
            [
              (function_declaration) @item
              (method_declaration) @item
              (type_declaration (type_spec) @item)
              (const_declaration (const_spec) @item)
              (var_declaration (var_spec) @item)
            ] @item.node
            (type_declaration (type_spec) @item.node)
        "#
        }
        BundledLanguage::C => {
            r#"
            [
              (function_definition) @item
              (struct_specifier) @item
              (enum_specifier) @item
              (union_specifier) @item
            ] @item.node
        "#
        }
        BundledLanguage::Cpp => {
            r#"
            [
              (function_definition) @item
              (struct_specifier) @item
              (enum_specifier) @item
              (class_specifier) @item
              (union_specifier) @item
              (namespace_definition) @item
              (declaration
                declarator: (function_declarator
                  declarator: (_) @item))
            ] @item.node
        "#
        }
        BundledLanguage::Java => {
            r#"
            [
              (method_declaration) @item
              (constructor_declaration) @item
              (class_declaration) @item
              (interface_declaration) @item
              (enum_declaration) @item
              (record_declaration) @item
            ] @item.node
        "#
        }
        BundledLanguage::CSharp => {
            r#"
            [
              (local_function_statement) @item
              (constructor_declaration) @item
              (method_declaration) @item
              (class_declaration) @item
              (interface_declaration) @item
              (struct_declaration) @item
              (enum_declaration) @item
              (record_declaration) @item
            ] @item.node
        "#
        }
        BundledLanguage::Ruby => {
            r#"
            [
              (method) @item
              (singleton_method) @item
              (class) @item
              (module) @item
            ] @item.node
        "#
        }
        BundledLanguage::Bash => {
            r#"
            [
              (function_definition) @item
            ] @item.node
        "#
        }
    }
}

pub fn refs_query_source(lang: BundledLanguage) -> &'static str {
    match lang {
        BundledLanguage::Rust => {
            r#"
            [
              (identifier) @ref.name
              (scoped_identifier (identifier) @ref.name)
              (field_expression (field_identifier) @ref.name)
            ]
        "#
        }
        BundledLanguage::TypeScript | BundledLanguage::Tsx | BundledLanguage::JavaScript => {
            r#"
            [
              (identifier) @ref.name
              (private_property_identifier) @ref.name
            ]
        "#
        }
        BundledLanguage::Python => {
            r#"
            [
              (identifier) @ref.name
              (attribute (identifier) @ref.name)
            ]
        "#
        }
        BundledLanguage::Go => {
            r#"
            [
              (identifier) @ref.name
              (selector_expression (field_identifier) @ref.name)
            ]
        "#
        }
        BundledLanguage::C => {
            r#"
            [
              (identifier) @ref.name
              (field_expression (field_identifier) @ref.name)
            ]
        "#
        }
        BundledLanguage::Cpp => {
            r#"
            [
              (identifier) @ref.name
              (field_expression (field_identifier) @ref.name)
              (qualified_identifier (identifier) @ref.name)
            ]
        "#
        }
        BundledLanguage::Java => {
            r#"
            [
              (identifier) @ref.name
              (method_invocation (identifier) @ref.name)
            ]
        "#
        }
        BundledLanguage::CSharp => {
            r#"
            [
              (identifier) @ref.name
              (member_access_expression (identifier) @ref.name)
            ]
        "#
        }
        BundledLanguage::Ruby => {
            r#"
            [
              (identifier) @ref.name
              (constant) @ref.name
            ]
        "#
        }
        BundledLanguage::Bash => {
            r#"
            [
              (command_name) @ref.name
              (variable_name) @ref.name
            ]
        "#
        }
    }
}

pub fn impls_query_source(lang: BundledLanguage) -> &'static str {
    match lang {
        BundledLanguage::Rust => {
            r#"
            [
              (trait_item name: (type_identifier) @impl.subject)
              (impl_item
                trait: (type_identifier) @impl.target
                type: (type_identifier) @impl.subject
                body: _ @impl.node)
              (impl_item
                type: (type_identifier) @impl.subject
                body: _ @impl.node)
            ]
        "#
        }
        BundledLanguage::TypeScript | BundledLanguage::Tsx => {
            r#"
            [
              (class_declaration
                name: (type_identifier) @impl.subject
                (class_heritage
                  (extends_clause (identifier) @impl.target) @impl.node))
              (class_declaration
                name: (type_identifier) @impl.subject
                (class_heritage (implements_clause (type_identifier) @impl.target) @impl.node))
            ]
        "#
        }
        BundledLanguage::JavaScript => {
            r#"
            [
              (class_declaration
                name: (identifier) @impl.subject
                (class_heritage (identifier) @impl.target) @impl.node)
            ]
        "#
        }
        BundledLanguage::Python => {
            r#"
            [
              (class_definition
                name: (identifier) @impl.subject
                superclasses: (argument_list (identifier) @impl.target) @impl.node)
            ]
        "#
        }
        BundledLanguage::Go => "",
        BundledLanguage::C => "",
        BundledLanguage::Cpp => {
            r#"
            [
              (class_specifier
                name: (type_identifier) @impl.subject
                (base_class_clause (type_identifier) @impl.target) @impl.node)
              (struct_specifier
                name: (type_identifier) @impl.subject
                (base_class_clause (type_identifier) @impl.target) @impl.node)
            ]
        "#
        }
        BundledLanguage::Java => {
            r#"
            [
              (class_declaration
                name: (identifier) @impl.subject
                superclass: (superclass (type_identifier) @impl.target) @impl.node)
              (class_declaration
                name: (identifier) @impl.subject
                (super_interfaces (type_list (type_identifier) @impl.target)) @impl.node)
              (interface_declaration
                name: (identifier) @impl.subject
                (extends_interfaces (type_list (type_identifier) @impl.target)) @impl.node)
            ]
        "#
        }
        BundledLanguage::CSharp => {
            r#"
            [
              (class_declaration
                name: (identifier) @impl.subject
                (base_list (identifier) @impl.target) @impl.node)
              (struct_declaration
                name: (identifier) @impl.subject
                (base_list (identifier) @impl.target) @impl.node)
            ]
        "#
        }
        BundledLanguage::Ruby => {
            r#"
            [
              (class
                name: (constant) @impl.subject
                superclass: (superclass (constant) @impl.target) @impl.node)
              (call
                receiver: _?
                method: (identifier) @impl.target
                (#match? @impl.target "^(include|extend|prepend)$")
                arguments: (argument_list (constant) @impl.subject) @impl.node)
            ]
        "#
        }
        BundledLanguage::Bash => "",
    }
}

pub fn language(lang: BundledLanguage) -> Language {
    match lang {
        BundledLanguage::Rust => tree_sitter_rust::LANGUAGE.into(),
        BundledLanguage::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        BundledLanguage::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        BundledLanguage::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        BundledLanguage::Python => tree_sitter_python::LANGUAGE.into(),
        BundledLanguage::Go => tree_sitter_go::LANGUAGE.into(),
        BundledLanguage::C => tree_sitter_c::LANGUAGE.into(),
        BundledLanguage::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        BundledLanguage::Java => tree_sitter_java::LANGUAGE.into(),
        BundledLanguage::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        BundledLanguage::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        BundledLanguage::Bash => tree_sitter_bash::LANGUAGE.into(),
    }
}

fn queries_for(lang: BundledLanguage) -> Result<LanguageQueries> {
    let ts_language = language(lang);
    let defs = Query::new(&ts_language, def_query_source(lang))
        .map_err(|e| anyhow::anyhow!("{} def query failed: {e}", lang.name()))?;
    if defs.capture_index_for_name("item.node").is_none() {
        anyhow::bail!("{} def query missing @item.node", lang.name());
    }
    let refs = Query::new(&ts_language, refs_query_source(lang))
        .map_err(|e| anyhow::anyhow!("{} refs query failed: {e}", lang.name()))?;
    let impls = Query::new(&ts_language, impls_query_source(lang))
        .map_err(|e| anyhow::anyhow!("{} impls query failed: {e}", lang.name()))?;
    Ok(LanguageQueries { defs, refs, impls })
}

impl LanguageQueries {
    pub fn defs(&self) -> &Query {
        &self.defs
    }

    pub fn refs(&self) -> &Query {
        &self.refs
    }

    pub fn impls(&self) -> &Query {
        &self.impls
    }
}

fn compile_cell(lang: BundledLanguage) -> Option<LanguageQueries> {
    queries_for(lang).ok()
}

macro_rules! query_cache {
    ($($variant:ident),+ $(,)?) => {
        $(
            static $variant: OnceLock<Option<LanguageQueries>> = OnceLock::new();
        )+
    };
}

query_cache!(
    QUERIES_RUST,
    QUERIES_TYPESCRIPT,
    QUERIES_TSX,
    QUERIES_JAVASCRIPT,
    QUERIES_PYTHON,
    QUERIES_GO,
    QUERIES_C,
    QUERIES_CPP,
    QUERIES_JAVA,
    QUERIES_CSHARP,
    QUERIES_RUBY,
    QUERIES_BASH,
);

fn compiled_cell(lang: BundledLanguage) -> &'static OnceLock<Option<LanguageQueries>> {
    match lang {
        BundledLanguage::Rust => &QUERIES_RUST,
        BundledLanguage::TypeScript => &QUERIES_TYPESCRIPT,
        BundledLanguage::Tsx => &QUERIES_TSX,
        BundledLanguage::JavaScript => &QUERIES_JAVASCRIPT,
        BundledLanguage::Python => &QUERIES_PYTHON,
        BundledLanguage::Go => &QUERIES_GO,
        BundledLanguage::C => &QUERIES_C,
        BundledLanguage::Cpp => &QUERIES_CPP,
        BundledLanguage::Java => &QUERIES_JAVA,
        BundledLanguage::CSharp => &QUERIES_CSHARP,
        BundledLanguage::Ruby => &QUERIES_RUBY,
        BundledLanguage::Bash => &QUERIES_BASH,
    }
}

/// Compiled queries for a bundled language, or an error when the queries
/// fail to compile against the bundled grammar.
pub fn compiled(lang: BundledLanguage) -> Result<&'static LanguageQueries> {
    compiled_cell(lang)
        .get_or_init(|| compile_cell(lang))
        .as_ref()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no Tree-sitter queries for {}: query source failed to compile",
                lang.name()
            )
        })
}

/// Whether compiled queries exist for a language (used by tests to verify
/// every bundled grammar's queries compile cleanly).
pub fn compiles(lang: BundledLanguage) -> bool {
    compiled_cell(lang)
        .get_or_init(|| compile_cell(lang))
        .is_some()
}

pub fn run_matches<'t>(
    queries: &LanguageQueries,
    which: QueryWhich,
    node: Node<'t>,
    source: &[u8],
) -> Vec<(usize, Vec<QueryCapture<'t>>)> {
    let query = match which {
        QueryWhich::Defs => queries.defs(),
        QueryWhich::Refs => queries.refs(),
        QueryWhich::Impls => queries.impls(),
    };
    if query.pattern_count() == 0 {
        return Vec::new();
    }
    let mut cursor = QueryCursor::new();
    let mut stream = cursor.matches(query, node, source);
    let mut out = Vec::new();
    while {
        stream.advance();
        stream.get().is_some()
    } {
        if let Some(m) = stream.get() {
            out.push((m.pattern_index, m.captures.to_vec()));
        }
    }
    out
}

pub fn capture_index(queries: &LanguageQueries, which: QueryWhich, name: &str) -> Option<u32> {
    let query = match which {
        QueryWhich::Defs => queries.defs(),
        QueryWhich::Refs => queries.refs(),
        QueryWhich::Impls => queries.impls(),
    };
    query.capture_index_for_name(name)
}

pub enum QueryWhich {
    Defs,
    Refs,
    Impls,
}
