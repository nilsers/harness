//! Bundled Tree-sitter grammars and compiled queries.

use super::queries;
/// Compiled queries for a bundled language, or `None` when compilation fails.
pub(super) fn compiled_queries(lang: BundledLanguage) -> Option<&'static queries::LanguageQueries> {
    queries::compiled(lang).ok()
}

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
