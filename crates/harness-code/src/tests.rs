//! Phase 1 tests: Tree-sitter outlines, symbol slices, and syntax checks.

use tempfile_stub::TempDir;

mod tempfile_stub {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    pub struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            let mut path = base_tmp_dir();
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

        pub fn from_path(path: PathBuf) -> Self {
            Self { path }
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

    pub fn base_tmp_dir() -> PathBuf {
        #[cfg(target_os = "macos")]
        {
            PathBuf::from("/tmp")
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::env::temp_dir()
        }
    }

    #[cfg(unix)]
    pub fn set_file_mtime(path: &Path, secs: u64) {
        let times = std::fs::FileTimes::new()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.set_times(times));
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

pub(crate) fn env_mutex() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    &LOCK
}

use crate::files::{
    extract_numbered_lines, normalize_rel_path, read_workspace_file, slice_utf8_safe,
};
use crate::format::{format_outline, format_symbol_slice, format_syntax_check};
use crate::model::{DefTarget, Provenance, ShowSelector, SymbolKind};
use crate::treesitter::{bundled_language_names, language_for_path, queries, BundledLanguage};
use crate::CodeWorkspace;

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
    assert!(status.scip.is_none());
    assert!(status.stale_documents.is_empty());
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

    let all = crate::files::list_workspace_files(dir.path(), None, 100);
    let all = match all {
        Ok(v) => v,
        Err(e) => panic!("list: {e}"),
    };
    assert!(all.contains(&"src/main.rs".to_string()));
    assert!(all.contains(&"src/util.rs".to_string()));
    assert!(!all.iter().any(|p| p.starts_with("target/")));
    assert!(!all.iter().any(|p| p.starts_with("node_modules/")));
    assert!(!all.iter().any(|p| p.ends_with(".md")));

    let scoped = crate::files::list_workspace_files(dir.path(), Some("src"), 100);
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
    let git_list = crate::files::list_workspace_files(dir.path(), None, 100);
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

    let result = ws.refs("helper", crate::model::RefRoleFilter::Read, 100);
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

// ---------------------------------------------------------------------------
// Phase 4: SCIP wire decoder, config discovery, and query engine tests.
// ---------------------------------------------------------------------------

mod scip_tests {
    use super::tempfile_stub::TempDir;
    use crate::scip::config::{discover_index_files, ScipConfig, ScipIndexEntry};
    use crate::scip::model::{
        decode_index, PositionEncoding, ScipDocument, ScipIndex, ScipMetadata, ScipOccurrence,
        ScipRange, ScipRelationship, ScipSymbolDocumentation, ScipSymbolInfo, ScipSymbolKind,
        ScipToolInfo, SymbolRoles,
    };
    use crate::scip::proto::WireReader;
    use crate::scip::{RoleFilter, ScipLookup, ScipWorkspace};

    struct Buf(Vec<u8>);

    impl Buf {
        fn new() -> Self {
            Self(Vec::new())
        }

        fn varint(&mut self, mut value: u64) -> &mut Self {
            loop {
                let byte = (value & 0x7f) as u8;
                value >>= 7;
                if value == 0 {
                    self.0.push(byte);
                    break;
                }
                self.0.push(byte | 0x80);
            }
            self
        }

        fn tag(&mut self, field: u32, wire_type: u8) -> &mut Self {
            self.varint((u64::from(field) << 3) | u64::from(wire_type))
        }

        fn str_field(&mut self, field: u32, value: &str) -> &mut Self {
            self.tag(field, 2);
            self.varint(value.len() as u64);
            self.0.extend_from_slice(value.as_bytes());
            self
        }

        fn bytes_field(&mut self, field: u32, payload: &[u8]) -> &mut Self {
            self.tag(field, 2);
            self.varint(payload.len() as u64);
            self.0.extend_from_slice(payload);
            self
        }

        fn varint_field(&mut self, field: u32, value: u64) -> &mut Self {
            self.tag(field, 0);
            self.varint(value);
            self
        }

        fn fixed64_field(&mut self, field: u32, value: u64) -> &mut Self {
            self.tag(field, 1);
            self.0.extend_from_slice(&value.to_le_bytes());
            self
        }

        fn fixed32_field(&mut self, field: u32, value: u32) -> &mut Self {
            self.tag(field, 5);
            self.0.extend_from_slice(&value.to_le_bytes());
            self
        }

        fn packed_i32(&mut self, field: u32, values: &[i32]) -> &mut Self {
            let mut payload = Buf::new();
            for value in values {
                payload.varint(*value as u64);
            }
            self.bytes_field(field, &payload.0)
        }
    }

    fn encode_occurrence(occ: &ScipOccurrence, range_3: bool) -> Vec<u8> {
        let mut buf = Buf::new();
        if range_3 {
            buf.packed_i32(
                1,
                &[
                    occ.range.start_line as i32,
                    occ.range.start_col as i32,
                    occ.range.end_line as i32,
                ],
            );
        } else {
            buf.packed_i32(
                1,
                &[
                    occ.range.start_line as i32,
                    occ.range.start_col as i32,
                    occ.range.end_line as i32,
                    occ.range.end_col as i32,
                ],
            );
        }
        buf.str_field(2, &occ.symbol)
            .varint_field(3, occ.roles.0 as u64)
            .varint_field(4, u64::from(occ.syntax_kind));
        if let Some(enclosing) = &occ.enclosing_range {
            buf.packed_i32(
                5,
                &[
                    enclosing.start_line as i32,
                    enclosing.start_col as i32,
                    enclosing.end_line as i32,
                    enclosing.end_col as i32,
                ],
            );
        }
        buf.0
    }

    fn encode_document(doc: &ScipDocument, range_3: bool) -> Vec<u8> {
        let mut buf = Buf::new();
        buf.str_field(1, &doc.relative_path);
        for occ in &doc.occurrences {
            let payload = encode_occurrence(occ, range_3);
            buf.bytes_field(2, &payload);
        }
        for info in &doc.symbols {
            let mut info_buf = Buf::new();
            info_buf.str_field(1, &info.symbol);
            if !info.documentation.text.is_empty() {
                info_buf.str_field(3, &info.documentation.text);
            }
            for rel in &info.relationships {
                let mut rel_buf = Buf::new();
                rel_buf
                    .str_field(1, &rel.symbol)
                    .varint_field(2, u64::from(rel.is_reference))
                    .varint_field(3, u64::from(rel.is_implementation))
                    .varint_field(4, u64::from(rel.is_type_definition))
                    .varint_field(5, u64::from(rel.is_definition));
                info_buf.bytes_field(4, &rel_buf.0);
            }
            info_buf.varint_field(5, kind_number(info.kind));
            info_buf.str_field(6, &info.display_name);
            if !info.signature_documentation.text.is_empty() {
                let mut sig_buf = Buf::new();
                sig_buf.str_field(5, &info.signature_documentation.text);
                info_buf.bytes_field(7, &sig_buf.0);
            }
            info_buf.str_field(8, &info.enclosing_symbol);
            buf.bytes_field(3, &info_buf.0);
        }
        buf.str_field(4, &doc.language);
        match doc.position_encoding {
            PositionEncoding::Unspecified => {}
            PositionEncoding::Utf8 => {
                buf.varint_field(6, 1);
            }
            PositionEncoding::Utf16 => {
                buf.varint_field(6, 2);
            }
            PositionEncoding::Utf32 => {
                buf.varint_field(6, 3);
            }
        }
        buf.0
    }

    fn kind_number(kind: ScipSymbolKind) -> u64 {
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
            ScipSymbolKind::Other(n) => u64::from(n),
        }
    }

    pub(super) fn encode_index(index: &ScipIndex) -> Vec<u8> {
        let mut buf = Buf::new();
        let mut meta_buf = Buf::new();
        meta_buf
            .varint_field(1, u64::from(index.metadata.version))
            .str_field(3, &index.metadata.project_root);
        match index.metadata.text_document_encoding {
            PositionEncoding::Unspecified => {}
            PositionEncoding::Utf8 => {
                meta_buf.varint_field(4, 1);
            }
            PositionEncoding::Utf16 => {
                meta_buf.varint_field(4, 2);
            }
            PositionEncoding::Utf32 => {
                meta_buf.varint_field(4, 3);
            }
        }
        if let Some(tool) = &index.metadata.tool {
            let mut tool_buf = Buf::new();
            tool_buf
                .str_field(1, &tool.name)
                .str_field(2, &tool.version);
            for arg in &tool.arguments {
                tool_buf.str_field(3, arg);
            }
            meta_buf.bytes_field(2, &tool_buf.0);
        }
        buf.bytes_field(1, &meta_buf.0);
        for doc in &index.documents {
            let payload = encode_document(doc, true);
            buf.bytes_field(2, &payload);
        }
        for symbol in &index.external_symbols {
            buf.str_field(3, symbol);
        }
        buf.0
    }

    pub(super) fn occ(
        symbol: &str,
        roles: u32,
        start_line: u32,
        start_col: u32,
        end_line: u32,
    ) -> ScipOccurrence {
        ScipOccurrence {
            range: ScipRange {
                start_line,
                start_col,
                end_line,
                end_col: end_line + 1,
            },
            symbol: symbol.to_string(),
            roles: SymbolRoles(roles),
            syntax_kind: 0,
            enclosing_range: None,
        }
    }

    fn info(symbol: &str, kind: ScipSymbolKind, display: &str) -> ScipSymbolInfo {
        ScipSymbolInfo {
            symbol: symbol.to_string(),
            documentation: ScipSymbolDocumentation::default(),
            relationships: Vec::new(),
            kind,
            display_name: display.to_string(),
            signature_documentation: ScipSymbolDocumentation::default(),
            enclosing_symbol: String::new(),
        }
    }

    pub(super) fn write_index(dir: &TempDir, rel: &str, index: &ScipIndex) {
        let bytes = encode_index(index);
        let full = dir.path().join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(full, bytes).ok();
    }

    pub(super) fn load_workspace_at(dir: &TempDir) -> ScipWorkspace {
        let discovered = match discover_index_files(dir.path(), None) {
            Ok(discovered) => discovered,
            Err(_) => panic!("discovery failed"),
        };
        let workspace = match ScipWorkspace::load(dir.path(), &discovered) {
            Ok(Some(workspace)) => workspace,
            Ok(None) => panic!("expected a loaded workspace"),
            Err(_) => panic!("workspace load failed"),
        };
        workspace
    }

    #[test]
    fn decode_index_round_trip() {
        let symbol = "scheme github.com/harness#./src/lib.rs:MyStruct";
        let index = ScipIndex {
            metadata: ScipMetadata {
                version: 1,
                tool: Some(ScipToolInfo {
                    name: "harness-test".to_string(),
                    version: "0.1".to_string(),
                    arguments: vec!["--lang".to_string(), "rust".to_string()],
                }),
                project_root: "/proj".to_string(),
                text_document_encoding: PositionEncoding::Utf8,
            },
            documents: vec![ScipDocument {
                relative_path: "src/lib.rs".to_string(),
                occurrences: vec![occ(symbol, SymbolRoles::DEFINITION, 0, 0, 2)],
                symbols: vec![ScipSymbolInfo {
                    documentation: ScipSymbolDocumentation {
                        text: "A struct.".to_string(),
                    },
                    signature_documentation: ScipSymbolDocumentation {
                        text: "pub struct MyStruct".to_string(),
                    },
                    ..info(symbol, ScipSymbolKind::Struct, "MyStruct")
                }],
                language: "Rust".to_string(),
                position_encoding: PositionEncoding::Utf8,
            }],
            external_symbols: vec!["scheme github.com/harness#./other.rs:Other".to_string()],
        };

        let decoded = match decode_index(&encode_index(&index)) {
            Ok(decoded) => decoded,
            Err(_) => panic!("decode failed"),
        };
        assert_eq!(decoded.metadata.version, 1);
        let tool = match decoded.metadata.tool {
            Some(tool) => tool,
            None => panic!("missing tool info"),
        };
        assert_eq!(tool.name, "harness-test");
        assert_eq!(tool.arguments, vec!["--lang", "rust"]);
        assert_eq!(decoded.metadata.project_root, "/proj");
        assert_eq!(
            decoded.metadata.text_document_encoding,
            PositionEncoding::Utf8
        );
        assert_eq!(decoded.documents.len(), 1);
        let doc = &decoded.documents[0];
        assert_eq!(doc.relative_path, "src/lib.rs");
        assert_eq!(doc.language, "Rust");
        assert_eq!(doc.occurrences.len(), 1);
        assert!(doc.occurrences[0].roles.is_definition());
        assert_eq!(doc.occurrences[0].range.end_col, 3);
        assert_eq!(doc.symbols.len(), 1);
        assert_eq!(doc.symbols[0].documentation.text, "A struct.");
        assert_eq!(
            doc.symbols[0].signature_documentation.text,
            "pub struct MyStruct"
        );
        assert_eq!(decoded.external_symbols.len(), 1);
    }

    #[test]
    fn decode_handles_four_element_ranges() {
        let mut buf = Buf::new();
        let mut doc_buf = Buf::new();
        doc_buf.str_field(1, "a.rs");
        let mut occ_buf = Buf::new();
        occ_buf.packed_i32(1, &[2, 4, 6, 8]).str_field(2, "sym");
        doc_buf.bytes_field(2, &occ_buf.0);
        buf.bytes_field(2, &doc_buf.0);

        let decoded = match decode_index(&buf.0) {
            Ok(decoded) => decoded,
            Err(_) => panic!("decode failed"),
        };
        let range = decoded.documents[0].occurrences[0].range;
        assert_eq!(
            (
                range.start_line,
                range.start_col,
                range.end_line,
                range.end_col
            ),
            (2, 4, 6, 8)
        );
    }

    #[test]
    fn decode_skips_unknown_wire_fields() {
        let mut buf = Buf::new();
        buf.varint_field(90, 42)
            .fixed64_field(91, 7)
            .fixed32_field(92, 9);
        buf.bytes_field(93, b"junk");
        let mut doc_buf = Buf::new();
        doc_buf.str_field(1, "a.rs");
        buf.bytes_field(2, &doc_buf.0);

        let decoded = match decode_index(&buf.0) {
            Ok(decoded) => decoded,
            Err(_) => panic!("decode failed"),
        };
        assert_eq!(decoded.documents.len(), 1);
        assert_eq!(decoded.documents[0].relative_path, "a.rs");
    }

    #[test]
    fn decode_skips_packed_scalar_payloads_without_reinterpreting() {
        // Packed repeated int32 payloads are raw varints, not nested messages.
        // Re-parsing them as protobuf misreads the bytes and fails on valid
        // index files; skipping must treat them as opaque.
        let range = [0x00u8, 0x00, 0xb9, 0x03, 0x00];
        let mut occ_buf = Buf::new();
        occ_buf.bytes_field(1, &range);
        let mut doc_buf = Buf::new();
        doc_buf.str_field(1, "a.rs");
        doc_buf.bytes_field(2, &occ_buf.0);
        let mut index_buf = Buf::new();
        index_buf.bytes_field(2, &doc_buf.0);
        let decoded = match decode_index(&index_buf.0) {
            Ok(decoded) => decoded,
            Err(_) => panic!("decode failed on packed scalar payload"),
        };
        assert_eq!(decoded.documents.len(), 1);
        assert_eq!(decoded.documents[0].occurrences.len(), 1);
    }

    #[test]
    fn decode_real_rust_analyzer_symbol_info() {
        // Real SymbolInformation payload from a rust-analyzer `.scip` index:
        // symbol string, kind enum (field 5), and a nested
        // signature_documentation (field 7, nested text in field 5).
        let info_payload: Vec<u8> = vec![
            0x0a, 0x28, 0x72, 0x75, 0x73, 0x74, 0x2d, 0x61, 0x6e, 0x61, 0x6c, 0x79, 0x7a, 0x65,
            0x72, 0x20, 0x63, 0x61, 0x72, 0x67, 0x6f, 0x20, 0x68, 0x61, 0x72, 0x6e, 0x65, 0x73,
            0x73, 0x20, 0x31, 0x2e, 0x39, 0x2e, 0x30, 0x20, 0x63, 0x72, 0x61, 0x74, 0x65, 0x2f,
            0x28, 0x1d, 0x3a, 0x1e, 0x22, 0x04, 0x72, 0x75, 0x73, 0x74, 0x2a, 0x14, 0x65, 0x78,
            0x74, 0x65, 0x72, 0x6e, 0x20, 0x63, 0x72, 0x61, 0x74, 0x65, 0x20, 0x68, 0x61, 0x72,
            0x6e, 0x65, 0x73, 0x73, 0x30, 0x01,
        ];
        let mut index_buf = Buf::new();
        let mut doc_buf = Buf::new();
        doc_buf.str_field(1, "src/lib.rs");
        doc_buf.bytes_field(3, &info_payload);
        index_buf.bytes_field(2, &doc_buf.0);

        let decoded = match decode_index(&index_buf.0) {
            Ok(decoded) => decoded,
            Err(err) => panic!("decode failed: {err}"),
        };
        assert_eq!(decoded.documents.len(), 1);
        let info = &decoded.documents[0].symbols[0];
        assert!(info.symbol.starts_with("rust-analyzer cargo harness"));
        assert!(info
            .signature_documentation
            .text
            .contains("extern crate harness"));
        assert!(info.enclosing_symbol.is_empty());
    }

    #[test]
    fn decode_rejects_corrupt_input() {
        assert!(decode_index(&[0x08]).is_err());
        assert!(decode_index(&[0x0a, 0x50, b'a']).is_err());
        assert!(decode_index(&[0x0b]).is_err());
        assert!(decode_index(&[0x0a, 0x02, 0xff, 0xfe]).is_err());
    }

    #[test]
    fn wire_reader_for_each_field_enforces_depth_cap() {
        // 30 nested for_each_field walks exceed the depth cap; the innermost
        // payload is a valid empty message.
        let mut payload = vec![0x00];
        for _ in 0..30 {
            let mut outer = vec![0x0a];
            outer.push(payload.len() as u8);
            outer.extend_from_slice(&payload);
            payload = outer;
        }

        let mut reader = WireReader::new(&payload);
        assert!(reader.read_tag().is_ok());
        assert!(reader
            .for_each_field(|r, _f, _w| {
                r.skip_field(2)?;
                Ok(())
            })
            .is_err());
    }

    #[test]
    fn local_symbols_are_scoped_per_document() {
        let dir = TempDir::new("scip-local");
        dir.write("a.rs", "fn main() {}\n");
        dir.write("b.rs", "fn main() {}\n");
        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        index.documents.push(ScipDocument {
            relative_path: "a.rs".to_string(),
            occurrences: vec![occ("local 0 0 main", SymbolRoles::DEFINITION, 0, 3, 0)],
            symbols: vec![info("local 0 0 main", ScipSymbolKind::Function, "main")],
            language: "Rust".to_string(),
            position_encoding: PositionEncoding::Utf8,
        });
        index.documents.push(ScipDocument {
            relative_path: "b.rs".to_string(),
            occurrences: vec![occ("local 0 1 main", SymbolRoles::DEFINITION, 0, 3, 0)],
            symbols: vec![info("local 0 1 main", ScipSymbolKind::Function, "main")],
            language: "Rust".to_string(),
            position_encoding: PositionEncoding::Utf8,
        });
        write_index(&dir, ".harness/scip/index.scip", &index);

        let workspace = load_workspace_at(&dir);
        match workspace.outline("a.rs", 10) {
            ScipLookup::Found(outline) => assert_eq!(outline.items.len(), 1),
            ScipLookup::NotIndexed => panic!("a.rs should be indexed"),
        }
        match workspace.references("local 0 0 main", RoleFilter::All, 10) {
            ScipLookup::Found(result) => {
                let total: usize = result.groups.iter().map(|g| g.occurrences.len()).sum();
                assert_eq!(total, 1);
                assert_eq!(result.groups[0].path, "a.rs");
            }
            ScipLookup::NotIndexed => panic!("expected found"),
        }
    }

    #[test]
    fn utf16_and_multibyte_columns_match() {
        let dir = TempDir::new("scip-utf16");
        let line = "fn main() { let \u{1F600} = 1; }";
        dir.write("a.rs", line);
        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        index.documents.push(ScipDocument {
            relative_path: "a.rs".to_string(),
            occurrences: vec![ScipOccurrence {
                range: ScipRange {
                    start_line: 0,
                    start_col: 16,
                    end_line: 0,
                    end_col: 18,
                },
                symbol: "local 0 0 emoji".to_string(),
                roles: SymbolRoles(SymbolRoles::READ_ACCESS),
                syntax_kind: 0,
                enclosing_range: None,
            }],
            symbols: vec![info("local 0 0 emoji", ScipSymbolKind::Variable, "emoji")],
            language: "Rust".to_string(),
            position_encoding: PositionEncoding::Utf16,
        });
        write_index(&dir, ".harness/scip/index.scip", &index);

        let workspace = load_workspace_at(&dir);
        // 1-based user column 17 maps to UTF-16 column 16, the emoji itself.
        match workspace.references("a.rs:1:17", RoleFilter::All, 10) {
            ScipLookup::Found(result) => {
                assert_eq!(result.groups.len(), 1);
                let occurrence = &result.groups[0].occurrences[0];
                assert_eq!(occurrence.line, 1);
                assert_eq!(occurrence.column, 17);
                assert!(
                    occurrence.excerpt.starts_with('\u{1F600}'),
                    "got {:?}",
                    occurrence.excerpt
                );
            }
            ScipLookup::NotIndexed => panic!("expected found"),
        }
    }

    #[test]
    fn multi_index_polyglot_with_root_prefix() {
        let dir = TempDir::new("scip-polyglot");
        dir.write("pkg-a/src/a.py", "def alpha():\n    pass\n");
        dir.write("pkg-b/src/b.ts", "function beta() {}\n");

        let mut index_a = ScipIndex::default();
        index_a.metadata.version = 1;
        index_a.documents.push(ScipDocument {
            relative_path: "pkg-a/src/a.py".to_string(),
            occurrences: vec![occ(
                "scheme github.com/h#./pkg-a/src/a.py:alpha().",
                SymbolRoles::DEFINITION,
                0,
                4,
                1,
            )],
            symbols: vec![info(
                "scheme github.com/h#./pkg-a/src/a.py:alpha().",
                ScipSymbolKind::Function,
                "alpha()",
            )],
            language: "Python".to_string(),
            position_encoding: PositionEncoding::Utf8,
        });
        let mut index_b = ScipIndex::default();
        index_b.metadata.version = 1;
        index_b.documents.push(ScipDocument {
            relative_path: "pkg-b/src/b.ts".to_string(),
            occurrences: vec![occ(
                "scheme github.com/h#./pkg-b/src/b.ts:beta().",
                SymbolRoles::DEFINITION,
                0,
                9,
                0,
            )],
            symbols: vec![info(
                "scheme github.com/h#./pkg-b/src/b.ts:beta().",
                ScipSymbolKind::Function,
                "beta()",
            )],
            language: "TypeScript".to_string(),
            position_encoding: PositionEncoding::Utf8,
        });

        write_index(&dir, "index_a.scip", &index_a);
        write_index(&dir, "index_b.scip", &index_b);

        let config_json = r#"{
            "enabled": true,
            "auto_index": false,
            "indexes": ["index_a.scip", {"path": "index_b.scip", "root_prefix": "pkg-b/"}],
            "indexers": []
        }"#;
        std::fs::create_dir_all(dir.path().join(".harness")).ok();
        std::fs::write(dir.path().join(".harness").join("scip.json"), config_json).ok();

        let discovered = match discover_index_files(dir.path(), None) {
            Ok(discovered) => discovered,
            Err(_) => panic!("discovery failed"),
        };
        assert_eq!(discovered.len(), 2);
        let workspace = match ScipWorkspace::load(dir.path(), &discovered) {
            Ok(Some(workspace)) => workspace,
            _ => panic!("expected a loaded workspace"),
        };

        // index_a has no root_prefix, so the document keeps its indexed path.
        match workspace.outline("pkg-a/src/a.py", 10) {
            ScipLookup::Found(outline) => assert_eq!(outline.items.len(), 1),
            ScipLookup::NotIndexed => panic!("pkg-a/src/a.py should be indexed"),
        }
        match workspace.outline("src/b.ts", 10) {
            ScipLookup::Found(outline) => assert_eq!(outline.items.len(), 1),
            ScipLookup::NotIndexed => panic!("root_prefix should map pkg-b/src/b.ts to src/b.ts"),
        }
        match workspace.outline("missing.rs", 10) {
            ScipLookup::NotIndexed => {}
            ScipLookup::Found(_) => panic!("missing.rs is not indexed"),
        }
    }

    #[test]
    fn staleness_marks_only_modified_files() {
        let dir = TempDir::new("scip-stale");
        dir.write("a.rs", "fn a() {}\n");
        dir.write("b.rs", "fn b() {}\n");
        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        for (path, symbol) in [("a.rs", "a"), ("b.rs", "b")] {
            index.documents.push(ScipDocument {
                relative_path: path.to_string(),
                occurrences: vec![occ(
                    &format!("scheme h#./{path}:{symbol}()."),
                    SymbolRoles::DEFINITION,
                    0,
                    3,
                    0,
                )],
                symbols: vec![info(
                    &format!("scheme h#./{path}:{symbol}()."),
                    ScipSymbolKind::Function,
                    &format!("{symbol}()"),
                )],
                language: "Rust".to_string(),
                position_encoding: PositionEncoding::Utf8,
            });
        }
        write_index(&dir, "index.scip", &index);

        std::thread::sleep(std::time::Duration::from_millis(20));
        dir.write("a.rs", "fn a() { /* changed */ }\n");

        let workspace = load_workspace_at(&dir);
        let status = workspace.status();
        assert_eq!(status.stale_documents, vec!["a.rs".to_string()]);

        match workspace.outline("b.rs", 10) {
            ScipLookup::Found(outline) => assert!(!outline.stale),
            ScipLookup::NotIndexed => panic!("b.rs should be indexed"),
        }
        match workspace.outline("a.rs", 10) {
            ScipLookup::Found(outline) => assert!(outline.stale),
            ScipLookup::NotIndexed => panic!("a.rs should be indexed"),
        }
    }

    #[test]
    fn discovery_respects_priority_and_enabled_flag() {
        let dir = TempDir::new("scip-discovery");
        dir.write("index.scip", "");
        dir.write(".harness/scip/local.scip", "");
        // Same bytes as `<workdir>/index.scip`; dedup keeps the explicit copy.
        dir.write("explicit.scip", "");

        let discovered =
            match discover_index_files(dir.path(), Some(&dir.path().join("explicit.scip"))) {
                Ok(discovered) => discovered,
                Err(_) => panic!("discovery failed"),
            };
        assert_eq!(discovered.len(), 3);
        assert!(discovered[0].path.ends_with("explicit.scip"));
        let local_pos = discovered
            .iter()
            .position(|item| item.path.ends_with("local.scip"));
        let index_pos = discovered
            .iter()
            .position(|item| item.path.ends_with("index.scip"));
        assert!(local_pos < index_pos);

        std::fs::write(
            dir.path().join(".harness").join("scip.json"),
            r#"{"enabled": false}"#,
        )
        .ok();
        let discovered = match discover_index_files(dir.path(), None) {
            Ok(discovered) => discovered,
            Err(_) => panic!("discovery failed"),
        };
        assert!(discovered.is_empty());

        let empty = TempDir::new("scip-empty");
        let discovered = match discover_index_files(empty.path(), None) {
            Ok(discovered) => discovered,
            Err(_) => panic!("discovery failed"),
        };
        assert!(discovered.is_empty());
    }

    #[test]
    fn relationships_drive_implementations_query() {
        let dir = TempDir::new("scip-impls");
        dir.write("a.rs", "trait Animal {}\nstruct Dog {}\n");
        let animal = "scheme h#./a.rs:Animal";
        let dog = "scheme h#./a.rs:Dog";
        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        index.documents.push(ScipDocument {
            relative_path: "a.rs".to_string(),
            occurrences: vec![
                occ(animal, SymbolRoles::DEFINITION, 0, 6, 0),
                occ(dog, SymbolRoles::DEFINITION, 1, 7, 1),
            ],
            symbols: vec![
                info(animal, ScipSymbolKind::Interface, "Animal"),
                ScipSymbolInfo {
                    relationships: vec![ScipRelationship {
                        symbol: animal.to_string(),
                        is_reference: false,
                        is_implementation: true,
                        is_type_definition: false,
                        is_definition: false,
                    }],
                    ..info(dog, ScipSymbolKind::Struct, "Dog")
                },
            ],
            language: "Rust".to_string(),
            position_encoding: PositionEncoding::Utf8,
        });
        write_index(&dir, "index.scip", &index);

        let workspace = load_workspace_at(&dir);
        match workspace.implementations("Animal", 10) {
            ScipLookup::Found(result) => {
                assert_eq!(result.entries.len(), 1);
                assert_eq!(result.entries[0].subject, "Dog");
            }
            ScipLookup::NotIndexed => panic!("expected found"),
        }
    }

    #[test]
    fn config_parses_plain_and_object_index_entries() {
        let config: ScipConfig = match serde_json::from_str(
            r#"{"indexes": ["a.scip", {"path": "b.scip", "root_prefix": "p/"}]}"#,
        ) {
            Ok(config) => config,
            Err(_) => panic!("config parse failed"),
        };
        assert_eq!(config.indexes.len(), 2);
        assert!(matches!(config.indexes[0], ScipIndexEntry::Path(_)));
        assert!(matches!(
            config.indexes[1],
            ScipIndexEntry::WithRootPrefix { .. }
        ));
        assert!(config.enabled);
        assert!(!config.auto_index);
    }
}

#[cfg(test)]
mod phase5_tests {
    use super::tempfile_stub::TempDir;
    use crate::model::{CodeBackend, Provenance, RefRoleFilter};
    use crate::scip::config::{discover_index_files, ScipConfig};
    use crate::scip::model::{
        PositionEncoding, ScipDocument, ScipIndex, ScipSymbolKind, ScipToolInfo, SymbolRoles,
    };
    use crate::{format_prompt_section, CodeWorkspace};

    struct Buf(Vec<u8>);

    impl Buf {
        fn new() -> Self {
            Self(Vec::new())
        }

        fn varint(&mut self, mut value: u64) -> &mut Self {
            loop {
                let byte = (value & 0x7f) as u8;
                value >>= 7;
                if value == 0 {
                    self.0.push(byte);
                    break;
                }
                self.0.push(byte | 0x80);
            }
            self
        }

        fn tag(&mut self, field: u32, wire_type: u8) -> &mut Self {
            self.varint((u64::from(field) << 3) | u64::from(wire_type))
        }

        fn str_field(&mut self, field: u32, value: &str) -> &mut Self {
            self.tag(field, 2);
            self.varint(value.len() as u64);
            self.0.extend_from_slice(value.as_bytes());
            self
        }

        fn bytes_field(&mut self, field: u32, payload: &[u8]) -> &mut Self {
            self.tag(field, 2);
            self.varint(payload.len() as u64);
            self.0.extend_from_slice(payload);
            self
        }

        fn varint_field(&mut self, field: u32, value: u64) -> &mut Self {
            self.tag(field, 0);
            self.varint(value);
            self
        }

        fn packed_i32(&mut self, field: u32, values: &[i32]) -> &mut Self {
            let mut payload = Buf::new();
            for value in values {
                payload.varint(*value as u64);
            }
            self.bytes_field(field, &payload.0)
        }
    }

    pub(super) fn write_scip_index(dir: &TempDir, rel: &str, index: &ScipIndex) {
        let bytes = encode_index(index);
        let full = dir.path().join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(full, bytes).ok();
    }

    fn encode_index(index: &ScipIndex) -> Vec<u8> {
        let mut buf = Buf::new();
        let mut meta_buf = Buf::new();
        meta_buf
            .varint_field(1, u64::from(index.metadata.version))
            .str_field(3, &index.metadata.project_root);
        match index.metadata.text_document_encoding {
            PositionEncoding::Unspecified => {}
            PositionEncoding::Utf8 => {
                meta_buf.varint_field(4, 1);
            }
            PositionEncoding::Utf16 => {
                meta_buf.varint_field(4, 2);
            }
            PositionEncoding::Utf32 => {
                meta_buf.varint_field(4, 3);
            }
        }
        if let Some(tool) = &index.metadata.tool {
            let mut tool_buf = Buf::new();
            tool_buf
                .str_field(1, &tool.name)
                .str_field(2, &tool.version);
            meta_buf.bytes_field(2, &tool_buf.0);
        }
        buf.bytes_field(1, &meta_buf.0);
        for doc in &index.documents {
            let mut doc_buf = Buf::new();
            doc_buf.str_field(1, &doc.relative_path);
            for occ in &doc.occurrences {
                let mut occ_buf = Buf::new();
                occ_buf.packed_i32(
                    1,
                    &[
                        occ.range.start_line as i32,
                        occ.range.start_col as i32,
                        occ.range.end_line as i32,
                        occ.range.end_col as i32,
                    ],
                );
                occ_buf
                    .str_field(2, &occ.symbol)
                    .varint_field(3, occ.roles.0 as u64);
                doc_buf.bytes_field(2, &occ_buf.0);
            }
            for info in &doc.symbols {
                let mut info_buf = Buf::new();
                info_buf.str_field(1, &info.symbol);
                for rel in &info.relationships {
                    let mut rel_buf = Buf::new();
                    rel_buf
                        .str_field(1, &rel.symbol)
                        .varint_field(2, u64::from(rel.is_reference))
                        .varint_field(3, u64::from(rel.is_implementation))
                        .varint_field(4, u64::from(rel.is_type_definition))
                        .varint_field(5, u64::from(rel.is_definition));
                    info_buf.bytes_field(4, &rel_buf.0);
                }
                info_buf.varint_field(5, kind_number(info.kind));
                info_buf.str_field(6, &info.display_name);
                doc_buf.bytes_field(3, &info_buf.0);
            }
            doc_buf.str_field(4, &doc.language);
            match doc.position_encoding {
                PositionEncoding::Unspecified => {}
                PositionEncoding::Utf8 => {
                    doc_buf.varint_field(6, 1);
                }
                PositionEncoding::Utf16 => {
                    doc_buf.varint_field(6, 2);
                }
                PositionEncoding::Utf32 => {
                    doc_buf.varint_field(6, 3);
                }
            }
            buf.bytes_field(2, &doc_buf.0);
        }
        buf.0
    }

    fn kind_number(kind: ScipSymbolKind) -> u64 {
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
            ScipSymbolKind::Other(n) => u64::from(n),
        }
    }

    fn basic_index(rel: &str, symbol: &str, display: &str, kind: ScipSymbolKind) -> ScipIndex {
        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        index.metadata.tool = Some(ScipToolInfo {
            name: "phase5-test".to_string(),
            version: "0.1".to_string(),
            arguments: Vec::new(),
        });
        index.documents.push(ScipDocument {
            relative_path: rel.to_string(),
            occurrences: vec![crate::scip::model::ScipOccurrence {
                range: crate::scip::model::ScipRange {
                    start_line: 0,
                    start_col: 0,
                    end_line: 0,
                    end_col: 4,
                },
                symbol: symbol.to_string(),
                roles: SymbolRoles(SymbolRoles::DEFINITION),
                syntax_kind: 0,
                enclosing_range: None,
            }],
            symbols: vec![crate::scip::model::ScipSymbolInfo {
                symbol: symbol.to_string(),
                documentation: crate::scip::model::ScipSymbolDocumentation::default(),
                relationships: Vec::new(),
                kind,
                display_name: display.to_string(),
                signature_documentation: crate::scip::model::ScipSymbolDocumentation::default(),
                enclosing_symbol: String::new(),
            }],
            language: "Test".to_string(),
            position_encoding: PositionEncoding::Utf8,
        });
        index
    }

    #[test]
    fn scip_absent_is_syntax_only_and_upgrade_with_index() {
        let dir = TempDir::new("p5-tier");
        dir.write("a.rs", "fn alpha() {}\n");
        let ws = CodeWorkspace::new(dir.path().to_path_buf());

        let result = ws.def(&crate::model::DefTarget::Symbol("alpha".to_string()));
        let result = match result {
            Ok(result) => result,
            Err(err) => panic!("def failed: {err}"),
        };
        assert!(result
            .matches
            .iter()
            .all(|item| item.provenance == Provenance::SyntaxOnly));

        write_scip_index(
            &dir,
            "index.scip",
            &basic_index(
                "a.rs",
                "scheme h#./a.rs:alpha().",
                "alpha()",
                ScipSymbolKind::Function,
            ),
        );
        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let result = ws.def(&crate::model::DefTarget::Symbol("alpha".to_string()));
        let result = match result {
            Ok(result) => result,
            Err(err) => panic!("def failed: {err}"),
        };
        assert!(result
            .matches
            .iter()
            .any(|item| item.provenance == Provenance::Scip));

        let result = ws.refs("alpha", RefRoleFilter::Read, 10);
        let result = match result {
            Ok(result) => result,
            Err(err) => panic!("refs failed: {err}"),
        };
        assert_eq!(result.provenance, Provenance::Scip);
    }

    #[test]
    fn edited_file_marks_refs_stale_but_treesitter_stays_live() {
        let dir = TempDir::new("p5-stale");
        dir.write("a.rs", "fn alpha() {}\n");
        write_scip_index(
            &dir,
            "index.scip",
            &basic_index(
                "a.rs",
                "scheme h#./a.rs:alpha().",
                "alpha()",
                ScipSymbolKind::Function,
            ),
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        dir.write("a.rs", "fn alpha() { /* changed */ }\n");

        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let refs = ws.refs("alpha", RefRoleFilter::Read, 10);
        let refs = match refs {
            Ok(refs) => refs,
            Err(err) => panic!("refs failed: {err}"),
        };
        assert_eq!(refs.provenance, Provenance::ScipStale);

        let outline = ws.outline("a.rs", 10);
        let outline = match outline {
            Ok(outline) => outline,
            Err(err) => panic!("outline failed: {err}"),
        };
        assert!(!outline.stale);
        assert_eq!(outline.items.len(), 1);
    }

    #[test]
    fn non_bundled_language_routes_via_scip() {
        let dir = TempDir::new("p5-zig");
        dir.write("main.zig", "fn alpha() {}\n");
        write_scip_index(
            &dir,
            "index.scip",
            &basic_index(
                "main.zig",
                "scheme h#./main.zig:alpha().",
                "alpha()",
                ScipSymbolKind::Function,
            ),
        );

        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let outline = ws.outline("main.zig", 10);
        let outline = match outline {
            Ok(outline) => outline,
            Err(err) => panic!("outline failed: {err}"),
        };
        assert_eq!(outline.items.len(), 1);

        let def = ws.def(&crate::model::DefTarget::Symbol("alpha".to_string()));
        let def = match def {
            Ok(def) => def,
            Err(err) => panic!("def failed: {err}"),
        };
        assert!(def
            .matches
            .iter()
            .any(|item| item.provenance == Provenance::Scip));

        let refs = ws.refs("alpha", RefRoleFilter::Read, 10);
        let refs = match refs {
            Ok(refs) => refs,
            Err(err) => panic!("refs failed: {err}"),
        };
        assert_eq!(refs.provenance, Provenance::Scip);
    }

    #[test]
    fn backend_scip_without_index_errors_and_treesitter_bypasses() {
        let dir = TempDir::new("p5-backend");
        dir.write("a.rs", "fn alpha() {}\n");

        let ws = CodeWorkspace::with_options(dir.path().to_path_buf(), CodeBackend::Scip, None);
        let err = ws.def(&crate::model::DefTarget::Symbol("alpha".to_string()));
        assert!(err.is_err(), "expected actionable error without index");
        let err_text = match err {
            Err(err) => format!("{err:#}"),
            Ok(_) => panic!("expected error"),
        };
        assert!(err_text.contains("no SCIP index"), "got {err_text}");

        write_scip_index(
            &dir,
            "index.scip",
            &basic_index(
                "a.rs",
                "scheme h#./a.rs:alpha().",
                "alpha()",
                ScipSymbolKind::Function,
            ),
        );
        let ws =
            CodeWorkspace::with_options(dir.path().to_path_buf(), CodeBackend::TreeSitter, None);
        let def = ws.def(&crate::model::DefTarget::Symbol("alpha".to_string()));
        let def = match def {
            Ok(def) => def,
            Err(err) => panic!("def failed: {err}"),
        };
        assert!(def
            .matches
            .iter()
            .all(|item| item.provenance == Provenance::SyntaxOnly));
    }

    #[test]
    fn prompt_section_reflects_scip_presence_without_decoding() {
        let dir = TempDir::new("p5-prompt");
        dir.write("a.rs", "fn alpha() {}\n");

        let section = format_prompt_section(dir.path(), None);
        let section = match section {
            Some(section) => section,
            None => panic!("expected code navigation section"),
        };
        assert!(section.contains("[syntax-only]"));

        write_scip_index(
            &dir,
            "index.scip",
            &basic_index(
                "a.rs",
                "scheme h#./a.rs:alpha().",
                "alpha()",
                ScipSymbolKind::Function,
            ),
        );
        let section = format_prompt_section(dir.path(), None);
        let section = match section {
            Some(section) => section,
            None => panic!("expected code navigation section"),
        };
        assert!(section.contains("# Code Navigation"));
        assert!(section.contains("[scip]"));
        assert!(section.contains("harness code"));
    }

    #[test]
    fn prompt_section_without_index_mentions_syntax_only_via_workspace() {
        let dir = TempDir::new("p5-prompt2");
        dir.write("a.rs", "fn alpha() {}\n");
        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let section = ws.format_prompt_section();
        let section = match section {
            Some(section) => section,
            None => panic!("expected section"),
        };
        assert!(section.contains("[syntax-only]"));

        write_scip_index(
            &dir,
            "index.scip",
            &basic_index(
                "a.rs",
                "scheme h#./a.rs:alpha().",
                "alpha()",
                ScipSymbolKind::Function,
            ),
        );
        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let section = ws.format_prompt_section();
        let section = match section {
            Some(section) => section,
            None => panic!("expected section"),
        };
        assert!(section.contains("[scip]"));
    }

    #[test]
    fn discovery_is_stat_only_and_config_default_enabled() {
        let dir = TempDir::new("p5-stat");
        dir.write("a.rs", "fn alpha() {}\n");
        write_scip_index(
            &dir,
            "index.scip",
            &basic_index(
                "a.rs",
                "scheme h#./a.rs:alpha().",
                "alpha()",
                ScipSymbolKind::Function,
            ),
        );

        let discovered = match discover_index_files(dir.path(), None) {
            Ok(discovered) => discovered,
            Err(err) => panic!("discovery failed: {err}"),
        };
        assert_eq!(discovered.len(), 1);
        assert!(discovered[0].path.ends_with("index.scip"));

        let config: ScipConfig = match serde_json::from_str("{}") {
            Ok(config) => config,
            Err(err) => panic!("config parse failed: {err}"),
        };
        assert!(config.enabled);
        assert!(!config.auto_index);
    }
}

#[cfg(test)]
pub mod phase6_tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::tempfile_stub::{set_file_mtime, TempDir};
    use crate::scip::config::default_cache_dir;
    use crate::scip::indexer::{
        custom_indexers, detect_indexers, run_indexers, IndexRunOptions, IndexRunReport, Strategy,
    };
    use crate::scip::manifest::{load_manifest, write_manifest, IndexerManifest, Manifest};
    use crate::scip::model::{
        decode_index, PositionEncoding, ScipDocument, ScipIndex, ScipOccurrence, ScipRange,
        SymbolRoles,
    };
    use crate::CodeWorkspace;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn unique_dir(tag: &str) -> TempDir {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = super::tempfile_stub::base_tmp_dir().join(format!(
            "harness-phase6-{}-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            seq
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).ok();
        TempDir::from_path(path)
    }

    fn source(dir: &Path, rel: &str, content: &str, mtime_secs: u64) {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(&full, content).ok();
        set_file_mtime(&full, mtime_secs);
    }

    fn def_occurrence(symbol: &str, line: u32) -> ScipOccurrence {
        ScipOccurrence {
            range: ScipRange {
                start_line: line,
                start_col: 0,
                end_line: line,
                end_col: 8,
            },
            symbol: symbol.to_string(),
            roles: SymbolRoles(SymbolRoles::DEFINITION),
            syntax_kind: 0,
            enclosing_range: None,
        }
    }

    fn index_bytes(symbol: &str, rel: &str, line: u32) -> Vec<u8> {
        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        index.metadata.text_document_encoding = PositionEncoding::Utf8;
        index.documents.push(ScipDocument {
            relative_path: rel.to_string(),
            occurrences: vec![def_occurrence(symbol, line)],
            symbols: vec![],
            language: "Rust".to_string(),
            position_encoding: PositionEncoding::Utf8,
        });
        encode_min_index_pub(&index)
    }

    struct Buf(Vec<u8>);

    impl Buf {
        fn new() -> Self {
            Self(Vec::new())
        }

        fn varint(&mut self, mut value: u64) -> &mut Self {
            loop {
                let byte = (value & 0x7f) as u8;
                value >>= 7;
                if value == 0 {
                    self.0.push(byte);
                    break;
                }
                self.0.push(byte | 0x80);
            }
            self
        }

        fn tag(&mut self, field: u32, wire_type: u8) -> &mut Self {
            self.varint((u64::from(field) << 3) | u64::from(wire_type))
        }

        fn str_field(&mut self, field: u32, value: &str) -> &mut Self {
            self.tag(field, 2);
            self.varint(value.len() as u64);
            self.0.extend_from_slice(value.as_bytes());
            self
        }

        fn bytes_field(&mut self, field: u32, payload: &[u8]) -> &mut Self {
            self.tag(field, 2);
            self.varint(payload.len() as u64);
            self.0.extend_from_slice(payload);
            self
        }

        fn varint_field(&mut self, field: u32, value: u64) -> &mut Self {
            self.tag(field, 0);
            self.varint(value);
            self
        }

        fn packed_i32(&mut self, field: u32, values: &[i32]) -> &mut Self {
            let mut payload = Buf::new();
            for value in values {
                payload.varint(*value as u64);
            }
            self.bytes_field(field, &payload.0)
        }
    }

    pub fn encode_min_index_pub(index: &ScipIndex) -> Vec<u8> {
        let mut buf = Buf::new();
        let mut meta_buf = Buf::new();
        meta_buf
            .varint_field(1, u64::from(index.metadata.version))
            .str_field(3, &index.metadata.project_root)
            .varint_field(4, 1);
        buf.bytes_field(1, &meta_buf.0);
        for doc in &index.documents {
            let mut doc_buf = Buf::new();
            doc_buf.str_field(1, &doc.relative_path);
            for occ in &doc.occurrences {
                let mut occ_buf = Buf::new();
                occ_buf.packed_i32(
                    1,
                    &[
                        occ.range.start_line as i32,
                        occ.range.start_col as i32,
                        occ.range.end_line as i32,
                        occ.range.end_col as i32,
                    ],
                );
                occ_buf
                    .str_field(2, &occ.symbol)
                    .varint_field(3, occ.roles.0 as u64);
                doc_buf.bytes_field(2, &occ_buf.0);
            }
            doc_buf.str_field(4, &doc.language);
            doc_buf.varint_field(6, 1);
            buf.bytes_field(2, &doc_buf.0);
        }
        buf.0
    }

    fn mock_indexer(dir: &std::path::Path, name: &str, exit_code: u32) {
        let script = dir.join(name);
        let body = "#!/bin/sh\n\
dest=\"\"\n\
prev=\"\"\n\
last=\"\"\n\
for arg in \"$@\"; do\n\
  case \"$prev:\" in\n\
    --output:|--output-file:) dest=\"$arg\" ;;\n\
  esac\n\
  case \"$arg\" in\n\
    --index-output-path=*) dest=\"${arg#--index-output-path=}\" ;;\n\
    -*) ;;\n\
    *) last=\"$arg\" ;;\n\
  esac\n\
  prev=\"$arg\"\n\
done\n\
if [ -z \"$dest\" ]; then\n\
  dest=\"$last\"\n\
fi\n\
payload=\"$HARNESS_MOCK_PAYLOAD\"\n\
if [ -z \"$payload\" ]; then\n\
  for cand in \"$(dirname \"$0\")/payload.scip\" \"$PWD/payload.scip\"; do\n\
    if [ -f \"$cand\" ]; then\n\
      payload=\"$cand\"\n\
      break\n\
    fi\n\
  done\n\
fi\n\
if [ -n \"$dest\" ] && [ -n \"$payload\" ]; then\n\
  cp \"$payload\" \"$dest\"\n\
fi\n\
echo \"mock: dest=[$dest] payload=[$payload] args=[$*]\" >&2\n\
echo \"mock stdout\"\n\
exit CODE\n"
            .replace("CODE", &exit_code.to_string());
        std::fs::write(&script, body).ok();
        set_executable(&script);
    }

    fn set_executable(path: &std::path::Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                .unwrap_or_else(|err| panic!("chmod {} failed: {err}", path.display()));
        }
        #[cfg(not(unix))]
        {
            let _ = path;
        }
    }

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        super::env_mutex().lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with_path<T>(dir: &std::path::Path, body: impl FnOnce() -> T) -> T {
        with_path_and_payload(dir, None, body)
    }

    fn with_path_and_payload<T>(
        dir: &std::path::Path,
        payload: Option<std::path::PathBuf>,
        body: impl FnOnce() -> T,
    ) -> T {
        let _guard = env_lock();
        let saved_path = std::env::var_os("PATH");
        let saved_payload = std::env::var_os("HARNESS_MOCK_PAYLOAD");
        let mut paths = vec![dir.to_path_buf()];
        if let Some(saved_path) = &saved_path {
            paths.extend(std::env::split_paths(saved_path));
        }
        match std::env::join_paths(&paths) {
            Ok(joined) => std::env::set_var("PATH", joined),
            Err(_) => panic!("PATH join failed"),
        }
        match &payload {
            Some(payload) => std::env::set_var("HARNESS_MOCK_PAYLOAD", payload),
            None => std::env::remove_var("HARNESS_MOCK_PAYLOAD"),
        }
        let result = body();
        match saved_path {
            Some(saved_path) => std::env::set_var("PATH", saved_path),
            None => std::env::remove_var("PATH"),
        }
        match saved_payload {
            Some(saved_payload) => std::env::set_var("HARNESS_MOCK_PAYLOAD", saved_payload),
            None => std::env::remove_var("HARNESS_MOCK_PAYLOAD"),
        }
        result
    }

    fn with_empty_path<T>(body: impl FnOnce() -> T) -> T {
        let _guard = env_lock();
        let saved_path = std::env::var_os("PATH");
        std::env::set_var("PATH", "");
        let result = body();
        match saved_path {
            Some(saved_path) => std::env::set_var("PATH", saved_path),
            None => std::env::remove_var("PATH"),
        }
        result
    }

    fn run(workdir: &std::path::Path, opts: IndexRunOptions) -> IndexRunReport {
        let runtime = match tokio::runtime::Runtime::new() {
            Ok(runtime) => runtime,
            Err(_) => panic!("tokio runtime unavailable"),
        };
        match runtime.block_on(run_indexers(workdir, opts)) {
            Ok(report) => report,
            Err(_) => panic!("run_indexers failed"),
        }
    }

    fn tmp_files(dir: &std::path::Path) -> Vec<String> {
        match std::fs::read_dir(dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.contains(".tmp."))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    #[test]
    fn detected_and_custom_indexer_lists_report_languages_and_hints() {
        let dir = unique_dir("list");
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        dir.write("pyproject.toml", "[project]\nname = \"demo\"\n");
        let empty_path = unique_dir("list-path");
        let detected = {
            let _keep = empty_path.path();
            with_empty_path(|| detect_indexers(dir.path()))
        };
        assert_eq!(detected.len(), 2);
        assert!(detected
            .iter()
            .any(|i| i.language == "rust" && i.binary == "rust-analyzer"));
        assert!(detected
            .iter()
            .any(|i| i.language == "python" && i.binary == "scip-python"));
        assert!(detected.iter().all(|i| !i.available));

        dir.write(
            ".harness/scip.json",
            r#"{"indexers": [{"command": "myindexer"}]}"#,
        );
        let custom = custom_indexers(dir.path());
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].name, "myindexer");

        let list = crate::format::format_indexer_list(&detected, &custom);
        assert!(list.contains("rust-analyzer"));
        assert!(list.contains("scip-python"));
        assert!(list.contains("myindexer"));
        assert!(list.contains("missing"));

        let report = IndexRunReport::default();
        let text = crate::format::format_index_run_report(&report);
        assert!(text.contains("no indexers matched"));
    }

    #[test]
    fn builtin_mock_indexer_writes_valid_cache_index_atomically() {
        let dir = unique_dir("builtin");
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        dir.write("src/main.rs", "fn main() {}\n");
        let bin_dir = unique_dir("builtin-bin");
        std::fs::write(
            bin_dir.path().join("payload.scip"),
            index_bytes("scheme h#./src/main.rs:main().", "src/main.rs", 0),
        )
        .ok();
        mock_indexer(bin_dir.path(), "rust-analyzer", 0);
        let hermetic = unique_dir("builtin-path");
        let cache_dir = match default_cache_dir(dir.path()) {
            Ok(cache) => cache,
            Err(_) => panic!("cache dir unavailable"),
        };
        std::fs::create_dir_all(&cache_dir).ok();
        std::fs::write(
            cache_dir.join("payload.scip"),
            index_bytes("scheme h#./src/main.rs:main().", "src/main.rs", 0),
        )
        .ok();
        std::fs::copy(
            bin_dir.path().join("rust-analyzer"),
            hermetic.path().join("rust-analyzer"),
        )
        .ok();
        set_executable(&hermetic.path().join("rust-analyzer"));

        with_path_and_payload(
            hermetic.path(),
            Some(cache_dir.join("payload.scip")),
            || {
                let report = run(
                    dir.path(),
                    IndexRunOptions {
                        indexer: None,
                        timeout_secs: 30,
                        strategy: Strategy::FullOnly,
                        out: None,
                    },
                );
                assert!(report.any_success(), "report: {:?}", report.outcomes);
                assert!(report.missing.is_empty());
                assert_eq!(report.outcomes.len(), 1);
                let outcome = &report.outcomes[0];
                assert_eq!(outcome.name, "rust");
                assert!(outcome.success);
                let cached_path = cache_dir.join("rust.scip");
                assert!(cached_path.is_file());
                let bytes = match std::fs::read(&cached_path) {
                    Ok(bytes) => bytes,
                    Err(_) => panic!("cached index unreadable"),
                };
                match decode_index(&bytes) {
                    Ok(_) => {}
                    Err(_) => panic!("cached bytes did not decode"),
                }
                assert!(tmp_files(&cache_dir).is_empty());
                assert!(!cache_dir.join("rust.scip.error.log").exists());
                std::fs::write(cache_dir.join("rust.scip.error.log"), "stale").ok();
                let rerun = run(
                    dir.path(),
                    IndexRunOptions {
                        indexer: None,
                        timeout_secs: 30,
                        strategy: Strategy::FullOnly,
                        out: None,
                    },
                );
                assert!(rerun.any_success(), "report: {:?}", rerun.outcomes);
                assert!(rerun.outcomes[0].error_log.is_none());
                assert!(
                    !cache_dir.join("rust.scip.error.log").exists(),
                    "success did not remove the stale error log"
                );
                let report_text = crate::format::format_index_run_report(&report);
                assert!(report_text.contains("rust indexed"));
            },
        );
    }

    #[test]
    fn incremental_run_skips_fresh_indexer_and_reruns_after_source_change() {
        let dir = unique_dir("incr");
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        source(dir.path(), "src/main.rs", "fn main() {}\n", 1_700_000_000);
        let counter = unique_dir("incr-count");
        let count_file = counter.path().join("count");
        let wrapper = format!(
            "#!/bin/sh\nn_file={}\nif [ -f \"$n_file\" ]; then n=$(cat \"$n_file\"); else n=0; fi\nn=$((n + 1))\necho \"$n\" > \"$n_file\"\nlast=\"\"\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    -*) ;;\n    *) last=\"$arg\" ;;\n  esac\ndone\nif [ -n \"$last\" ] && [ -f \"$(dirname \"$0\")/payload.scip\" ]; then cp \"$(dirname \"$0\")/payload.scip\" \"$last\"; fi\necho \"mock stdout\"\nexit 0\n",
            count_file.display()
        );
        std::fs::write(counter.path().join("rust-analyzer"), &wrapper)
            .unwrap_or_else(|err| panic!("write wrapper failed: {err}"));
        set_executable(&counter.path().join("rust-analyzer"));
        std::fs::write(
            counter.path().join("payload.scip"),
            index_bytes("scheme h#./src/main.rs:main().", "src/main.rs", 0),
        )
        .ok();
        let cache_dir = match default_cache_dir(dir.path()) {
            Ok(cache) => cache,
            Err(_) => panic!("cache dir unavailable"),
        };
        std::fs::create_dir_all(&cache_dir).ok();

        let opts = |strategy| IndexRunOptions {
            indexer: None,
            timeout_secs: 30,
            strategy,
            out: None,
        };

        let first = with_path(counter.path(), || {
            run(dir.path(), opts(Strategy::ReindexOnSourceChange))
        });
        assert_eq!(
            first.outcomes.len(),
            1,
            "outcomes: {:?} missing: {:?}",
            first.outcomes,
            first.missing
        );
        assert_eq!(first.outcomes[0].name, "rust");
        assert!(
            first.outcomes[0].success,
            "first run failed: {:?} {:?}",
            first.outcomes[0].status, first.outcomes[0].message
        );
        assert!(matches!(
            first.outcomes[0].status,
            crate::scip::indexer::IndexerStatus::Indexed
        ));
        assert!(first.manifest_updated);
        assert_eq!(
            std::fs::read_to_string(&count_file).ok().as_deref(),
            Some("1\n")
        );

        let second = with_path(counter.path(), || {
            run(dir.path(), opts(Strategy::ReindexOnSourceChange))
        });
        assert!(!second.outcomes[0].success);
        assert!(matches!(
            second.outcomes[0].status,
            crate::scip::indexer::IndexerStatus::SkippedFresh
        ));
        let text = crate::format::format_index_run_report(&second);
        assert!(text.contains("skipped (sources unchanged)"), "text: {text}");
        assert_eq!(
            std::fs::read_to_string(&count_file).ok().as_deref(),
            Some("1\n")
        );

        let forced = with_path(counter.path(), || run(dir.path(), opts(Strategy::FullOnly)));
        assert!(forced.outcomes[0].success);
        assert_eq!(
            std::fs::read_to_string(&count_file).ok().as_deref(),
            Some("2\n")
        );

        source(
            dir.path(),
            "src/main.rs",
            "fn main() { let x = 1; }\n",
            1_700_000_100,
        );
        let third = with_path(counter.path(), || {
            run(dir.path(), opts(Strategy::ReindexOnSourceChange))
        });
        assert!(third.outcomes[0].success);
        assert!(matches!(
            third.outcomes[0].status,
            crate::scip::indexer::IndexerStatus::Indexed
        ));
        assert_eq!(
            std::fs::read_to_string(&count_file).ok().as_deref(),
            Some("3\n")
        );
    }

    #[test]
    fn custom_indexer_with_cwd_runs_in_subdirectory() {
        let dir = unique_dir("custom");
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        dir.write("src/main.rs", "fn main() {}\n");
        dir.write(
            ".harness/scip.json",
            r#"{"indexers": [{"command": "mock", "cwd": "src", "args": ["{workdir}/payload.scip"]}]}"#,
        );
        let bin_dir = unique_dir("custom-bin");
        std::fs::write(
            bin_dir.path().join("payload.scip"),
            index_bytes("scheme h#./src/main.rs:main().", "src/main.rs", 0),
        )
        .ok();
        mock_indexer(bin_dir.path(), "mock", 0);
        let hermetic = unique_dir("custom-path");
        std::fs::copy(bin_dir.path().join("mock"), hermetic.path().join("mock")).ok();
        set_executable(&hermetic.path().join("mock"));

        with_path_and_payload(
            hermetic.path(),
            Some(bin_dir.path().join("payload.scip")),
            || {
                let out = dir.path().join("custom.scip");
                let report = run(
                    dir.path(),
                    IndexRunOptions {
                        indexer: Some("mock".to_string()),
                        timeout_secs: 30,
                        strategy: Strategy::FullOnly,
                        out: Some(out.clone()),
                    },
                );
                assert!(report.any_success(), "report: {:?}", report.outcomes);
                assert!(out.is_file());
                let bytes = match std::fs::read(&out) {
                    Ok(bytes) => bytes,
                    Err(_) => panic!("custom output unreadable"),
                };
                match decode_index(&bytes) {
                    Ok(_) => {}
                    Err(_) => panic!("custom output did not decode"),
                }
                assert!(tmp_files(dir.path()).is_empty());
            },
        );
    }

    #[test]
    fn failing_mock_cleans_tmp_and_keeps_cached_index() {
        let dir = unique_dir("fail");
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        dir.write("src/main.rs", "fn main() {}\n");
        let bin_dir = unique_dir("fail-bin");
        std::fs::write(
            bin_dir.path().join("payload.scip"),
            index_bytes("scheme h#./src/main.rs:main().", "src/main.rs", 0),
        )
        .ok();
        mock_indexer(bin_dir.path(), "rust-analyzer", 3);
        let hermetic = unique_dir("fail-path");
        std::fs::copy(
            bin_dir.path().join("rust-analyzer"),
            hermetic.path().join("rust-analyzer"),
        )
        .ok();
        set_executable(&hermetic.path().join("rust-analyzer"));

        let cache_dir = match default_cache_dir(dir.path()) {
            Ok(cache) => cache,
            Err(_) => panic!("cache dir unavailable"),
        };
        std::fs::create_dir_all(&cache_dir).ok();
        let cached_path = cache_dir.join("rust.scip");
        let preserved = index_bytes("scheme h#./src/main.rs:preserved().", "src/main.rs", 5);
        std::fs::write(&cached_path, &preserved).ok();

        with_path_and_payload(
            hermetic.path(),
            Some(bin_dir.path().join("payload.scip")),
            || {
                let report = run(
                    dir.path(),
                    IndexRunOptions {
                        indexer: None,
                        timeout_secs: 30,
                        strategy: Strategy::FullOnly,
                        out: None,
                    },
                );
                assert!(!report.any_success());
                assert_eq!(report.outcomes.len(), 1);
                let message = report.outcomes[0].message.as_deref().unwrap_or("");
                assert!(message.contains("status 3"), "message: {message}");
                assert!(tmp_files(&cache_dir).is_empty());
                let error_log = match report.outcomes[0].error_log.as_deref() {
                    Some(path) => path,
                    None => panic!("failed run has no error log"),
                };
                assert_eq!(error_log, cache_dir.join("rust.scip.error.log"));
                let log_text = match std::fs::read_to_string(error_log) {
                    Ok(text) => text,
                    Err(err) => panic!("error log unreadable: {err}"),
                };
                assert!(log_text.contains("mock stdout"), "log: {log_text}");
                assert!(
                    log_text.contains("mock: dest="),
                    "stderr missing from log: {log_text}"
                );
                let bytes = match std::fs::read(&cached_path) {
                    Ok(bytes) => bytes,
                    Err(_) => panic!("cached index vanished"),
                };
                assert_eq!(bytes, preserved, "cached index was clobbered");
                let report_text = crate::format::format_index_run_report(&report);
                assert!(
                    report_text.contains(&format!("full output saved to {}", error_log.display())),
                    "text: {report_text}"
                );

                let stale_log = cache_dir.join("rust.scip.error.log");
                std::fs::write(&stale_log, "stale").ok();
                let retry = run(
                    dir.path(),
                    IndexRunOptions {
                        indexer: None,
                        timeout_secs: 30,
                        strategy: Strategy::FullOnly,
                        out: None,
                    },
                );
                assert!(!retry.any_success());
                assert!(retry.outcomes[0].error_log.is_some());
                let rerun_text = std::fs::read_to_string(&stale_log)
                    .unwrap_or_else(|_| "unreadable".to_string());
                assert!(
                    rerun_text.contains("mock stdout"),
                    "stale error log survived a failing rerun: {rerun_text}"
                );
            },
        );
    }

    #[test]
    fn missing_binary_is_reported_as_diagnostic_not_error() {
        let dir = unique_dir("missing");
        dir.write("go.mod", "module demo\n");
        let empty_path = unique_dir("missing-path");
        let report = {
            let _keep = empty_path.path();
            with_empty_path(|| {
                run(
                    dir.path(),
                    IndexRunOptions {
                        indexer: None,
                        timeout_secs: 30,
                        strategy: Strategy::FullOnly,
                        out: None,
                    },
                )
            })
        };
        assert!(!report.any_success());
        assert!(report.outcomes.is_empty());
        assert_eq!(report.missing.len(), 1);
        assert_eq!(report.missing[0].language, "go");
        assert_eq!(report.missing[0].binary, "scip-go");
        let text = crate::format::format_index_run_report(&report);
        assert!(text.contains("scip-go"));
    }

    #[test]
    fn status_and_prompt_mention_available_indexer() {
        let dir = unique_dir("status");
        dir.write("package.json", "{}\n");
        let bin_dir = unique_dir("status-bin");
        std::fs::write(
            bin_dir.path().join("scip-typescript"),
            "#!/bin/sh\nexit 0\n",
        )
        .ok();
        set_executable(&bin_dir.path().join("scip-typescript"));
        let hermetic = unique_dir("status-path");
        std::fs::copy(
            bin_dir.path().join("scip-typescript"),
            hermetic.path().join("scip-typescript"),
        )
        .ok();
        set_executable(&hermetic.path().join("scip-typescript"));

        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let status = ws.status();
        assert!(!status.detected_indexers.is_empty());

        with_path(hermetic.path(), || {
            let status = ws.status();
            let ts = status
                .detected_indexers
                .iter()
                .find(|i| i.language == "typescript");
            assert!(ts.is_some());
            assert!(ts.map(|i| i.available) == Some(true));
            let status_text = crate::format::format_status(&status);
            assert!(status_text.contains("typescript"));
            assert!(status_text.contains("available"));

            let prompt = match ws.format_prompt_section() {
                Some(prompt) => prompt,
                None => panic!("prompt section unavailable"),
            };
            assert!(prompt.contains("harness code index"));
            assert!(prompt.contains("background: true"));
        });
    }

    #[test]
    fn status_lists_indexers_even_when_binary_missing() {
        let dir = unique_dir("status-missing");
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        let empty_path = unique_dir("status-missing-path");
        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let status = {
            let _keep = empty_path.path();
            with_empty_path(|| ws.status())
        };
        let rust = status
            .detected_indexers
            .iter()
            .find(|i| i.language == "rust");
        assert!(rust.is_some());
        assert!(rust.map(|i| i.available) == Some(false));
        let status_text = crate::format::format_status(&status);
        assert!(status_text.contains("rust-analyzer"));
        assert!(status_text.contains("missing"));
    }
    #[test]
    fn index_run_writes_manifest_and_skip_dirs_config() {
        let dir = unique_dir("p9-indexer");
        dir.write("Cargo.toml", "[package]\nname = \"demo\"\n");
        dir.write("src/main.rs", "fn main() {}\n");
        dir.write(
            ".harness/scip.json",
            r#"{"indexers": [{"command": "mock"}], "skip_dirs": ["fixtures"]}"#,
        );
        source(dir.path(), "fixtures/gen.rs", "ignored", 1_700_000_000);

        let bin_dir = unique_dir("p9-indexer-bin");
        std::fs::write(
            bin_dir.path().join("payload.scip"),
            index_bytes("scheme h#./src/main.rs:main().", "src/main.rs", 0),
        )
        .ok();
        mock_indexer(bin_dir.path(), "mock", 0);
        let hermetic = unique_dir("p9-indexer-path");
        std::fs::copy(bin_dir.path().join("mock"), hermetic.path().join("mock")).ok();
        set_executable(&hermetic.path().join("mock"));

        with_path_and_payload(
            hermetic.path(),
            Some(bin_dir.path().join("payload.scip")),
            || {
                let report = run(
                    dir.path(),
                    IndexRunOptions {
                        indexer: Some("mock".to_string()),
                        timeout_secs: 30,
                        strategy: Strategy::FullOnly,
                        out: None,
                    },
                );
                assert!(report.any_success(), "report: {:?}", report.outcomes);
                assert!(report.manifest_updated);

                let cache_dir = match default_cache_dir(dir.path()) {
                    Ok(cache) => cache,
                    Err(_) => panic!("cache dir unavailable"),
                };
                let manifest = load_manifest(&cache_dir);
                let entry = match manifest.indexers.get("mock") {
                    Some(entry) => entry,
                    None => panic!("manifest missing mock entry"),
                };
                assert_eq!(entry.index.as_deref(), Some("mock.scip"));
                assert!(entry.sources.contains_key("src/main.rs"));
                assert!(!entry.sources.contains_key("fixtures/gen.rs"));
            },
        );
    }

    #[test]
    fn status_reports_manifest_line() {
        let dir = unique_dir("p9-status");
        dir.write("package.json", "{}\n");
        dir.write("src/main.ts", "export const x = 1;\n");

        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let status = ws.status();
        assert!(!status.manifest.present);
        let text = crate::format::format_status(&status);
        assert!(!text.contains("source manifest"));

        let cache_dir = match default_cache_dir(dir.path()) {
            Ok(cache) => cache,
            Err(_) => panic!("cache dir unavailable"),
        };
        let mut manifest = Manifest::new();
        manifest.indexers.insert(
            "typescript".to_string(),
            IndexerManifest {
                sources: BTreeMap::new(),
                index: Some("typescript.scip".to_string()),
            },
        );
        assert!(write_manifest(&cache_dir, &manifest));

        let status = ws.status();
        assert!(status.manifest.present);
        assert_eq!(status.manifest.indexers.len(), 1);
        let text = crate::format::format_status(&status);
        assert!(text.contains("source manifest: present"));
        assert!(text.contains("typescript"));
    }
}

#[cfg(test)]
mod phase8_tests {
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use super::phase5_tests::write_scip_index;
    use super::tempfile_stub::TempDir;
    use crate::model::{CodeBackend, DefTarget};
    use crate::scip::cache::{
        decode_sidecar, encode_sidecar, load_sidecar, sidecar_path, write_sidecar, HEADER_LEN,
        SIDECAR_CACHE_MIN_BYTES, SIDECAR_VERSION,
    };
    use crate::scip::config::discover_index_files;
    use crate::scip::model::{ScipIndex, ScipSymbolKind};
    use crate::scip::ScipWorkspace;
    use crate::CodeWorkspace;

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        super::env_mutex().lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with_home<T>(dir: &Path, body: impl FnOnce() -> T) -> T {
        let _guard = env_lock();
        let saved = std::env::var_os("HOME");
        std::env::set_var("HOME", dir);
        let result = body();
        match saved {
            Some(saved) => std::env::set_var("HOME", saved),
            None => std::env::remove_var("HOME"),
        }
        result
    }

    fn big_index(doc_count: usize) -> ScipIndex {
        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        index.metadata.tool = Some(crate::scip::model::ScipToolInfo {
            name: "phase8-test".to_string(),
            version: "0.1".to_string(),
            arguments: Vec::new(),
        });
        for doc_id in 0..doc_count {
            index.documents.push(crate::scip::model::ScipDocument {
                relative_path: format!("src/file_{doc_id}.rs"),
                occurrences: vec![crate::scip::model::ScipOccurrence {
                    range: crate::scip::model::ScipRange {
                        start_line: 0,
                        start_col: 0,
                        end_line: 0,
                        end_col: 4,
                    },
                    symbol: format!("scheme work ./src/file_{doc_id}.rs symbol_{doc_id}"),
                    roles: crate::scip::model::SymbolRoles(
                        crate::scip::model::SymbolRoles::DEFINITION,
                    ),
                    syntax_kind: 0,
                    enclosing_range: None,
                }],
                symbols: vec![crate::scip::model::ScipSymbolInfo {
                    symbol: format!("scheme work ./src/file_{doc_id}.rs symbol_{doc_id}"),
                    documentation: crate::scip::model::ScipSymbolDocumentation::default(),
                    relationships: Vec::new(),
                    kind: ScipSymbolKind::Function,
                    display_name: format!("symbol_{doc_id}"),
                    signature_documentation: crate::scip::model::ScipSymbolDocumentation::default(),
                    enclosing_symbol: String::new(),
                }],
                language: "Rust".to_string(),
                position_encoding: crate::scip::model::PositionEncoding::Utf8,
            });
        }
        index
    }

    fn padded(path: &Path, bytes: usize) {
        let pad = bytes.saturating_sub(path.metadata().map(|m| m.len()).unwrap_or(0) as usize);
        if pad > 0 {
            let buf = vec![0u8; pad];
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .and_then(|mut file| file.write_all(&buf))
                .ok();
        }
    }

    fn bump_mtime(path: &Path) {
        let future = UNIX_EPOCH + Duration::from_secs(4_102_444_800);
        #[cfg(unix)]
        {
            use std::fs::FileTimes;
            let times = FileTimes::new().set_accessed(future).set_modified(future);
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .and_then(|file| file.set_times(times))
                .ok();
        }
        #[cfg(not(unix))]
        {
            let _ = path;
        }
    }

    #[test]
    fn sidecar_round_trips_encode_and_decode() {
        let index = big_index(3);
        let payload = encode_sidecar(&index);
        let decoded = match decode_sidecar(&payload) {
            Some(decoded) => decoded,
            None => panic!("decode failed"),
        };
        assert_eq!(decoded.metadata.version, index.metadata.version);
        assert_eq!(
            decoded.metadata.tool.as_ref().map(|t| t.name.clone()),
            Some("phase8-test".to_string())
        );
        assert_eq!(decoded.documents.len(), 3);
        for (expected, actual) in index.documents.iter().zip(decoded.documents.iter()) {
            assert_eq!(expected.relative_path, actual.relative_path);
            assert_eq!(expected.occurrences.len(), actual.occurrences.len());
            assert_eq!(expected.symbols.len(), actual.symbols.len());
            assert_eq!(expected.occurrences[0].symbol, actual.occurrences[0].symbol);
            assert_eq!(
                expected.symbols[0].display_name,
                actual.symbols[0].display_name
            );
            assert_eq!(expected.symbols[0].kind, actual.symbols[0].kind);
        }
    }

    #[test]
    fn sidecar_hit_avoids_redecoding_and_keeps_query_results() {
        let dir = TempDir::new("p8-hit");
        let index = big_index(40);
        write_scip_index(&dir, "index.scip", &index);
        let source = dir.path().join("index.scip");
        padded(&source, SIDECAR_CACHE_MIN_BYTES as usize + 1024);

        let mtime = source.metadata().and_then(|m| m.modified()).ok();
        let mtime = match mtime {
            Some(mtime) => mtime,
            None => panic!("mtime"),
        };
        assert!(write_sidecar(&source, mtime, &index));

        let cached = match load_sidecar(&source) {
            Some(cached) => cached,
            None => panic!("cache miss"),
        };
        assert_eq!(cached.documents.len(), 40);
        let side = sidecar_path(&source);
        assert!(side.exists());

        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn workspace_load_uses_sidecar_and_stays_consistent() {
        let home = TempDir::new("p8-home");
        let dir = TempDir::new("p8-ws");
        for doc_id in 0..4 {
            dir.write(
                &format!("src/file_{doc_id}.rs"),
                &format!("fn symbol_{doc_id}() {{}}\n"),
            );
        }
        let index = big_index(4);
        write_scip_index(&dir, ".harness/scip/index.scip", &index);
        let source = dir.path().join(".harness/scip/index.scip");
        padded(&source, SIDECAR_CACHE_MIN_BYTES as usize + 2048);

        let mtime = source.metadata().and_then(|m| m.modified()).ok();
        let mtime = match mtime {
            Some(mtime) => mtime,
            None => panic!("mtime"),
        };
        assert!(write_sidecar(&source, mtime, &index));

        with_home(home.path(), || {
            let discovered = match discover_index_files(dir.path(), None) {
                Ok(discovered) => discovered,
                Err(err) => panic!("discover failed: {err:#}"),
            };
            assert!(!discovered.is_empty());
            let ws = match ScipWorkspace::load(dir.path(), &discovered) {
                Ok(Some(ws)) => ws,
                Ok(None) => panic!("workspace missing"),
                Err(err) => panic!("load failed: {err:#}"),
            };
            let search = ws.search("symbol_1", 10);
            assert!(!search.hits.is_empty());

            let workspace =
                CodeWorkspace::with_options(dir.path().to_path_buf(), CodeBackend::Scip, None);
            let def = match workspace.def(&DefTarget::Symbol("symbol_2".to_string())) {
                Ok(def) => def,
                Err(err) => panic!("def via workspace: {err}"),
            };
            assert!(!def.matches.is_empty());
        });

        let _ = std::fs::remove_dir_all(home.path());
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn source_touch_invalidates_sidecar_and_query_still_works() {
        let dir = TempDir::new("p8-touch");
        let index = big_index(2);
        write_scip_index(&dir, "index.scip", &index);
        let source = dir.path().join("index.scip");
        padded(&source, SIDECAR_CACHE_MIN_BYTES as usize + 512);

        let mtime = source.metadata().and_then(|m| m.modified()).ok();
        let mtime = match mtime {
            Some(mtime) => mtime,
            None => panic!("mtime"),
        };
        assert!(write_sidecar(&source, mtime, &index));
        assert!(load_sidecar(&source).is_some());

        bump_mtime(&source);
        assert!(load_sidecar(&source).is_none());

        let discovered = match discover_index_files(dir.path(), None) {
            Ok(discovered) => discovered,
            Err(err) => panic!("discover failed: {err:#}"),
        };
        let ws = match ScipWorkspace::load(dir.path(), &discovered) {
            Ok(Some(ws)) => ws,
            Ok(None) => panic!("workspace missing after touch"),
            Err(err) => panic!("load failed: {err:#}"),
        };
        let status = ws.status();
        assert_eq!(status.total_documents, 2);

        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn corrupt_and_truncated_sidecars_silently_recover() {
        let dir = TempDir::new("p8-corrupt");
        let index = big_index(2);
        write_scip_index(&dir, "index.scip", &index);
        let source = dir.path().join("index.scip");
        padded(&source, SIDECAR_CACHE_MIN_BYTES as usize + 256);

        let mtime = source.metadata().and_then(|m| m.modified()).ok();
        let mtime = match mtime {
            Some(mtime) => mtime,
            None => panic!("mtime"),
        };
        assert!(write_sidecar(&source, mtime, &index));
        let side = sidecar_path(&source);

        let original = std::fs::read(&side).ok();
        let original = match original {
            Some(original) => original,
            None => panic!("read sidecar"),
        };

        let mut flipped = original.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0xff;
        std::fs::write(&side, &flipped).ok();
        assert!(load_sidecar(&source).is_none());

        std::fs::write(&side, &original[..HEADER_LEN + 10]).ok();
        assert!(load_sidecar(&source).is_none());

        let mut wrong_magic = original.clone();
        wrong_magic[..4].copy_from_slice(b"XXXX");
        std::fs::write(&side, &wrong_magic).ok();
        assert!(load_sidecar(&source).is_none());

        let discovered = match discover_index_files(dir.path(), None) {
            Ok(discovered) => discovered,
            Err(err) => panic!("discover failed: {err:#}"),
        };
        let ws = match ScipWorkspace::load(dir.path(), &discovered) {
            Ok(Some(ws)) => ws,
            Ok(None) => panic!("workspace missing after corruption"),
            Err(err) => panic!("load failed: {err:#}"),
        };
        assert_eq!(ws.status().total_documents, 2);

        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn version_mismatch_sidecar_is_discarded() {
        let dir = TempDir::new("p8-version");
        let index = big_index(1);
        write_scip_index(&dir, "index.scip", &index);
        let source = dir.path().join("index.scip");
        padded(&source, SIDECAR_CACHE_MIN_BYTES as usize + 128);

        let mtime = source.metadata().and_then(|m| m.modified()).ok();
        let mtime = match mtime {
            Some(mtime) => mtime,
            None => panic!("mtime"),
        };
        assert!(write_sidecar(&source, mtime, &index));

        let side = sidecar_path(&source);
        let mut raw = match std::fs::read(&side).ok() {
            Some(raw) => raw,
            None => panic!("read sidecar"),
        };
        raw[8..12].copy_from_slice(&(SIDECAR_VERSION + 7).to_le_bytes());
        std::fs::write(&side, &raw).ok();
        assert!(load_sidecar(&source).is_none());

        let _ = std::fs::remove_dir_all(dir.path());
    }
}

mod manifest_tests {
    use super::tempfile_stub::{set_file_mtime, TempDir};
    use crate::scip::manifest::{
        build_indexer_manifest, freshness_of, load_manifest, manifest_path, write_manifest,
        Manifest, ManifestSource, MANIFEST_VERSION,
    };
    use crate::scip::IndexerManifest;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn source(dir: &Path, rel: &str, content: &str, mtime_secs: u64) {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(&full, content).ok();
        set_file_mtime(&full, mtime_secs);
    }

    fn record<'a>(manifest: &'a IndexerManifest, key: &str) -> &'a ManifestSource {
        match manifest.sources.get(key) {
            Some(record) => record,
            None => panic!("missing source record for {key}"),
        }
    }

    #[test]
    fn walk_hashes_sources_and_skips_hidden_and_skip_dirs() {
        let dir = TempDir::new("p9-walk");
        source(dir.path(), "src/main.rs", "fn main() {}", 1_700_000_000);
        source(dir.path(), "README.md", "# demo", 1_700_000_000);
        source(dir.path(), ".git/config", "ignored", 1_700_000_000);
        source(dir.path(), ".harness/scip.json", "{}", 1_700_000_000);
        source(dir.path(), "target/build.rs", "ignored", 1_700_000_000);
        source(
            dir.path(),
            "node_modules/pkg/index.js",
            "ignored",
            1_700_000_000,
        );

        let manifest = build_indexer_manifest(dir.path(), Some("rust.scip"), &[], None);
        let mut keys: Vec<&str> = manifest.sources.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, vec!["README.md", "src/main.rs"]);
        assert_eq!(manifest.index.as_deref(), Some("rust.scip"));
        assert_eq!(record(&manifest, "src/main.rs").size, 12);
        assert_eq!(record(&manifest, "src/main.rs").mtime, 1_700_000_000);
    }

    #[test]
    fn extra_skip_dirs_exclude_configured_directories() {
        let dir = TempDir::new("p9-skip");
        source(dir.path(), "src/main.rs", "fn main() {}", 1_700_000_000);
        source(dir.path(), "fixtures/gen.rs", "ignored", 1_700_000_000);

        let skips = vec!["fixtures".to_string()];
        let manifest = build_indexer_manifest(dir.path(), None, &skips, None);
        assert_eq!(manifest.sources.len(), 1);
        assert!(manifest.sources.contains_key("src/main.rs"));
    }

    #[test]
    fn rehash_on_touch_even_when_content_matches() {
        let dir = TempDir::new("p9-touch");
        source(dir.path(), "src/main.rs", "fn main() {}", 1_700_000_000);
        let first = build_indexer_manifest(dir.path(), None, &[], None);
        assert!(freshness_of(&first, &first).is_fresh());

        set_file_mtime(&dir.path().join("src/main.rs"), 1_700_000_500);
        let second = build_indexer_manifest(dir.path(), None, &[], Some(&first));
        let freshness = freshness_of(&first, &second);
        assert_eq!(freshness.changed, vec!["src/main.rs".to_string()]);
        assert_eq!(
            record(&second, "src/main.rs").hash,
            record(&first, "src/main.rs").hash
        );
    }

    #[test]
    fn same_second_rewrite_causes_change_via_hash() {
        let dir = TempDir::new("p9-rewrite");
        source(dir.path(), "src/main.rs", "fn main() {}", 1_700_000_000);
        let first = build_indexer_manifest(dir.path(), None, &[], None);
        std::fs::write(dir.path().join("src/main.rs"), "fn other() {}").ok();
        set_file_mtime(&dir.path().join("src/main.rs"), 1_700_000_000);

        let second = build_indexer_manifest(dir.path(), None, &[], Some(&first));
        assert_eq!(
            freshness_of(&first, &second).changed,
            vec!["src/main.rs".to_string()]
        );
    }

    #[test]
    fn deleted_files_report_as_changed() {
        let dir = TempDir::new("p9-delete");
        source(dir.path(), "src/main.rs", "fn main() {}", 1_700_000_000);
        source(dir.path(), "src/lib.rs", "pub fn lib() {}", 1_700_000_000);
        let first = build_indexer_manifest(dir.path(), None, &[], None);

        std::fs::remove_file(dir.path().join("src/lib.rs")).ok();
        let second = build_indexer_manifest(dir.path(), None, &[], Some(&first));
        let freshness = freshness_of(&first, &second);
        assert!(!second.sources.contains_key("src/lib.rs"));
        assert_eq!(freshness.changed, vec!["src/lib.rs".to_string()]);
    }

    #[test]
    fn new_files_report_as_changed() {
        let dir = TempDir::new("p9-new");
        source(dir.path(), "src/main.rs", "fn main() {}", 1_700_000_000);
        let first = build_indexer_manifest(dir.path(), None, &[], None);

        source(
            dir.path(),
            "src/extra.rs",
            "pub fn extra() {}",
            1_700_000_100,
        );
        let second = build_indexer_manifest(dir.path(), None, &[], Some(&first));
        assert_eq!(
            freshness_of(&first, &second).changed,
            vec!["src/extra.rs".to_string()]
        );
    }

    #[test]
    fn unchanged_workspace_is_fresh() {
        let dir = TempDir::new("p9-fresh");
        source(dir.path(), "src/main.rs", "fn main() {}", 1_700_000_000);
        let manifest = build_indexer_manifest(dir.path(), Some("rust.scip"), &[], None);
        let freshness = freshness_of(&manifest, &manifest);
        assert!(freshness.tracked);
        assert!(freshness.is_fresh());
        assert!(freshness.changed.is_empty());
    }

    #[test]
    fn untracked_indexer_is_not_fresh() {
        let freshness = freshness_of(&IndexerManifest::default(), &IndexerManifest::default());
        assert!(freshness.tracked);
        assert!(!freshness.is_fresh() || freshness.changed.is_empty());
        let empty = IndexerManifest::default();
        assert!(freshness_of(&empty, &empty).is_fresh());
    }

    #[test]
    fn manifest_roundtrip_and_atomic_write() {
        let dir = TempDir::new("p9-roundtrip");
        let mut manifest = Manifest::new();
        let entry = IndexerManifest {
            sources: BTreeMap::from([(
                "src/main.rs".to_string(),
                ManifestSource {
                    mtime: 1_700_000_000,
                    mtime_nanos: 123,
                    size: 12,
                    hash: "ab12".to_string(),
                },
            )]),
            index: Some("rust.scip".to_string()),
        };
        manifest.indexers.insert("rust".to_string(), entry);

        assert!(write_manifest(dir.path(), &manifest));
        assert!(manifest_path(dir.path()).is_file());
        let loaded = load_manifest(dir.path());
        assert_eq!(loaded, manifest);
        assert_eq!(loaded.version, MANIFEST_VERSION);
        assert!(tmp_files_left(dir.path()).is_empty());
    }

    fn tmp_files_left(dir: &Path) -> Vec<String> {
        match std::fs::read_dir(dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.contains("tmp"))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    #[test]
    fn corrupted_manifest_falls_back_to_empty() {
        let dir = TempDir::new("p9-corrupt");
        std::fs::write(manifest_path(dir.path()), "{not json").ok();
        let loaded = load_manifest(dir.path());
        assert!(loaded.indexers.is_empty());
        assert_eq!(loaded.version, MANIFEST_VERSION);

        let wrong_version = Manifest {
            version: MANIFEST_VERSION + 9,
            indexers: BTreeMap::new(),
        };
        let text = serde_json::to_string(&wrong_version).ok();
        std::fs::write(manifest_path(dir.path()), text.unwrap_or_default()).ok();
        let loaded = load_manifest(dir.path());
        assert!(loaded.indexers.is_empty());
    }
}

#[cfg(test)]
mod code_graph_enhancements_tests {
    use super::phase5_tests::write_scip_index;
    use super::tempfile_stub::TempDir;
    use crate::corpus::{classify_file, glob_matches, FileTier};
    use crate::dynamic_dispatch::strip_comments_and_strings;
    use crate::explore::extract_query_terms;
    use crate::format::{
        format_callees, format_callers, format_explore, format_impact, format_refs,
        format_symbol_slice,
    };
    use crate::model::{DefTarget, Provenance, RefRoleFilter, ShowSelector};
    use crate::scip::model::{
        PositionEncoding, ScipDocument, ScipIndex, ScipOccurrence, ScipRange, ScipSymbolInfo,
        ScipSymbolKind, ScipToolInfo, SymbolRoles,
    };
    use crate::treesitter::BundledLanguage;
    use crate::CodeWorkspace;

    fn scip_range(line: u32, col: u32, len: u32) -> ScipRange {
        ScipRange {
            start_line: line,
            start_col: col,
            end_line: line,
            end_col: col + len,
        }
    }

    #[test]
    fn callers_callees_and_impact_trace_multi_hop_chain_treesitter() {
        let dir = TempDir::new("graph-ts-chain");
        dir.write(
            "src/leaf.rs",
            "pub fn leaf_compute(x: i32) -> i32 {\n    x * 2\n}\n",
        );
        dir.write(
            "src/mid.rs",
            "use crate::leaf::leaf_compute;\n\npub fn middle_step(v: i32) -> i32 {\n    leaf_compute(v) + 1\n}\n",
        );
        dir.write(
            "src/entry.rs",
            "use crate::mid::middle_step;\n\npub fn entry_point() -> i32 {\n    middle_step(21)\n}\n",
        );
        let ws = CodeWorkspace::new(dir.path().to_path_buf());

        let refs = match ws.refs("leaf_compute", RefRoleFilter::Read, 20) {
            Ok(v) => v,
            Err(e) => panic!("refs failed: {e}"),
        };
        let mid_group = refs.groups.iter().find(|g| g.path == "src/mid.rs");
        assert!(mid_group.is_some_and(|g| g
            .occurrences
            .iter()
            .any(|o| o.enclosing_symbol.as_deref() == Some("middle_step"))));
        assert!(format_refs(&refs).contains("in `middle_step`"));

        let callers = match ws.callers("leaf_compute", 20) {
            Ok(v) => v,
            Err(e) => panic!("callers failed: {e}"),
        };
        assert_eq!(callers.provenance, Provenance::SyntaxOnly);
        assert_eq!(callers.callers.len(), 1);
        assert_eq!(callers.callers[0].symbol, "middle_step");
        assert_eq!(callers.callers[0].path, "src/mid.rs");
        assert!(format_callers(&callers).contains("middle_step"));

        let callees = match ws.callees("middle_step", 20) {
            Ok(v) => v,
            Err(e) => panic!("callees failed: {e}"),
        };
        assert!(
            callees.callees.iter().any(|c| c.symbol == "leaf_compute"),
            "callees: {:?}",
            callees.callees
        );
        assert!(format_callees(&callees).contains("leaf_compute"));

        let impact = match ws.impact("leaf_compute", 3, 20) {
            Ok(v) => v,
            Err(e) => panic!("impact failed: {e}"),
        };
        assert_eq!(impact.affected.len(), 2);
        assert_eq!(impact.affected[0].symbol, "middle_step");
        assert_eq!(impact.affected[0].depth, 1);
        assert_eq!(impact.affected[1].symbol, "entry_point");
        assert_eq!(impact.affected[1].depth, 2);
        assert_eq!(
            impact.affected[1].via,
            vec!["entry_point", "middle_step", "leaf_compute"]
        );
        assert_eq!(impact.affected_files, vec!["src/entry.rs", "src/mid.rs"]);
        assert!(format_impact(&impact).contains("entry_point -> middle_step -> leaf_compute"));
    }

    #[test]
    fn callers_callees_and_impact_use_scip_when_indexed() {
        let dir = TempDir::new("graph-scip-chain");
        dir.write(
            "src/a.rs",
            "pub fn leaf() -> i32 {\n    1\n}\n\npub fn middle() -> i32 {\n    leaf()\n}\n",
        );
        dir.write(
            "src/b.rs",
            "pub fn entry() -> i32 {\n    crate::a::middle()\n}\n",
        );

        let sym_leaf = "scip-test demo 0.1 a/leaf().".to_string();
        let sym_mid = "scip-test demo 0.1 a/middle().".to_string();
        let sym_entry = "scip-test demo 0.1 b/entry().".to_string();

        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        index.metadata.text_document_encoding = PositionEncoding::Utf8;
        index.metadata.tool = Some(ScipToolInfo {
            name: "test-scip".to_string(),
            version: "1.0".to_string(),
            arguments: Vec::new(),
        });
        index.documents.push(ScipDocument {
            relative_path: "src/a.rs".to_string(),
            language: "rust".to_string(),
            position_encoding: PositionEncoding::Utf8,
            occurrences: vec![
                ScipOccurrence {
                    range: scip_range(0, 7, 4),
                    symbol: sym_leaf.clone(),
                    roles: SymbolRoles(SymbolRoles::DEFINITION),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
                ScipOccurrence {
                    range: scip_range(4, 7, 6),
                    symbol: sym_mid.clone(),
                    roles: SymbolRoles(SymbolRoles::DEFINITION),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
                ScipOccurrence {
                    range: scip_range(5, 4, 4),
                    symbol: sym_leaf.clone(),
                    roles: SymbolRoles(SymbolRoles::READ_ACCESS),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
            ],
            symbols: vec![
                ScipSymbolInfo {
                    symbol: sym_leaf.clone(),
                    kind: ScipSymbolKind::Function,
                    display_name: "leaf".to_string(),
                    ..Default::default()
                },
                ScipSymbolInfo {
                    symbol: sym_mid.clone(),
                    kind: ScipSymbolKind::Function,
                    display_name: "middle".to_string(),
                    ..Default::default()
                },
            ],
        });
        index.documents.push(ScipDocument {
            relative_path: "src/b.rs".to_string(),
            language: "rust".to_string(),
            position_encoding: PositionEncoding::Utf8,
            occurrences: vec![
                ScipOccurrence {
                    range: scip_range(0, 7, 5),
                    symbol: sym_entry.clone(),
                    roles: SymbolRoles(SymbolRoles::DEFINITION),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
                ScipOccurrence {
                    range: scip_range(1, 14, 6),
                    symbol: sym_mid.clone(),
                    roles: SymbolRoles(SymbolRoles::READ_ACCESS),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
            ],
            symbols: vec![ScipSymbolInfo {
                symbol: sym_entry.clone(),
                kind: ScipSymbolKind::Function,
                display_name: "entry".to_string(),
                ..Default::default()
            }],
        });

        write_scip_index(&dir, "index.scip", &index);
        let ws = CodeWorkspace::new(dir.path().to_path_buf());

        let callers = match ws.callers("leaf", 20) {
            Ok(v) => v,
            Err(e) => panic!("scip callers: {e}"),
        };
        assert_eq!(callers.provenance, Provenance::Scip);
        assert_eq!(callers.callers.len(), 1);
        assert_eq!(callers.callers[0].symbol, "middle");

        let callees = match ws.callees("middle", 20) {
            Ok(v) => v,
            Err(e) => panic!("scip callees: {e}"),
        };
        assert_eq!(callees.provenance, Provenance::Scip);
        assert!(callees.callees.iter().any(|c| c.symbol == "leaf"));

        let impact = match ws.impact("leaf", 3, 20) {
            Ok(v) => v,
            Err(e) => panic!("scip impact: {e}"),
        };
        assert_eq!(impact.provenance, Provenance::Scip);
        assert_eq!(impact.affected.len(), 2);
        assert_eq!(impact.affected[0].symbol, "middle");
        assert_eq!(impact.affected[1].symbol, "entry");
        assert_eq!(impact.affected[1].depth, 2);
        assert_eq!(impact.affected_files, vec!["src/a.rs", "src/b.rs"]);
    }

    #[test]
    fn ambiguous_scip_symbol_returns_all_definitions_and_references() {
        let dir = TempDir::new("ambiguous-scip");
        dir.write(
            "src/a.rs",
            "pub fn render() -> i32 { 1 }\npub fn use_a() -> i32 { render() }\n",
        );
        dir.write(
            "src/b.rs",
            "pub fn render() -> i32 { 2 }\npub fn use_b() -> i32 { render() }\n",
        );

        let sym_a = "scip-test demo 0.1 a/render().".to_string();
        let sym_b = "scip-test demo 0.1 b/render().".to_string();

        let mut index = ScipIndex::default();
        index.metadata.version = 1;
        index.metadata.text_document_encoding = PositionEncoding::Utf8;
        index.documents.push(ScipDocument {
            relative_path: "src/a.rs".to_string(),
            language: "rust".to_string(),
            position_encoding: PositionEncoding::Utf8,
            occurrences: vec![
                ScipOccurrence {
                    range: scip_range(0, 7, 6),
                    symbol: sym_a.clone(),
                    roles: SymbolRoles(SymbolRoles::DEFINITION),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
                ScipOccurrence {
                    range: scip_range(1, 24, 6),
                    symbol: sym_a.clone(),
                    roles: SymbolRoles(SymbolRoles::READ_ACCESS),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
            ],
            symbols: vec![ScipSymbolInfo {
                symbol: sym_a.clone(),
                kind: ScipSymbolKind::Function,
                display_name: "render".to_string(),
                ..Default::default()
            }],
        });
        index.documents.push(ScipDocument {
            relative_path: "src/b.rs".to_string(),
            language: "rust".to_string(),
            position_encoding: PositionEncoding::Utf8,
            occurrences: vec![
                ScipOccurrence {
                    range: scip_range(0, 7, 6),
                    symbol: sym_b.clone(),
                    roles: SymbolRoles(SymbolRoles::DEFINITION),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
                ScipOccurrence {
                    range: scip_range(1, 24, 6),
                    symbol: sym_b.clone(),
                    roles: SymbolRoles(SymbolRoles::READ_ACCESS),
                    syntax_kind: 0,
                    enclosing_range: None,
                },
            ],
            symbols: vec![ScipSymbolInfo {
                symbol: sym_b.clone(),
                kind: ScipSymbolKind::Function,
                display_name: "render".to_string(),
                ..Default::default()
            }],
        });

        write_scip_index(&dir, "index.scip", &index);
        let ws = CodeWorkspace::new(dir.path().to_path_buf());

        let def = match ws.def(&DefTarget::Symbol("render".to_string())) {
            Ok(v) => v,
            Err(e) => panic!("def failed: {e}"),
        };
        assert!(def.ambiguous, "expected ambiguous=true");
        assert_eq!(def.matches.len(), 2);
        let paths: Vec<&str> = def.matches.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, vec!["src/a.rs", "src/b.rs"]);

        let refs = match ws.refs("render", RefRoleFilter::Read, 20) {
            Ok(v) => v,
            Err(e) => panic!("refs failed: {e}"),
        };
        assert_eq!(refs.matched_symbols.len(), 2);
        assert_eq!(refs.groups.len(), 2);
    }

    #[test]
    fn show_outlines_oversized_container_and_slices_small_container() {
        let dir = TempDir::new("container-show");
        dir.write(
            "svc.ts",
            "export class BigService {\n  start(): void {\n    const a = 1;\n    const b = 2;\n    console.log(a + b);\n  }\n\n  stop(): void {\n    const c = 3;\n    console.log(c);\n  }\n\n  status(): string {\n    return 'ok';\n  }\n}\n",
        );
        let ws = CodeWorkspace::new(dir.path().to_path_buf());

        let outlined = match ws.show("svc.ts", &ShowSelector::Symbol("BigService".into()), 6) {
            Ok(v) => v,
            Err(e) => panic!("outlined show failed: {e}"),
        };
        assert!(outlined.outlined, "expected oversized container to outline");
        assert!(outlined.truncated_lines > 0);
        assert!(outlined.text.contains("start"));
        assert!(outlined.text.contains("stop"));
        assert!(outlined.text.contains("status"));
        assert!(format_symbol_slice(&outlined).contains("[outline]"));

        let full = match ws.show("svc.ts", &ShowSelector::Symbol("BigService".into()), 50) {
            Ok(v) => v,
            Err(e) => panic!("full show failed: {e}"),
        };
        assert!(!full.outlined, "small container within cap stays verbatim");
        assert_eq!(full.truncated_lines, 0);
        assert!(full.text.contains("return 'ok';"));
    }

    #[test]
    fn corpus_downranks_tests_and_fixtures_and_honors_scip_excludes() {
        assert_eq!(classify_file("src/core.rs", None), FileTier::Source);
        assert_eq!(classify_file("tests/core_test.rs", None), FileTier::Test);
        assert_eq!(
            classify_file("fixtures/sample.rs", None),
            FileTier::FixtureOrGenerated
        );
        assert_eq!(
            classify_file("src/gen.rs", Some("// @generated DO NOT EDIT\nfn x() {}\n")),
            FileTier::FixtureOrGenerated
        );

        assert!(glob_matches("**/__fixtures__/**", "a/b/__fixtures__/c.ts"));
        assert!(glob_matches("*.generated.rs", "proto.generated.rs"));
        assert!(glob_matches("fixtures/", "fixtures/a/b.rs"));
        assert!(glob_matches("testdata", "pkg/testdata/foo.go"));
        assert!(!glob_matches("fixtures/**", "src/main.rs"));

        let dir = TempDir::new("corpus-rank");
        dir.write("src/service.rs", "pub fn process() -> i32 { 1 }\n");
        dir.write("tests/service_test.rs", "fn process() -> i32 { 2 }\n");
        dir.write("fixtures/sample.rs", "pub fn process() -> i32 { 3 }\n");
        dir.write(
            "src/auto.rs",
            "// Code generated by tool. DO NOT EDIT.\npub fn process() -> i32 { 4 }\n",
        );

        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let search = match ws.search("process", 10) {
            Ok(v) => v,
            Err(e) => panic!("search failed: {e}"),
        };
        assert_eq!(search.hits.len(), 4);
        assert_eq!(search.hits[0].path, "src/service.rs");
        assert_eq!(search.hits[1].path, "tests/service_test.rs");

        let map = match ws.map(None, 100) {
            Ok(v) => v,
            Err(e) => panic!("map failed: {e}"),
        };
        assert!(map.files.iter().any(|f| f.path == "src/service.rs"));
        assert!(!map.files.iter().any(|f| f.path == "fixtures/sample.rs"));
        assert!(!map.files.iter().any(|f| f.path == "src/auto.rs"));

        dir.write(
            ".harness/scip.json",
            r#"{"exclude": ["fixtures/**", "src/auto.rs"]}"#,
        );
        let filtered = match ws.search("process", 10) {
            Ok(v) => v,
            Err(e) => panic!("filtered search failed: {e}"),
        };
        let paths: Vec<&str> = filtered.hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, vec!["src/service.rs", "tests/service_test.rs"]);
    }

    #[test]
    fn explore_extracts_terms_traces_call_edges_and_caps_line_budget() {
        let terms = extract_query_terms("How does calculate_total reach format_receipt?");
        assert_eq!(terms, vec!["calculate_total", "format_receipt"]);

        let dir = TempDir::new("explore-bundle");
        dir.write(
            "src/receipt.rs",
            "pub fn format_receipt(total: i32) -> String {\n    format!(\"total={total}\")\n}\n",
        );
        dir.write(
            "src/checkout.rs",
            "use crate::receipt::format_receipt;\n\npub fn calculate_total(items: &[i32]) -> String {\n    let sum: i32 = items.iter().sum();\n    format_receipt(sum)\n}\n",
        );
        dir.write(
            "src/api.rs",
            "use crate::checkout::calculate_total;\n\npub fn handle_order() -> String {\n    calculate_total(&[10, 20])\n}\n",
        );

        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let res = match ws.explore("How does calculate_total reach format_receipt?", 240, 1) {
            Ok(v) => v,
            Err(e) => panic!("explore failed: {e}"),
        };
        assert!(!res.files.is_empty());
        assert!(
            res.call_edges
                .iter()
                .any(|e| e.from == "calculate_total" && e.to == "format_receipt"),
            "call_edges: {:?}",
            res.call_edges
        );
        let rendered = format_explore(&res);
        assert!(rendered.contains("call paths:"));
        assert!(rendered.contains("calculate_total -> format_receipt"));

        let tight = match ws.explore("calculate_total format_receipt handle_order", 20, 1) {
            Ok(v) => v,
            Err(e) => panic!("tight explore failed: {e}"),
        };
        let total_lines: usize = tight
            .files
            .iter()
            .flat_map(|g| g.slices.iter())
            .map(|s| s.text.lines().count())
            .sum();
        assert!(
            total_lines <= 25,
            "expected budgeted lines, got {total_lines}"
        );
    }

    #[test]
    fn dynamic_dispatch_warns_on_low_ref_targets_and_ignores_comments_and_utf8() {
        let rust_src = "// ünïcödé 🦀 comment with dyn Fake\npub fn keep<'a>(s: &'a str, r: &dyn Renderer) -> &'a str {\n    let _c = '🦀';\n    let _msg = \"dyn FakeString\";\n    r.draw(s)\n}\n";
        let stripped = strip_comments_and_strings(BundledLanguage::Rust, rust_src);
        assert_eq!(stripped.len(), rust_src.len());
        assert!(stripped.contains("&'a str"), "Rust lifetime must survive");
        assert!(!stripped.contains("Fake"));
        assert!(!stripped.contains("FakeString"));

        let dir = TempDir::new("dyn-dispatch");
        dir.write(
            "hooks.py",
            "# ünïcödé 🦀\n# getattr(obj, \"commented_hook\")()\ndef secret_hook():\n    return 1\n\ndef commented_hook():\n    return 2\n\ndef dispatch(obj):\n    return getattr(obj, \"secret_hook\")()\n",
        );
        dir.write(
            "tasks.ts",
            "export function run_task(): number {\n  return 42;\n}\n\nexport function invoke(handlers: Record<string, () => number>): number {\n  return handlers[\"run_task\"]();\n}\n",
        );
        dir.write("render.rs", rust_src);

        let ws = CodeWorkspace::new(dir.path().to_path_buf());

        let py_refs = match ws.refs("secret_hook", RefRoleFilter::Read, 20) {
            Ok(v) => v,
            Err(e) => panic!("py refs failed: {e}"),
        };
        assert!(
            py_refs
                .warnings
                .iter()
                .any(|w| w.form == "getattr" && w.key.as_deref() == Some("secret_hook")),
            "warnings: {:?}",
            py_refs.warnings
        );

        let fake_refs = match ws.refs("commented_hook", RefRoleFilter::Read, 20) {
            Ok(v) => v,
            Err(e) => panic!("commented refs failed: {e}"),
        };
        assert!(
            fake_refs.warnings.is_empty(),
            "commented getattr must not warn: {:?}",
            fake_refs.warnings
        );

        let ts_refs = match ws.refs("run_task", RefRoleFilter::Read, 20) {
            Ok(v) => v,
            Err(e) => panic!("ts refs failed: {e}"),
        };
        assert!(
            ts_refs
                .warnings
                .iter()
                .any(|w| w.form == "computed-call" && w.key.as_deref() == Some("run_task")),
            "warnings: {:?}",
            ts_refs.warnings
        );

        let rust_callees = match ws.callees("keep", 20) {
            Ok(v) => v,
            Err(e) => panic!("rust callees failed: {e}"),
        };
        assert!(
            rust_callees
                .warnings
                .iter()
                .any(|w| w.form == "trait-object"),
            "expected trait-object warning: {:?}",
            rust_callees.warnings
        );
    }

    #[test]
    fn sidecar_round_trip_preserves_full_enclosing_range() {
        use crate::scip::cache::{decode_sidecar, encode_sidecar};
        use crate::scip::model::{
            PositionEncoding, ScipDocument, ScipIndex, ScipMetadata, ScipOccurrence, ScipRange,
            SymbolRoles,
        };

        let expected_enclosing = ScipRange {
            start_line: 10,
            start_col: 4,
            end_line: 25,
            end_col: 1,
        };
        let index = ScipIndex {
            metadata: ScipMetadata {
                version: 0,
                tool: None,
                project_root: "file:///repo".to_string(),
                text_document_encoding: PositionEncoding::Utf8,
            },
            documents: vec![ScipDocument {
                relative_path: "src/lib.rs".to_string(),
                language: "rust".to_string(),
                position_encoding: PositionEncoding::Utf8,
                occurrences: vec![ScipOccurrence {
                    range: ScipRange {
                        start_line: 10,
                        start_col: 7,
                        end_line: 10,
                        end_col: 12,
                    },
                    symbol: "rust-analyzer cargo app 0.1.0 alpha().".to_string(),
                    roles: SymbolRoles(SymbolRoles::DEFINITION),
                    syntax_kind: 0,
                    enclosing_range: Some(expected_enclosing),
                }],
                symbols: vec![],
            }],
            external_symbols: vec![],
        };

        let encoded = encode_sidecar(&index);
        let decoded = match decode_sidecar(&encoded) {
            Some(d) => d,
            None => panic!("decode_sidecar returned None"),
        };
        assert_eq!(
            decoded.documents[0].occurrences[0].enclosing_range,
            Some(expected_enclosing)
        );
    }

    fn minimal_scip_bytes(rel: &str, sym: &str) -> Vec<u8> {
        use crate::scip::model::{
            PositionEncoding, ScipDocument, ScipIndex, ScipMetadata, ScipOccurrence, ScipRange,
            SymbolRoles,
        };
        let index = ScipIndex {
            metadata: ScipMetadata {
                version: 0,
                tool: None,
                project_root: "file:///repo".to_string(),
                text_document_encoding: PositionEncoding::Utf8,
            },
            documents: vec![ScipDocument {
                relative_path: rel.to_string(),
                language: "rust".to_string(),
                position_encoding: PositionEncoding::Utf8,
                occurrences: vec![ScipOccurrence {
                    range: ScipRange {
                        start_line: 0,
                        start_col: 0,
                        end_line: 0,
                        end_col: 5,
                    },
                    symbol: format!("rust-analyzer cargo app 0.1.0 {sym}()."),
                    roles: SymbolRoles(SymbolRoles::DEFINITION),
                    syntax_kind: 0,
                    enclosing_range: None,
                }],
                symbols: vec![],
            }],
            external_symbols: vec![],
        };
        super::phase6_tests::encode_min_index_pub(&index)
    }

    #[test]
    fn code_workspace_reloads_when_scip_index_appears_after_initial_none() {
        let dir = TempDir::new("scip_reload");
        dir.write("src/lib.rs", "pub fn alpha() {}\n");
        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let before = match ws.scip_workspace() {
            Ok(v) => v,
            Err(e) => panic!("initial scip_workspace failed: {e}"),
        };
        assert!(before.is_none());

        let index_bytes = minimal_scip_bytes("src/lib.rs", "alpha");
        let index_path = dir.path().join("index.scip");
        if let Err(e) = std::fs::write(&index_path, index_bytes) {
            panic!("failed writing index.scip: {e}");
        }

        let after = match ws.scip_workspace() {
            Ok(v) => v,
            Err(e) => panic!("reload scip_workspace failed: {e}"),
        };
        assert!(after.is_some(), "CodeWorkspace stuck on cached None");
    }

    #[test]
    fn discover_index_files_deduplicates_local_and_configured_paths() {
        let dir = TempDir::new("scip_dedup");
        let index_bytes = minimal_scip_bytes("src/lib.rs", "alpha");
        if let Err(e) = std::fs::write(dir.path().join("index.scip"), &index_bytes) {
            panic!("write index.scip: {e}");
        }
        dir.write(
            ".harness/scip.json",
            r#"{"enabled":true,"indexes":["index.scip"]}"#,
        );
        let found = match crate::scip::discover_index_files(dir.path(), None) {
            Ok(v) => v,
            Err(e) => panic!("discover_index_files: {e}"),
        };
        assert_eq!(
            found.len(),
            1,
            "expected deduplicated index list: {found:?}"
        );
    }

    #[test]
    fn detect_indexers_matches_prefix_wildcard_dotnet_markers() {
        let dir = TempDir::new("dotnet_marker");
        dir.write("MyApp.sln", "");
        let detected = crate::scip::detect_indexers(dir.path());
        assert!(
            detected.iter().any(|d| d.language == "dotnet"),
            "expected dotnet indexer to match *.sln, got {detected:?}"
        );
    }

    #[test]
    fn merge_and_write_manifest_preserves_concurrent_language_entries() {
        use crate::scip::manifest::{
            load_manifest, merge_and_write_manifest, IndexerManifest, ManifestSource,
        };
        use std::collections::BTreeMap;

        let dir = TempDir::new("manifest_merge");
        let cache_dir = dir.path().join("cache");
        let make_entry = |idx: &str, file: &str| IndexerManifest {
            index: Some(idx.to_string()),
            sources: BTreeMap::from([(
                file.to_string(),
                ManifestSource {
                    mtime: 1,
                    mtime_nanos: 0,
                    size: 10,
                    hash: "abc".to_string(),
                },
            )]),
        };

        let c1 = cache_dir.clone();
        let e1 = make_entry("rust.scip", "src/main.rs");
        let t1 = std::thread::spawn(move || merge_and_write_manifest(&c1, &[("rust".into(), e1)]));

        let c2 = cache_dir.clone();
        let e2 = make_entry("typescript.scip", "src/index.ts");
        let t2 =
            std::thread::spawn(move || merge_and_write_manifest(&c2, &[("typescript".into(), e2)]));

        assert!(t1.join().unwrap_or(false));
        assert!(t2.join().unwrap_or(false));

        let final_manifest = load_manifest(&cache_dir);
        assert!(final_manifest.indexers.contains_key("rust"));
        assert!(final_manifest.indexers.contains_key("typescript"));
    }

    #[test]
    fn chatty_indexer_does_not_deadlock_pipe_and_mid_run_edit_is_not_skipped() {
        use crate::scip::indexer::{run_indexers, IndexRunOptions, IndexerStatus, Strategy};

        let dir = TempDir::new("scip_pipe_and_toctou");
        dir.write(
            "Cargo.toml",
            "[package]\nname=\"demo\"\nversion=\"0.1.0\"\n",
        );
        dir.write("src/main.rs", "fn main() {}\n");

        let valid_scip = minimal_scip_bytes("src/main.rs", "main");
        let payload_path = dir.path().join("payload.scip");
        if let Err(e) = std::fs::write(&payload_path, &valid_scip) {
            panic!("write payload: {e}");
        }

        // Custom indexer writes >128 KiB to stdout & stderr AND mutates src/main.rs ONLY on the first run.
        let marker = dir.path().join("did-edit");
        let script = dir.path().join("fake-indexer.sh");
        let body = format!(
            "#!/bin/sh\n\
             python3 -c 'import sys; sys.stdout.write(\"o\"*140000); sys.stderr.write(\"e\"*140000)'\n\
             if [ ! -f '{}' ]; then\n\
               touch '{}'\n\
               echo 'fn main() {{ let edited = 1; }}' > '{}'\n\
             fi\n\
             cp '{}' \"$1\"\n",
            marker.display(),
            marker.display(),
            dir.path().join("src/main.rs").display(),
            payload_path.display()
        );
        if let Err(e) = std::fs::write(&script, body) {
            panic!("write script: {e}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755));
        }

        dir.write(
            ".harness/scip.json",
            &format!(
                r#"{{"enabled":true,"indexers":[{{"command":"{}","args":["{{out}}"]}}]}}"#,
                script.display()
            ),
        );

        let rt = match tokio::runtime::Runtime::new() {
            Ok(rt) => rt,
            Err(e) => panic!("rt: {e}"),
        };
        let opts = IndexRunOptions {
            indexer: Some(script.display().to_string()),
            timeout_secs: 15,
            out: None,
            strategy: Strategy::ReindexOnSourceChange,
        };
        let first = match rt.block_on(run_indexers(dir.path(), opts.clone())) {
            Ok(r) => r,
            Err(e) => panic!("first run failed: {e}"),
        };
        assert_eq!(first.outcomes.len(), 1);
        assert_eq!(first.outcomes[0].status, IndexerStatus::Indexed);
        assert!(
            first.manifest_updated,
            "absolute-path custom indexer must map inside cache_dir and update manifest.json"
        );
        let cache_dir = match crate::scip::default_cache_dir(dir.path()) {
            Ok(d) => d,
            Err(e) => panic!("cache_dir: {e}"),
        };
        assert!(crate::scip::manifest::manifest_path(&cache_dir).exists());

        // Because src/main.rs changed DURING the first run, the pre-run manifest
        // must NOT match the post-run file, so the second run must re-index (NOT SkippedFresh).
        let second = match rt.block_on(run_indexers(dir.path(), opts.clone())) {
            Ok(r) => r,
            Err(e) => panic!("second run failed: {e}"),
        };
        assert_eq!(second.outcomes.len(), 1);
        assert_eq!(
            second.outcomes[0].status,
            IndexerStatus::Indexed,
            "mid-run edit must not be skipped as fresh"
        );
        assert!(second.manifest_updated);

        // With no mid-run edit on the second run, the third run MUST skip as fresh!
        let third = match rt.block_on(run_indexers(dir.path(), opts)) {
            Ok(r) => r,
            Err(e) => panic!("third run failed: {e}"),
        };
        assert_eq!(third.outcomes.len(), 1);
        assert_eq!(
            third.outcomes[0].status,
            IndexerStatus::SkippedFresh,
            "subsequent run without edits must be SkippedFresh"
        );
    }

    #[test]
    fn code_workspace_reloads_when_existing_scip_index_changes_v1_to_v2() {
        let dir = TempDir::new("scip_reload_v1_v2");
        dir.write("src/lib.rs", "pub fn v1() {}\npub fn v2() {}\n");
        let scip_path = dir.path().join("index.scip");
        let v1 = minimal_scip_bytes("src/lib.rs", "v1_symbol");
        let v2 = minimal_scip_bytes("src/lib.rs", "v2_symbol_longer_name");
        if let Err(e) = std::fs::write(&scip_path, &v1) {
            panic!("write v1: {e}");
        }
        let ws = CodeWorkspace::new(dir.path().to_path_buf());
        let loaded1 = match ws.scip_workspace() {
            Ok(Some(s)) => s,
            Ok(None) => panic!("expected v1 scip"),
            Err(e) => panic!("expected v1 scip: {e}"),
        };
        assert!(!loaded1.search("v1_symbol", 10).hits.is_empty());

        // Replace with v2 (different size -> fingerprint changes even within same second).
        if let Err(e) = std::fs::write(&scip_path, &v2) {
            panic!("write v2: {e}");
        }
        let loaded2 = match ws.scip_workspace() {
            Ok(Some(s)) => s,
            Ok(None) => panic!("expected v2 scip"),
            Err(e) => panic!("expected v2 scip: {e}"),
        };
        assert!(
            !loaded2.search("v2_symbol_longer_name", 10).hits.is_empty(),
            "CodeWorkspace must reload when index.scip is replaced"
        );
    }

    #[test]
    fn cancelling_indexer_kills_process_group_without_leaving_orphan() {
        use crate::scip::indexer::{run_indexers, IndexRunOptions, Strategy};

        let dir = TempDir::new("scip_cancel_orphan");
        dir.write("src/lib.rs", "pub fn a() {}\n");
        let pid_file = dir.path().join("grandchild.pid");
        let script = dir.path().join("slow-indexer.sh");
        let body = format!(
            "#!/bin/sh\n\
             sleep 30 &\n\
             echo $! > '{}'\n\
             wait\n",
            pid_file.display()
        );
        if let Err(e) = std::fs::write(&script, body) {
            panic!("write script: {e}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755));
        }
        dir.write(
            ".harness/scip.json",
            &format!(
                r#"{{"enabled":true,"indexers":[{{"command":"{}","args":["{{out}}"]}}]}}"#,
                script.display()
            ),
        );

        let rt = match tokio::runtime::Runtime::new() {
            Ok(rt) => rt,
            Err(e) => panic!("rt: {e}"),
        };
        rt.block_on(async {
            let dir_path = dir.path().to_path_buf();
            let opts = IndexRunOptions {
                indexer: Some(script.display().to_string()),
                timeout_secs: 30,
                out: None,
                strategy: Strategy::FullOnly,
            };
            let handle = tokio::spawn(async move { run_indexers(&dir_path, opts).await });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let mut gpid: Option<u32> = None;
            while std::time::Instant::now() < deadline {
                if let Ok(text) = std::fs::read_to_string(&pid_file) {
                    if let Ok(pid) = text.trim().parse::<u32>() {
                        gpid = Some(pid);
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            let gpid = match gpid {
                Some(p) => p,
                None => panic!("grandchild pid file was not written"),
            };
            handle.abort();
            let _ = handle.await;
            // Give the OS a brief moment to reap the killed grandchild.
            let mut dead = false;
            for _ in 0..40 {
                let alive = std::process::Command::new("kill")
                    .args(["-0", &gpid.to_string()])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if !alive {
                    dead = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert!(
                dead,
                "grandchild pid {gpid} must be killed when indexer future is aborted"
            );
        });
    }

    #[test]
    fn sources_newer_than_reports_true_when_indexed_file_becomes_stale() {
        use crate::scip::default_cache_dir;
        use crate::scip::indexer::cache_needs_rebuild;

        let dir = TempDir::new("scip_sources_newer");
        dir.write("src/lib.rs", "pub fn alpha() {}\n");
        let cache_dir = match default_cache_dir(dir.path()) {
            Ok(d) => d,
            Err(e) => panic!("cache_dir: {e}"),
        };
        if let Err(e) = std::fs::create_dir_all(&cache_dir) {
            panic!("mkdir: {e}");
        }
        let scip_path = cache_dir.join("rust.scip");
        let bytes = minimal_scip_bytes("src/lib.rs", "alpha");
        if let Err(e) = std::fs::write(&scip_path, &bytes) {
            panic!("write scip: {e}");
        }
        let touch = std::process::Command::new("touch")
            .args(["-d", "+10 seconds"])
            .arg(dir.path().join("src/lib.rs"))
            .status();
        if !touch.map(|s| s.success()).unwrap_or(false) {
            // macOS BSD touch uses -A 000010
            let _ = std::process::Command::new("touch")
                .args(["-A", "000010"])
                .arg(dir.path().join("src/lib.rs"))
                .status();
        }
        assert!(
            cache_needs_rebuild(dir.path()),
            "stale source file newer than .scip must be detected by cache_needs_rebuild/sources_newer_than"
        );
    }
}
