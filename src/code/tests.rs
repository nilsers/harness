//! Phase 1 tests: Tree-sitter outlines, symbol slices, and syntax checks.

use tempfile_stub::TempDir;

mod tempfile_stub {
    use std::path::{Path, PathBuf};

    pub struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "harness-code-test-{}-{}-{}",
                tag,
                std::process::id(),
                counter()
            ));
            let _ = fs_remove(&path);
            std::fs::create_dir_all(&path).ok();
            Self { path }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn write(&self, rel: &str, content: &str) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::write(full, content).ok();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs_remove(&self.path);
        }
    }

    fn fs_remove(path: &Path) -> std::io::Result<()> {
        if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    }

    fn counter() -> u32 {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        COUNTER.fetch_add(1, Ordering::SeqCst)
    }
}

use crate::code::files::{
    extract_numbered_lines, normalize_rel_path, read_workspace_file, slice_utf8_safe,
};
use crate::code::format::{format_outline, format_symbol_slice, format_syntax_check};
use crate::code::model::{DefTarget, Provenance, ShowSelector, SymbolKind};
use crate::code::treesitter::{
    bundled_language_names, language_for_path, queries, BundledLanguage,
};
use crate::code::CodeWorkspace;

const RUST_FIXTURE: &str = r#"
//! Module docs with ünïcödé.
use std::fmt;

/// A configuration struct.
pub struct Config {
    pub name: String,
}

impl Config {
    pub fn new(name: &str) -> Self {
        Config { name: name.to_string() }
    }

    pub fn describe(&self) -> String {
        format!("config: {}", self.name)
    }
}

pub enum Mode {
    Fast,
    Safe,
}

pub fn top_level(x: i32) -> i32 {
    x + 1
}

pub trait Render {
    fn render(&self) -> String;
}
"#;

const TS_FIXTURE: &str = r#"
import { something } from "./other";

export interface Shape {
  area(): number;
}

export class Circle implements Shape {
  radius: number;

  constructor(radius: number) {
    this.radius = radius;
  }

  area(): number {
    return Math.PI * this.radius ** 2;
  }
}

export const SCALE = 2;

export function makeCircle(radius: number): Circle {
  return new Circle(radius);
}
"#;

const PY_FIXTURE: &str = "# -*- coding: utf-8 -*-\n# héllo wörld\nimport os\n\n\nclass Base:\n    attr = 1\n\n    def method(self):\n        return self.attr\n\n\nclass Child(Base):\n    def method(self):\n        return super().method() * 2\n\n\ndef helper(x):\n    return x + 1\n";

const GO_FIXTURE: &str = "package main\n\nimport \"fmt\"\n\ntype Widget struct {\n\tName string\n}\n\nfunc (w Widget) Describe() string {\n\treturn w.Name\n}\n\nfunc NewWidget(name string) Widget {\n\treturn Widget{Name: name}\n}\n\nfunc main() {\n\tfmt.Println(NewWidget(\"x\").Describe())\n}\n";

fn workspace(tag: &str) -> (TempDir, CodeWorkspace) {
    let dir = TempDir::new(tag);
    let ws = CodeWorkspace::new(dir.path().to_path_buf());
    (dir, ws)
}

#[test]
fn all_bundled_queries_compile() {
    for lang in BundledLanguage::all() {
        assert!(
            queries::compiles(*lang),
            "queries failed to compile for {}",
            lang.name()
        );
    }
    assert_eq!(bundled_language_names().len(), BundledLanguage::all().len());
}

#[test]
fn language_for_path_maps_extensions() {
    assert_eq!(
        language_for_path("src/main.rs"),
        Some(BundledLanguage::Rust)
    );
    assert_eq!(
        language_for_path("app/index.ts"),
        Some(BundledLanguage::TypeScript)
    );
    assert_eq!(language_for_path("app/App.tsx"), Some(BundledLanguage::Tsx));
    assert_eq!(
        language_for_path("app/mod.jsx"),
        Some(BundledLanguage::JavaScript)
    );
    assert_eq!(
        language_for_path("pkg/mod.py"),
        Some(BundledLanguage::Python)
    );
    assert_eq!(
        language_for_path("pkg/mod.pyi"),
        Some(BundledLanguage::Python)
    );
    assert_eq!(language_for_path("cmd/app.go"), Some(BundledLanguage::Go));
    assert_eq!(language_for_path("src/lib.c"), Some(BundledLanguage::C));
    assert_eq!(language_for_path("src/lib.h"), Some(BundledLanguage::C));
    assert_eq!(language_for_path("src/lib.cpp"), Some(BundledLanguage::Cpp));
    assert_eq!(language_for_path("src/lib.hpp"), Some(BundledLanguage::Cpp));
    assert_eq!(
        language_for_path("src/Main.java"),
        Some(BundledLanguage::Java)
    );
    assert_eq!(
        language_for_path("src/Program.cs"),
        Some(BundledLanguage::CSharp)
    );
    assert_eq!(language_for_path("lib/app.rb"), Some(BundledLanguage::Ruby));
    assert_eq!(
        language_for_path("scripts/deploy.sh"),
        Some(BundledLanguage::Bash)
    );
    assert_eq!(language_for_path("docs/readme.md"), None);
    assert_eq!(language_for_path("noextension"), None);
}

#[test]
fn outline_rust_extracts_expected_items() {
    let (dir, ws) = workspace("outline-rust");
    dir.write("lib.rs", RUST_FIXTURE);
    let outline = match ws.outline("lib.rs", 50) {
        Ok(o) => o,
        Err(e) => panic!("{e}"),
    };
    let names: Vec<&str> = outline.items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"Config"));
    assert!(names.contains(&"new"));
    assert!(names.contains(&"describe"));
    assert!(names.contains(&"Mode"));
    assert!(names.contains(&"top_level"));
    assert!(names.contains(&"Render"));
    assert!(names.contains(&"render"));

    let describe = outline
        .items
        .iter()
        .find(|i| i.name == "describe")
        .ok_or("missing describe");
    match describe {
        Ok(describe) => {
            assert!(describe.span.end_line >= describe.span.start_line);
            assert!(describe
                .qualified_name
                .as_deref()
                .is_some_and(|q| q.starts_with("Config::")));
        }
        Err(msg) => panic!("{msg}"),
    }

    let config = outline
        .items
        .iter()
        .find(|i| i.name == "Config")
        .ok_or("missing Config");
    match config {
        Ok(config) => assert!(config.span.start_line < config.span.end_line),
        Err(msg) => panic!("{msg}"),
    }
}

#[test]
fn outline_typescript_and_python_and_go() {
    let (dir, ws) = workspace("outline-polyglot");
    dir.write("app.ts", TS_FIXTURE);
    let ts = ws.outline("app.ts", 50);
    let ts = match ts {
        Ok(v) => v,
        Err(e) => panic!("ts outline: {e}"),
    };
    let ts_names: Vec<&str> = ts.items.iter().map(|i| i.name.as_str()).collect();
    for expected in ["Shape", "Circle", "area", "SCALE", "makeCircle"] {
        assert!(
            ts_names.contains(&expected),
            "ts outline missing {expected}: {ts_names:?}"
        );
    }

    dir.write("pkg/mod.py", PY_FIXTURE);
    let py = ws.outline("pkg/mod.py", 50);
    let py = match py {
        Ok(v) => v,
        Err(e) => panic!("py outline: {e}"),
    };
    let py_names: Vec<&str> = py.items.iter().map(|i| i.name.as_str()).collect();
    for expected in ["Base", "Child", "method", "helper"] {
        assert!(
            py_names.contains(&expected),
            "py outline missing {expected}: {py_names:?}"
        );
    }

    dir.write("cmd/app.go", GO_FIXTURE);
    let go = ws.outline("cmd/app.go", 50);
    let go = match go {
        Ok(v) => v,
        Err(e) => panic!("go outline: {e}"),
    };
    let go_names: Vec<&str> = go.items.iter().map(|i| i.name.as_str()).collect();
    for expected in ["Widget", "Describe", "NewWidget", "main"] {
        assert!(
            go_names.contains(&expected),
            "go outline missing {expected}: {go_names:?}"
        );
    }
}

#[test]
fn outline_respects_limit() {
    let (dir, ws) = workspace("outline-limit");
    dir.write("lib.rs", RUST_FIXTURE);
    let outline = ws.outline("lib.rs", 2);
    let outline = match outline {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    };
    assert_eq!(outline.items.len(), 2);
    assert!(outline.truncated_count > 0);
}

#[test]
fn show_resolves_symbol_and_line() {
    let (dir, ws) = workspace("show");
    dir.write("lib.rs", RUST_FIXTURE);

    let qualified = ws.show("lib.rs", &ShowSelector::Symbol("Config::new".into()), 100);
    let qualified = match qualified {
        Ok(v) => v,
        Err(e) => panic!("qualified show: {e}"),
    };
    assert!(qualified.text.contains("Config { name: name.to_string() }"));
    assert_eq!(qualified.kind, SymbolKind::Function);

    let short = ws.show("lib.rs", &ShowSelector::Symbol("describe".into()), 100);
    let short = match short {
        Ok(v) => v,
        Err(e) => panic!("short show: {e}"),
    };
    assert!(short.text.contains("config: {}"));

    let by_line = ws.show("lib.rs", &ShowSelector::Line(22), 100);
    let by_line = match by_line {
        Ok(v) => v,
        Err(e) => panic!("line show: {e}"),
    };
    assert!(by_line.name == "Mode" || by_line.name == "describe" || by_line.name == "new");

    let missing = ws.show("lib.rs", &ShowSelector::Symbol("nope".into()), 100);
    assert!(missing.is_err());
}

#[test]
fn show_respects_max_lines() {
    let (dir, ws) = workspace("show-max");
    dir.write("lib.rs", RUST_FIXTURE);
    let slice = ws.show("lib.rs", &ShowSelector::Symbol("Config".into()), 2);
    let slice = match slice {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    };
    assert!(slice.truncated_lines > 0);
    let numbered = format_symbol_slice(&slice);
    assert!(numbered.contains("... (+"));
}

#[test]
fn check_passes_valid_files_and_flags_broken_code() {
    let (dir, ws) = workspace("check");
    dir.write("good.rs", RUST_FIXTURE);
    dir.write("broken.rs", "fn ok() -> i32 { 1 }\nfn broken( {\n");

    let result = ws.check(&["good.rs".to_string(), "broken.rs".to_string()]);
    let result = match result {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    };
    assert_eq!(result.files.len(), 2);
    assert!(
        result.files[0].diagnostics.is_empty(),
        "good.rs must be clean"
    );
    assert!(result.total_errors > 0, "broken.rs must report diagnostics");
    let text = format_syntax_check(&result);
    assert!(text.contains("good.rs: ok"));
    assert!(text.contains("broken.rs"));

    // outline still works on the broken file for valid sibling symbols
    let outline = ws.outline("broken.rs", 50);
    let outline = match outline {
        Ok(v) => v,
        Err(e) => panic!("outline of broken file: {e}"),
    };
    assert!(outline.items.iter().any(|i| i.name == "ok"));
}

#[test]
fn check_reports_missing_node() {
    let (dir, ws) = workspace("check-missing");
    dir.write("broken.py", "def helper(:\n");
    let result = ws.check(&["broken.py".to_string()]);
    let result = match result {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    };
    assert!(result.total_errors > 0);
}

#[test]
fn non_ascii_utf8_handled_safely() {
    let (dir, ws) = workspace("utf8");
    dir.write(
        "lib.rs",
        "/// Ünïcödé dökümënt.\npub fn wörld_möde(x: i32) -> i32 {\n    x + 1 // 🎉\n}\n",
    );
    let outline = ws.outline("lib.rs", 50);
    let outline = match outline {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    };
    assert!(outline.items.iter().any(|i| i.name == "wörld_möde"));

    let slice = ws.show("lib.rs", &ShowSelector::Symbol("wörld_möde".into()), 10);
    let slice = match slice {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    };
    assert!(slice.text.contains('🎉') || slice.text.contains("x + 1"));
}

#[test]
fn path_traversal_and_absolute_rejected() {
    assert!(normalize_rel_path("../secret").is_err());
    assert!(normalize_rel_path("a/../../secret").is_err());
    assert!(normalize_rel_path("/etc/passwd").is_err());
    assert!(normalize_rel_path("./src\\lib.rs").is_ok());
    assert_eq!(
        normalize_rel_path("./src/lib.rs").ok(),
        Some("src/lib.rs".to_string())
    );

    let (dir, ws) = workspace("traversal");
    dir.write("ok.rs", RUST_FIXTURE);
    assert!(ws.outline("../secret", 10).is_err());
    assert!(ws.outline("/etc/passwd", 10).is_err());
}

#[test]
fn slice_utf8_safe_respects_boundaries() {
    assert_eq!(slice_utf8_safe("héllo", 3), "hé");
    assert_eq!(slice_utf8_safe("abc", 10), "abc");
    assert_eq!(slice_utf8_safe("🎉x", 1), "");
}

#[test]
fn extract_numbered_lines_is_bounded() {
    let content = "a\nb\nc\nd";
    let (text, omitted) = extract_numbered_lines(content, 2, 4, 2);
    assert!(text.contains("2 │ b"));
    assert!(text.contains("3 │ c"));
    assert!(!text.contains("d"));
    assert_eq!(omitted, 1);
    let (empty, _) = extract_numbered_lines(content, 0, 2, 10);
    assert!(empty.is_empty());
}

#[test]
fn read_workspace_file_caps_size() {
    let dir = TempDir::new("read-cap");
    dir.write("big.txt", &"x".repeat(2048));
    let err = read_workspace_file(dir.path(), "big.txt", 64);
    assert!(err.is_err());
    let ok = read_workspace_file(dir.path(), "big.txt", 4096);
    assert!(ok.is_ok());
    assert!(read_workspace_file(dir.path(), "missing.txt", 4096).is_err());
}

#[test]
fn unsupported_extension_errors_clearly() {
    let (dir, ws) = workspace("unsupported");
    dir.write("notes.md", "# hello");
    let err = ws.outline("notes.md", 10);
    assert!(err.is_err());
    let msg = err.err().map(|e| e.to_string());
    if let Some(msg) = msg {
        assert!(msg.contains("no bundled Tree-sitter grammar"));
    }
}

#[test]
fn format_outline_renders_signature_lines() {
    let (dir, ws) = workspace("format");
    dir.write("lib.rs", RUST_FIXTURE);
    let outline = ws.outline("lib.rs", 50);
    let outline = match outline {
        Ok(v) => v,
        Err(e) => panic!("{e}"),
    };
    let text = format_outline(&outline);
    assert!(text.contains("lib.rs"));
    assert!(text.contains("Config::new") || text.contains("new"));
    assert!(text.contains("[fn]"));
}

#[test]
fn status_lists_bundled_languages() {
    let (_dir, ws) = workspace("status");
    let status = ws.status();
    assert!(status.treesitter_languages.contains(&"rust".to_string()));
    assert!(!status.scip_indexed);
    assert_eq!(Provenance::SyntaxOnly.label(), "syntax-only");
}

#[test]
fn list_workspace_files_respects_gitignore_and_fallback_skips_vendor_dirs() {
    let dir = TempDir::new("ws-list");
    dir.write("src/main.rs", "fn main() {}\n");
    dir.write("src/util.rs", "pub fn helper() {}\n");
    dir.write("target/debug/main.rs", "fn stale() {}\n");
    dir.write("node_modules/pkg/index.js", "module.exports = 1;\n");
    dir.write("docs/readme.md", "# docs\n");

    let all = crate::code::files::list_workspace_files(dir.path(), None, 100);
    let all = match all {
        Ok(v) => v,
        Err(e) => panic!("list: {e}"),
    };
    assert!(all.contains(&"src/main.rs".to_string()));
    assert!(all.contains(&"src/util.rs".to_string()));
    assert!(!all.iter().any(|p| p.starts_with("target/")));
    assert!(!all.iter().any(|p| p.starts_with("node_modules/")));
    assert!(!all.iter().any(|p| p.ends_with(".md")));

    let scoped = crate::code::files::list_workspace_files(dir.path(), Some("src"), 100);
    let scoped = match scoped {
        Ok(v) => v,
        Err(e) => panic!("scoped list: {e}"),
    };
    assert_eq!(
        scoped,
        vec!["src/main.rs".to_string(), "src/util.rs".to_string()]
    );

    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["init", "-q"])
        .output();
    let init = match init {
        Ok(v) => v,
        Err(e) => panic!("git init: {e}"),
    };
    assert!(init.status.success(), "git init failed");
    dir.write("scratch.rs", "fn ignored() {}\n");
    std::fs::write(dir.path().join(".gitignore"), "scratch.rs\n").ok();
    let git_list = crate::code::files::list_workspace_files(dir.path(), None, 100);
    let git_list = match git_list {
        Ok(v) => v,
        Err(e) => panic!("git list: {e}"),
    };
    assert!(!git_list.iter().any(|p| p == "scratch.rs"));
    assert!(git_list.iter().any(|p| p == "src/main.rs"));
}

#[test]
fn refs_find_call_sites_and_ignore_comments_and_strings() {
    let (dir, ws) = workspace("refs");
    dir.write(
        "lib.rs",
        "pub fn helper() -> i32 { 1 }\n\npub fn user() -> i32 {\n    helper() + 1\n}\n",
    );
    dir.write(
        "other.rs",
        "// helper is documented here\n// const helper = \"text\";\nuse crate::helper;\npub fn other() -> i32 { helper() }\n",
    );

    let result = ws.refs("helper", 100);
    let result = match result {
        Ok(v) => v,
        Err(e) => panic!("refs: {e}"),
    };
    let total: usize = result.groups.iter().map(|g| g.occurrences.len()).sum();
    assert!(total >= 2, "expected real references, got {total}");
    let lib = result.groups.iter().find(|g| g.path == "lib.rs");
    assert!(lib.is_some_and(|g| g.occurrences.iter().any(|o| o.line == 4)));
    let other = result.groups.iter().find(|g| g.path == "other.rs");
    assert!(other.is_some_and(|g| !g.occurrences.is_empty()));
    assert!(other.is_none_or(|g| { !g.occurrences.iter().any(|o| o.line == 1 || o.line == 2) }));
    assert_eq!(result.provenance, Provenance::SyntaxOnly);
}

#[test]
fn map_ranks_referenced_module_ahead_and_honors_limit() {
    let (dir, ws) = workspace("map");
    dir.write(
        "lib.rs",
        "mod shared;\nmod leaf;\n\npub fn user() -> i32 { shared::helper() + leaf::orphan() }\n",
    );
    dir.write("shared.rs", "pub fn helper() -> i32 { 1 }\n");
    dir.write("leaf.rs", "pub fn orphan() -> i32 { 2 }\n");

    let map = ws.map(None, 100);
    let map = match map {
        Ok(v) => v,
        Err(e) => panic!("map: {e}"),
    };
    assert!(!map.files.is_empty());
    assert!(map.files[0].path == "lib.rs", "top file should be lib.rs");

    let limited = ws.map(None, 2);
    let limited = match limited {
        Ok(v) => v,
        Err(e) => panic!("limited map: {e}"),
    };
    let count: usize = limited.files.iter().map(|f| f.items.len()).sum();
    assert!(count <= 2 || limited.truncated_count > 0);
}

#[test]
fn search_ranks_exact_matches_first() {
    let (dir, ws) = workspace("search");
    dir.write(
        "lib.rs",
        "pub fn helper() {}\npub fn helper_extra() {}\npub fn other() {}\n",
    );
    let result = ws.search("helper", 10);
    let result = match result {
        Ok(v) => v,
        Err(e) => panic!("search: {e}"),
    };
    assert!(!result.hits.is_empty());
    assert_eq!(result.hits[0].item.name, "helper");
    assert!(result.hits.iter().any(|h| h.item.name == "helper_extra"));
    assert!(!result.hits.iter().any(|h| h.item.name == "other"));
    assert!(result
        .hits
        .iter()
        .all(|h| h.provenance == Provenance::SyntaxOnly));
}

#[test]
fn def_resolves_locations_and_symbols_with_syntax_provenance() {
    let (dir, ws) = workspace("def");
    dir.write(
        "lib.rs",
        "pub struct Config;\n\nimpl Config {\n    pub fn new() -> Self { Config }\n}\n",
    );
    dir.write("other.rs", "pub fn helper() {}\n");

    let by_loc = ws.def(&DefTarget::Location {
        path: "lib.rs".to_string(),
        line: 3,
        col: 7,
    });
    let by_loc = match by_loc {
        Ok(v) => v,
        Err(e) => panic!("def location: {e}"),
    };
    assert!(!by_loc.matches.is_empty());
    assert_eq!(by_loc.matches[0].item.name, "Config");
    assert_eq!(by_loc.matches[0].provenance, Provenance::SyntaxOnly);

    let by_name = ws.def(&DefTarget::Symbol("helper".to_string()));
    let by_name = match by_name {
        Ok(v) => v,
        Err(e) => panic!("def symbol: {e}"),
    };
    assert!(by_name
        .matches
        .iter()
        .any(|m| m.path == "other.rs" && m.item.name == "helper"));

    let missing = ws.def(&DefTarget::Symbol("nope".to_string()));
    let missing = match missing {
        Ok(v) => v,
        Err(e) => panic!("def missing: {e}"),
    };
    assert!(missing.matches.is_empty());
}

#[test]
fn impls_resolve_both_directions_across_languages() {
    let (dir, ws) = workspace("impls");
    dir.write(
        "lib.rs",
        "pub trait Render;\npub struct Circle;\nimpl Render for Circle {}\n",
    );
    dir.write("app.ts", "export interface Shape { area(): number; }\nexport class Circle implements Shape { area(): number { return 1; } }\n");
    dir.write(
        "pkg/mod.py",
        "class Base:\n    pass\nclass Sub(Base):\n    pass\n",
    );

    let rust_impl = ws.impls("Render", 10);
    let rust_impl = match rust_impl {
        Ok(v) => v,
        Err(e) => panic!("rust impls: {e}"),
    };
    assert!(rust_impl
        .entries
        .iter()
        .any(|e| e.subject == "Circle" && e.target == "Render"));

    let rust_for = ws.impls("Circle", 10);
    let rust_for = match rust_for {
        Ok(v) => v,
        Err(e) => panic!("rust for: {e}"),
    };
    assert!(rust_for.entries.iter().any(|e| e.target == "Render"));

    let ts_impl = ws.impls("Shape", 10);
    let ts_impl = match ts_impl {
        Ok(v) => v,
        Err(e) => panic!("ts impls: {e}"),
    };
    assert!(ts_impl
        .entries
        .iter()
        .any(|e| e.subject == "Circle" && e.target == "Shape"));

    let py_impl = ws.impls("Base", 10);
    let py_impl = match py_impl {
        Ok(v) => v,
        Err(e) => panic!("py impls: {e}"),
    };
    assert!(py_impl
        .entries
        .iter()
        .any(|e| e.subject == "Sub" && e.target == "Base"));
}
