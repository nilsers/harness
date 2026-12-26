//! Source manifest for incremental SCIP indexing.
//!
//! Records per-source mtime and content hash for one indexer key in
//! `<cache-dir>/manifest.json`. A workspace walk hashes only files whose
//! mtime, size, or hash changed since the last manifest write, so change
//! detection is O(changed files) instead of hashing every file on every
//! check. The manifest never fails a user query: corruption falls back to
//! treating every source as changed.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::crypto::sha256_hex;
use crate::files::SKIP_DIRS;

static MANIFEST_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static MANIFEST_PROCESS_LOCK: Mutex<()> = Mutex::new(());
const MANIFEST_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const MANIFEST_LOCK_STALE: Duration = Duration::from_secs(30);

/// Manifest format version; bump when the payload layout changes.
pub const MANIFEST_VERSION: u32 = 1;

/// Manifest file name inside the SCIP cache dir.
pub const MANIFEST_FILE: &str = "manifest.json";

/// Upper bound on indexed source files per indexer.
pub const MAX_MANIFEST_SOURCES: usize = 200_000;

/// Per-source tracking record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSource {
    /// Last-write time, whole seconds since the unix epoch.
    pub mtime: u64,
    /// Nanosecond component of the last-write time.
    pub mtime_nanos: u32,
    /// File size in bytes at the recorded mtime.
    pub size: u64,
    /// Lowercase hex SHA-256 of the file contents.
    pub hash: String,
}

/// One indexer's source tracking state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexerManifest {
    /// Workspace-relative path to mtime/hash record, sorted.
    pub sources: BTreeMap<String, ManifestSource>,
    /// Workspace-relative `.scip` output this manifest guards, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<String>,
}

/// Persisted manifest for one workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Format version.
    pub version: u32,
    /// One entry per indexer key (built-in language or custom name).
    pub indexers: BTreeMap<String, IndexerManifest>,
}

impl Manifest {
    /// Empty manifest at the current format version.
    pub fn new() -> Self {
        Self {
            version: MANIFEST_VERSION,
            indexers: BTreeMap::new(),
        }
    }
}

impl Default for Manifest {
    fn default() -> Self {
        Self::new()
    }
}

/// Manifest file path inside the workspace cache dir.
pub fn manifest_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(MANIFEST_FILE)
}

/// Load the manifest; missing or corrupted files yield an empty manifest.
pub fn load_manifest(cache_dir: &Path) -> Manifest {
    let path = manifest_path(cache_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Manifest>(&text) {
            Ok(manifest) if manifest.version == MANIFEST_VERSION => manifest,
            _ => Manifest::new(),
        },
        Err(_) => Manifest::new(),
    }
}

/// Atomically persist the manifest (tmp file + rename). `false` on failure.
pub fn write_manifest(cache_dir: &Path, manifest: &Manifest) -> bool {
    let payload = match serde_json::to_string(manifest) {
        Ok(payload) => payload,
        Err(_) => return false,
    };
    let path = manifest_path(cache_dir);
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let seq = MANIFEST_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{}.json", std::process::id(), seq));
    if std::fs::write(&tmp, payload).is_err() {
        return false;
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

struct ManifestFileLock {
    lock_path: PathBuf,
}

impl ManifestFileLock {
    fn acquire(cache_dir: &Path) -> Option<Self> {
        std::fs::create_dir_all(cache_dir).ok()?;
        let lock_path = manifest_path(cache_dir).with_extension("json.lock");
        let deadline = Instant::now() + MANIFEST_LOCK_TIMEOUT;
        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(_) => return Some(Self { lock_path }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = std::fs::metadata(&lock_path) {
                        if let Ok(modified) = meta.modified() {
                            if modified.elapsed().unwrap_or_default() > MANIFEST_LOCK_STALE {
                                let _ = std::fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    }
                    if Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for ManifestFileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// Reload the latest manifest under a cross-process lock, merge only the
/// updated indexer entries, and persist atomically so concurrent indexers
/// never drop each other's updates.
pub fn merge_and_write_manifest(cache_dir: &Path, updates: &[(String, IndexerManifest)]) -> bool {
    let _in_proc = MANIFEST_PROCESS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(_file_lock) = ManifestFileLock::acquire(cache_dir) else {
        return false;
    };
    let mut latest = load_manifest(cache_dir);
    for (name, entry) in updates {
        latest.indexers.insert(name.clone(), entry.clone());
    }
    write_manifest(cache_dir, &latest)
}

fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

fn should_skip_dir(name: &str, extra_skips: &[String]) -> bool {
    is_hidden(name) || SKIP_DIRS.contains(&name) || extra_skips.iter().any(|skip| skip == name)
}

fn rel_path(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let text = rel.to_string_lossy().replace('\\', "/");
    if text.is_empty() || text.starts_with('/') {
        None
    } else {
        Some(text)
    }
}

fn mtime_parts(mtime: SystemTime) -> (u64, u32) {
    match mtime.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => (duration.as_secs(), duration.subsec_nanos()),
        Err(_) => (0, 0),
    }
}

/// Walk `root`, hash every source file, and refresh records whose mtime,
/// size, or recorded hash changed. Files in hidden directories and in
/// `SKIP_DIRS` (plus `extra_skips`) are ignored; so are symlinks and files
/// missing metadata. Deleted files are dropped from `previous` implicitly:
/// the result contains only files found in this walk.
pub fn build_indexer_manifest(
    root: &Path,
    index: Option<&str>,
    extra_skips: &[String],
    previous: Option<&IndexerManifest>,
) -> IndexerManifest {
    let mut sources: BTreeMap<String, ManifestSource> = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let read = match std::fs::read_dir(&dir) {
            Ok(read) => read,
            Err(_) => continue,
        };
        let mut entries = Vec::new();
        for entry in read.flatten() {
            entries.push(entry);
        }
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if metadata.is_dir() {
                if should_skip_dir(&name, extra_skips) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            if sources.len() >= MAX_MANIFEST_SOURCES {
                continue;
            }
            let (mtime, mtime_nanos) = match metadata.modified() {
                Ok(mtime) => mtime_parts(mtime),
                Err(_) => continue,
            };
            let size = metadata.len();
            let key = match rel_path(root, &path) {
                Some(key) => key,
                None => continue,
            };
            let recorded = previous.and_then(|manifest| manifest.sources.get(&key));
            let unchanged = match recorded {
                Some(record)
                    if record.mtime == mtime
                        && record.mtime_nanos == mtime_nanos
                        && record.size == size =>
                {
                    Some(record.hash.clone())
                }
                _ => None,
            };
            let hash = match unchanged {
                Some(hash) => hash,
                None => match std::fs::read(&path) {
                    Ok(bytes) => sha256_hex(&bytes),
                    Err(_) => continue,
                },
            };
            sources.insert(
                key,
                ManifestSource {
                    mtime,
                    mtime_nanos,
                    size,
                    hash,
                },
            );
        }
    }
    IndexerManifest {
        sources,
        index: index.map(str::to_string),
    }
}

/// One indexer's freshness result against the current workspace sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freshness {
    /// True when a manifest entry exists for the indexer.
    pub tracked: bool,
    /// Added, modified, and deleted workspace-relative paths (sorted).
    pub changed: Vec<String>,
}

impl Freshness {
    /// True when no indexer run is needed: every recorded source still
    /// matches its content and no new source appeared.
    pub fn is_fresh(&self) -> bool {
        self.tracked && self.changed.is_empty()
    }
}

/// Compare a recorded indexer manifest against a freshly built one.
/// Unreadable current files count as changed so the indexer still runs.
pub fn freshness_of(recorded: &IndexerManifest, current: &IndexerManifest) -> Freshness {
    let mut changed: Vec<String> = Vec::new();
    for (key, record) in &current.sources {
        match recorded.sources.get(key) {
            Some(previous) if previous == record => {}
            Some(_) | None => changed.push(key.clone()),
        }
    }
    for key in recorded.sources.keys() {
        if !current.sources.contains_key(key) {
            changed.push(key.clone());
        }
    }
    changed.sort();
    changed.dedup();
    Freshness {
        tracked: true,
        changed,
    }
}
