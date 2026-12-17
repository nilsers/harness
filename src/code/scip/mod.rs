//! SCIP index decoding and multi-index query engine (pure Rust, no new crates).

pub mod config;
pub mod indexer;
pub mod model;
pub mod proto;
pub mod query;

pub use config::{
    default_cache_dir, discover_index_files, load_workspace, DiscoveredScipIndex, ScipConfig,
    ScipIndexEntry, ScipIndexerSpec,
};
pub use indexer::{
    custom_indexers, detect_indexers, run_indexers, CustomIndexer, DetectedIndexer,
    IndexRunOptions, IndexRunReport, IndexerRunOutcome, DEFAULT_INDEX_TIMEOUT_SECS,
};
pub use model::{
    decode_index, PositionEncoding, ScipDocument, ScipIndex, ScipMetadata, ScipOccurrence,
    ScipRange, ScipRelationship, ScipSymbolInfo, ScipSymbolKind, ScipToolInfo, SymbolRoles,
};
pub use query::{RoleFilter, ScipLookup, ScipStatusInfo, ScipWorkspace};
