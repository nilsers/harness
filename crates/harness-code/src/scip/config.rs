//! `.harness/scip.json` configuration and multi-index file discovery.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::ScipWorkspace;

/// Configuration file `.harness/scip.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipConfig {
    /// Master switch for SCIP code intelligence; defaults to `true`.
    pub enabled: bool,
    /// Opt in to running indexers automatically (Phase 6).
    pub auto_index: bool,
    /// Explicit index files, in priority order.
    pub indexes: Vec<ScipIndexEntry>,
    /// Indexer specifications (Phase 6).
    pub indexers: Vec<ScipIndexerSpec>,
    /// Extra directory names the source manifest walk skips.
    pub skip_dirs: Vec<String>,
    /// Glob patterns excluded from workspace code-intelligence queries.
    pub exclude: Vec<String>,
}

impl<'de> Deserialize<'de> for ScipConfig {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(default = "default_enabled")]
            enabled: bool,
            #[serde(default)]
            auto_index: bool,
            #[serde(default)]
            indexes: Vec<ScipIndexEntry>,
            #[serde(default)]
            indexers: Vec<ScipIndexerSpec>,
            #[serde(default)]
            skip_dirs: Vec<String>,
            #[serde(default)]
            exclude: Vec<String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(Self {
            enabled: raw.enabled,
            auto_index: raw.auto_index,
            indexes: raw.indexes,
            indexers: raw.indexers,
            skip_dirs: raw.skip_dirs,
            exclude: raw.exclude,
        })
    }
}

fn default_enabled() -> bool {
    true
}

impl Default for ScipConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_index: false,
            indexes: Vec::new(),
            indexers: Vec::new(),
            skip_dirs: Vec::new(),
            exclude: Vec::new(),
        }
    }
}

impl Serialize for ScipConfig {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("ScipConfig", 6)?;
        state.serialize_field("enabled", &self.enabled)?;
        state.serialize_field("auto_index", &self.auto_index)?;
        state.serialize_field("indexes", &self.indexes)?;
        state.serialize_field("indexers", &self.indexers)?;
        state.serialize_field("skip_dirs", &self.skip_dirs)?;
        state.serialize_field("exclude", &self.exclude)?;
        state.end()
    }
}

/// One configured index: a plain path or `{ path, root_prefix }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScipIndexEntry {
    Path(String),
    WithRootPrefix { path: String, root_prefix: String },
}

/// One configured indexer invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScipIndexerSpec {
    /// Command name, e.g. `ts SCIP index` or an absolute binary path.
    pub command: String,
    /// Argument template; `{workdir}` and `{out}` expand.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory relative to the workspace root.
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum EntryRaw {
    Plain(String),
    Object { path: String, root_prefix: String },
}

impl<'de> Deserialize<'de> for ScipIndexEntry {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        match EntryRaw::deserialize(deserializer)? {
            EntryRaw::Plain(path) => Ok(Self::Path(path)),
            EntryRaw::Object { path, root_prefix } => {
                Ok(Self::WithRootPrefix { path, root_prefix })
            }
        }
    }
}

impl Serialize for ScipIndexEntry {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Path(path) => serializer.serialize_str(path),
            Self::WithRootPrefix { path, root_prefix } => {
                use serde::ser::SerializeStruct;
                let mut state = serializer.serialize_struct("ScipIndexEntry", 2)?;
                state.serialize_field("path", path)?;
                state.serialize_field("root_prefix", root_prefix)?;
                state.end()
            }
        }
    }
}

/// A discovered index file with optional metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredScipIndex {
    /// Absolute path to the `.scip` file.
    pub path: PathBuf,
    /// Strips this prefix from document `relative_path` values.
    pub root_prefix: Option<String>,
}

impl ScipConfig {
    /// Load `.harness/scip.json`; missing file yields defaults.
    pub fn load(workdir: &Path) -> Result<Self> {
        let path = workdir.join(".harness").join("scip.json");
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err.into()),
        }
    }
}

fn first_16_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).take(16).collect()
}

/// Cache directory `~/.harness/cache/scip/<workdir-hash-16>/`.
pub fn default_cache_dir(workdir: &Path) -> Result<PathBuf> {
    let canonical = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let hash = crate::crypto::sha256_hex(canonical.to_string_lossy().as_bytes());
    let home = match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home),
        None => {
            return Err(anyhow::anyhow!(
                "HOME is not set; cannot resolve SCIP cache dir"
            ))
        }
    };
    Ok(home
        .join(".harness")
        .join("cache")
        .join("scip")
        .join(first_16_hex(hash.as_bytes())))
}

fn is_scip_file(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "scip")
}

fn scan_dir_for_scip(dir: &Path, out: &mut Vec<DiscoveredScipIndex>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && is_scip_file(&path) {
            out.push(DiscoveredScipIndex {
                path,
                root_prefix: None,
            });
        }
    }
}

/// Discover available SCIP index files in strict priority order.
///
/// 1. `explicit_override`
/// 2. Configured `indexes` in `.harness/scip.json`
/// 3. Cached `*.scip` files in `default_cache_dir(workdir)`
/// 4. `.harness/scip/*.scip` and `<workdir>/index.scip`
///
/// Stat-only: never reads index file bytes.
pub fn discover_index_files(
    workdir: &Path,
    explicit_override: Option<&Path>,
) -> Result<Vec<DiscoveredScipIndex>> {
    let config = ScipConfig::load(workdir)?;
    if !config.enabled {
        return Ok(Vec::new());
    }

    let mut found: Vec<DiscoveredScipIndex> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();

    let push_unique = |item: DiscoveredScipIndex,
                       found: &mut Vec<DiscoveredScipIndex>,
                       seen: &mut Vec<PathBuf>| {
        let resolved = item
            .path
            .canonicalize()
            .unwrap_or_else(|_| item.path.clone());
        if !seen.contains(&resolved) {
            seen.push(resolved);
            found.push(item);
        }
    };

    if let Some(override_path) = explicit_override {
        if override_path.is_file() {
            push_unique(
                DiscoveredScipIndex {
                    path: override_path.to_path_buf(),
                    root_prefix: None,
                },
                &mut found,
                &mut seen,
            );
        }
    }

    for entry in &config.indexes {
        let (path, root_prefix) = match entry {
            ScipIndexEntry::Path(path) => (workdir.join(path), None),
            ScipIndexEntry::WithRootPrefix { path, root_prefix } => {
                (workdir.join(path), Some(root_prefix.clone()))
            }
        };
        if path.is_file() {
            push_unique(
                DiscoveredScipIndex { path, root_prefix },
                &mut found,
                &mut seen,
            );
        }
    }

    if let Ok(cache_dir) = default_cache_dir(workdir) {
        let mut cached: Vec<DiscoveredScipIndex> = Vec::new();
        scan_dir_for_scip(&cache_dir, &mut cached);
        cached.sort_by(|a, b| a.path.cmp(&b.path));
        for item in cached {
            push_unique(item, &mut found, &mut seen);
        }
    }

    for name in [".harness/scip", "."] {
        let dir = workdir.join(name);
        let mut local: Vec<DiscoveredScipIndex> = Vec::new();
        scan_dir_for_scip(&dir, &mut local);
        local.sort_by(|a, b| a.path.cmp(&b.path));
        for item in local {
            if name == "." && item.path.file_name().is_some_and(|f| f != "index.scip") {
                continue;
            }
            push_unique(item, &mut found, &mut seen);
        }
    }

    Ok(found)
}

/// Load the SCIP workspace for `workdir`, or `None` when no index exists.
pub fn load_workspace(
    workdir: &Path,
    explicit_override: Option<&Path>,
) -> Result<Option<ScipWorkspace>> {
    let discovered = discover_index_files(workdir, explicit_override)?;
    if discovered.is_empty() {
        return Ok(None);
    }
    ScipWorkspace::load(workdir, &discovered)
}
