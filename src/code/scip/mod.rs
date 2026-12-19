//! SCIP index decoding and multi-index query engine (pure Rust, no new crates).

pub mod cache;
pub mod config;
pub mod indexer;
pub mod manifest;
pub mod model;
pub mod proto;
mod query_helpers;
mod query_workspace;

pub use cache::{
    load_index_with_cache, load_sidecar, sidecar_path, write_sidecar, SIDECAR_CACHE_MIN_BYTES,
    SIDECAR_EXT, SIDECAR_MAGIC, SIDECAR_VERSION,
};
pub use config::{
    default_cache_dir, discover_index_files, load_workspace, DiscoveredScipIndex, ScipConfig,
    ScipIndexEntry, ScipIndexerSpec,
};
pub use indexer::{
    custom_indexers, detect_indexers, run_indexers, CustomIndexer, DetectedIndexer,
    IndexRunOptions, IndexRunReport, IndexerRunOutcome, IndexerStatus, Strategy,
    DEFAULT_INDEX_TIMEOUT_SECS,
};
pub use manifest::{
    build_indexer_manifest, freshness_of, load_manifest, manifest_path, write_manifest, Freshness,
    IndexerManifest, Manifest, ManifestSource, MANIFEST_FILE, MANIFEST_VERSION,
    MAX_MANIFEST_SOURCES,
};
pub use model::{
    decode_index, PositionEncoding, ScipDocument, ScipIndex, ScipMetadata, ScipOccurrence,
    ScipRange, ScipRelationship, ScipSymbolInfo, ScipSymbolKind, ScipToolInfo, SymbolRoles,
};
pub use query_workspace::{
    IndexerManifestSummary, RoleFilter, ScipLookup, ScipStatusInfo, ScipWorkspace,
};
