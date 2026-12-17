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
use crate::code::model::{Provenance, ShowSelector, SymbolKind};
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
