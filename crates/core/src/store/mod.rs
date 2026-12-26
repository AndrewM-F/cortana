use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use rusqlite::types::{Type, ValueRef};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
    params_from_iter,
};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::auth::acl_allows;
use crate::chunking::{CHUNKING_CONTRACT_VERSION, ChunkSpec};
use crate::classification::{self, CandidateClassification};
use crate::code_intelligence::{
    CodeParser, CodeRelation, CodeSymbolFilters, ParseLimits, ParseOutput, RelationKind,
    RelationOrigin, RelationPage, RelationQuery, SymbolSearchHit, TreeSitterParser,
};
use crate::consolidation::{
    self, ConsolidationDecision, ConsolidationOutcome, ConsolidationPolicy, PolicyContext,
};
use crate::memory::{self, MemoryInput, MemoryRecord, MemorySearchResult, MemoryStats};
use crate::model::{Document, StoredChunk};
use crate::observation::{self, ObservationCandidate, ObservationCandidateInput};

mod ann;
mod audit;
mod backup;
mod cache_hits;
mod code_index;
mod doctor;
mod documents;
mod embeddings;
mod gitlab_permissions;
mod locking;
mod memories;
mod memory_candidates;
mod migrations;
mod remote_vectors;
mod search;
mod stats;
mod sync_state;
mod vector_cache;
mod vector_index;

pub use gitlab_permissions::{GitLabMembershipSnapshot, GitLabPermissionRefresh};

pub use self::audit::DEFAULT_AUDIT_MAX_EVENTS;
pub use self::doctor::{
    DoctorGenerationState, DoctorIntegrityState, DoctorStoreCode, DoctorStoreReport,
    probe_database, probe_database_integrity, probe_database_integrity_with_generation,
};
pub use self::locking::{RecoverAfterPanic, lock_recovering};
pub use self::remote_vectors::{
    RemoteVectorPlan, RemoteVectorRecord, RemoteVectorSearch, remote_id, remote_namespace,
};
pub use self::vector_cache::DEFAULT_VECTOR_CACHE_IDLE;

use self::audit::record_audit_in_transaction;
use self::code_index::{
    StoredCodeIndex, backfill_code_index_cache_keys, code_index_current, replace_code_index,
};
pub(crate) use self::documents::PendingChunkFtsDeletes;
use self::documents::backfill_document_links;
use self::locking::{ReadPool, read_pool_size};
pub(crate) use self::memories::{
    delete_memory_fts, index_memory_fts, purge_memory_fts_words, redact_memory_candidates,
    redact_memory_conflicts,
};
use self::migrations::{
    column_exists, ensure_column, ensure_document_content_column, migrate_blob_only_chunks,
    migrate_chunk_vectors, migrate_embedding_blobs, migrate_fts_rowids, migrate_memory_axes,
    migrate_memory_candidates, migrate_memory_dedupe_scope,
};
pub(crate) use self::vector_index::quantize_pending_vectors;
use self::vector_index::{ExactQuery, SqliteVectorIndex, VectorIndex};
#[cfg(test)]
use self::{
    backup::{publish_verified_backup, publish_verified_backup_with_unlink},
    memories::memory_contains_prefix_token,
    migrations::{
        delete_legacy_cache_embedding_if_unchanged, migrate_legacy_cache_embedding_if_unchanged,
    },
};

const DATABASE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Map up to SQLite's default compile-time ceiling (just under 2 GiB). Only
/// the file's current size is mapped, so this reserves address space, not
/// memory. A 256 MiB window covered little more than half of a 16k-document
/// store (424 MB), and the rest of every full scan went through the
/// connection's 2 MB page cache: stepping all 64k chunk rows took 72 ms
/// instead of 52 ms.
const READER_MMAP_PRAGMA: &str = "PRAGMA mmap_size=2147418112";
const READER_STATEMENT_CACHE_CAPACITY: usize = 64;
const WRITER_STATEMENT_CACHE_CAPACITY: usize = 64;
const SYNC_RUNS_PER_SOURCE: usize = 100;
const MAX_CODE_INDEX_SCAN: usize = 10_000;
const MAX_CODE_SYMBOL_SCAN: usize = 100_000;
const MAX_CODE_RELATION_SCAN: usize = 100_000;

const DEVICE_IDENTITY_META_KEY: &str = "device_identity.v1";
const SYNC_SELF_DEVICE_META_KEY: &str = "sync.self_device";
const SYNC_INCARNATION_META_KEY: &str = crate::sync_engine::SYNC_INCARNATION_META;
const SYNC_GENERATION_META_KEY: &str = crate::sync_engine::SYNC_GENERATION_META;
const SYNC_STATE_TABLES: &[&str] = &[
    "sync_journal",
    "sync_watermarks",
    "sync_peer_objects",
    "sync_peer_receipts",
    "sync_conflicts",
    "sync_quarantine",
];
const SYNC_RESTORE_INCONSISTENT_MESSAGE: &str = concat!(
    "refusing to restore a database with partial device identity or sync history but no ",
    "device identity: it cannot be fenced against its peers. No database contents were ",
    "replaced and no recovery copy was created. Keep the snapshot and any current database copies."
);
const SYNC_RESTORE_IDENTITY_MESSAGE: &str = concat!(
    "refusing to restore a snapshot that is not this device's own over this device's sync ",
    "identity: the restore would erase this device's keys or turn it into another device that ",
    "may still be running. Restore a snapshot taken by this device, or restore into an empty ",
    "database path. No database contents were replaced and no recovery copy was created."
);

struct ExistingMemory {
    id: String,
    kind: String,
    content_type: String,
    retention_tier: String,
    scope: String,
    project: String,
    title: String,
    content: String,
    source: String,
    source_id: String,
    status: String,
    acl: Vec<String>,
    confidence: f64,
    importance: f64,
    provenance_json: String,
    valid_until: Option<String>,
    supersedes_id: Option<String>,
}

struct ExistingImportChunk {
    id: String,
    embedding: Vec<f32>,
}

struct ExistingConsolidationJob {
    id: String,
    status: String,
    attempts: i64,
    memory_id: Option<String>,
    updated_at: String,
}

pub(crate) fn bump_corpus_revision(transaction: &rusqlite::Transaction<'_>) -> Result<()> {
    transaction
        .prepare_cached(
            "UPDATE meta SET value=CAST(CAST(value AS INTEGER)+1 AS TEXT)
             WHERE key='corpus_revision'",
        )?
        .execute([])?;
    Ok(())
}

pub(crate) fn bump_memory_revision(transaction: &rusqlite::Transaction<'_>) -> Result<()> {
    transaction
        .prepare_cached(
            "UPDATE meta SET value=CAST(CAST(value AS INTEGER)+1 AS TEXT)
             WHERE key='memory_revision'",
        )?
        .execute([])?;
    Ok(())
}

#[derive(Clone)]
pub struct Store {
    connection: Arc<Mutex<Connection>>,
    /// Read-only connections for request reads (search, document detail,
    /// graph pages, document lists). Under WAL they read in parallel with
    /// each other and with the writer instead of queueing behind sync writes.
    readers: Arc<ReadPool>,
    /// Dedicated connection for readiness and metrics statistics. These
    /// grouped full-corpus queries must not occupy a pooled reader that
    /// document retrievals are waiting for, nor exhaust the HTTP readiness
    /// deadline behind them.
    stats_connection: Arc<Mutex<StatsConnection>>,
    /// Dedicated connection for memory lifecycle counts so they do not queue
    /// behind paged document reads on the reader pool.
    memory_stats_connection: Arc<Mutex<Connection>>,
    /// A dedicated control-plane connection keeps liveness/readiness probes
    /// independent from the reader pool used by document and status
    /// queries. A slow full-corpus read must not make the service look
    /// unavailable when the database itself is still responsive.
    probe_connection: Arc<Mutex<Connection>>,
    memory_max_active: Arc<AtomicUsize>,
    /// Cache hits counted in memory and written in batches; see `cache_hits`.
    cache_hits: Arc<cache_hits::HitLedger>,
    /// Audit rows queued in memory and written in batches; see `audit`.
    audit: Arc<audit::AuditLedger>,
    /// Opt-in in-memory vector scan inputs; see `vector_cache`.
    vector_cache: Arc<vector_cache::VectorCache>,
    vector_index: Arc<dyn VectorIndex>,
    /// A remote index semantic search asks for candidates; see
    /// `remote_vectors`. `None` searches locally.
    remote_vectors: Arc<std::sync::RwLock<Option<Arc<dyn RemoteVectorSearch>>>>,
    code_branch: Option<CodeBranch>,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct StoreStats {
    pub documents: i64,
    pub chunks: i64,
    pub embedding_fingerprint: Option<String>,
    pub embedding_cache_entries: i64,
    pub embedding_cache_hits: i64,
    pub query_cache_entries: i64,
    pub query_cache_hits: i64,
    pub sources: Vec<SourceStats>,
    pub sync_runs: Vec<SourceSyncStats>,
}

impl StoreStats {
    pub fn embedding_generation_id(&self) -> Option<String> {
        self.embedding_fingerprint
            .as_ref()
            .map(|value| hex_digest(value.as_bytes()))
    }
}

const MAX_STATUS_STATS_CACHE_ENTRIES: usize = 32;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum StatsCacheKey {
    Owner,
    Scoped {
        acl: Vec<String>,
        allowed_sync_sources: Vec<(String, String)>,
    },
}

struct CachedStoreStats {
    data_version: i64,
    stats: StoreStats,
}

struct StatsConnection {
    connection: Connection,
    cached_stats: HashMap<StatsCacheKey, CachedStoreStats>,
    cache_order: VecDeque<StatsCacheKey>,
    #[cfg(test)]
    full_stats_computations: usize,
}

impl RecoverAfterPanic for StatsConnection {
    fn recover_after_panic(&mut self, name: &'static str) {
        self.connection.recover_after_panic(name);
        // A panic inside `insert` can leave the map and its eviction order
        // out of step; the cache is only an optimisation, so start over.
        self.cached_stats.clear();
        self.cache_order.clear();
    }
}

impl StatsConnection {
    fn new(connection: Connection) -> Self {
        Self {
            connection,
            cached_stats: HashMap::new(),
            cache_order: VecDeque::new(),
            #[cfg(test)]
            full_stats_computations: 0,
        }
    }

    fn data_version(&self) -> rusqlite::Result<i64> {
        self.connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))
    }

    fn cached(&mut self, key: &StatsCacheKey, data_version: i64) -> Option<StoreStats> {
        let stats = self
            .cached_stats
            .get(key)
            .filter(|cached| cached.data_version == data_version)
            .map(|cached| cached.stats.clone())?;
        self.cache_order.retain(|cached_key| cached_key != key);
        self.cache_order.push_back(key.clone());
        Some(stats)
    }

    fn insert(&mut self, key: StatsCacheKey, data_version: i64, stats: StoreStats) {
        let replacing = self.cached_stats.contains_key(&key);
        self.cache_order.retain(|cached_key| cached_key != &key);
        if !replacing {
            while self.cached_stats.len() >= MAX_STATUS_STATS_CACHE_ENTRIES {
                let Some(evicted_key) = self.cache_order.pop_front() else {
                    break;
                };
                self.cached_stats.remove(&evicted_key);
            }
        }
        self.cache_order.push_back(key.clone());
        self.cached_stats.insert(
            key,
            CachedStoreStats {
                data_version,
                stats,
            },
        );
    }
}

fn scoped_stats_cache_key(
    principal_acl: &[String],
    allowed_sync_sources: &HashSet<(String, String)>,
) -> StatsCacheKey {
    let mut acl = principal_acl.to_vec();
    acl.sort_unstable();
    acl.dedup();
    let mut allowed_sync_sources = allowed_sync_sources.iter().cloned().collect::<Vec<_>>();
    allowed_sync_sources.sort_unstable();
    StatsCacheKey::Scoped {
        acl,
        allowed_sync_sources,
    }
}

fn cached_stats_snapshot(
    stats_connection: &mut StatsConnection,
    key: StatsCacheKey,
    query: impl FnOnce(&Connection) -> Result<StoreStats>,
) -> Result<StoreStats> {
    let current_data_version = stats_connection.data_version()?;
    if let Some(stats) = stats_connection.cached(&key, current_data_version) {
        return Ok(stats);
    }

    #[cfg(test)]
    {
        stats_connection.full_stats_computations += 1;
    }

    // A read transaction is one snapshot. `PRAGMA data_version` opens it, so
    // the version read here is the one the statistics describe; a commit by
    // another connection meanwhile only makes the next call recompute.
    let transaction = stats_connection.connection.transaction()?;
    let data_version: i64 = transaction.query_row("PRAGMA data_version", [], |row| row.get(0))?;
    let stats = query(&transaction)?;
    transaction.commit()?;

    stats_connection.insert(key, data_version, stats.clone());
    Ok(stats)
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct ConsolidationJobReview {
    pub status: String,
    pub decision: String,
    pub classification: String,
    pub policy_version: String,
    pub attempts: i64,
    pub memory_id: Option<String>,
    pub last_error: Option<String>,
    pub updated_at: String,
    pub reason_code: Option<String>,
    pub explanation: Option<String>,
    pub supporting_memory_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct MemoryCandidateReview {
    #[serde(flatten)]
    pub candidate: ObservationCandidate,
    pub consolidation: Option<ConsolidationJobReview>,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct BoundedMemoryCandidates<T> {
    pub candidates: Vec<T>,
    pub truncated: bool,
}

const CANDIDATE_PAGE_RESPONSE_OVERHEAD_BYTES: usize = 64;

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct PublicAclSummary {
    pub project: String,
    pub documents: usize,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct SourceStats {
    pub source: String,
    pub project: String,
    pub documents: i64,
    pub chunks: i64,
    pub latest_updated_at: Option<String>,
}

/// Every document's ACL, read from the covering scope index rather than the
/// document rows, which carry the bodies.
const DOCUMENT_ACLS_QUERY: &str = "SELECT id,acl_json FROM documents";

/// One pass over the covering scope index; ACLs are decided in Rust with
/// [`acl_allows`], once per distinct ACL.
const DOCUMENT_STATS_QUERY: &str = "SELECT source,project,updated_at,rowid,acl_json FROM documents";

/// Whether every chunk has its `chunk_vectors` row. This binary writes both
/// in one transaction and triggers remove rows with their chunks, so the
/// only gap is chunks appended by another writer: they sit above the
/// highest rowid with a vector row. Two rowid lookups.
pub(crate) fn chunk_vectors_aligned(connection: &Connection) -> Result<bool> {
    SqliteVectorIndex.aligned(connection)
}

/// Per-(source, project) document and chunk counts, restricted to documents
/// `principal_acl` may see when it is given, and the number of chunks in the
/// store. An ACL that does not parse as a string array hides its document.
/// Rows are ordered by (project, source) for the owner view and by (source,
/// project) for a scoped view, as before.
///
/// Documents arrive grouped by (project, source) from the scope index, so a
/// row reuses the previous row's group without allocating its key. Chunk
/// counts arrive by document rowid and are matched to the documents, sorted
/// by rowid, in one merge.
fn source_stats(
    connection: &Connection,
    principal_acl: Option<&[String]>,
) -> Result<(Vec<SourceStats>, i64)> {
    let mut groups = Vec::<SourceStats>::new();
    let mut group_index = HashMap::<(String, String), usize>::new();
    let mut acl_decisions = HashMap::<String, bool>::new();
    // (document rowid, group) of every visible document.
    let mut documents = Vec::<(i64, usize)>::new();
    let mut current_group: Option<usize> = None;
    let mut statement = connection.prepare(DOCUMENT_STATS_QUERY)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(principal_acl) = principal_acl {
            let acl_json = row.get_ref(4)?.as_str()?;
            let visible = match acl_decisions.get(acl_json) {
                Some(visible) => *visible,
                None => {
                    let visible = serde_json::from_str::<Vec<String>>(acl_json)
                        .is_ok_and(|acl| acl_allows(&acl, principal_acl));
                    acl_decisions.insert(acl_json.to_owned(), visible);
                    visible
                }
            };
            if !visible {
                continue;
            }
        }
        let source = row.get_ref(0)?.as_str()?;
        let project = row.get_ref(1)?.as_str()?;
        let updated_at = row.get_ref(2)?.as_str()?;
        let index = match current_group {
            Some(index) if groups[index].source == source && groups[index].project == project => {
                index
            }
            _ => {
                let key = (source.to_owned(), project.to_owned());
                let index = *group_index.entry(key).or_insert_with(|| {
                    groups.push(SourceStats {
                        source: source.to_owned(),
                        project: project.to_owned(),
                        documents: 0,
                        chunks: 0,
                        latest_updated_at: None,
                    });
                    groups.len() - 1
                });
                current_group = Some(index);
                index
            }
        };
        let group = &mut groups[index];
        group.documents += 1;
        // The index yields a group's rows by ascending `updated_at`, so
        // nearly every row is a new latest: reuse the buffer.
        match &mut group.latest_updated_at {
            Some(latest) if updated_at > latest.as_str() => {
                latest.clear();
                latest.push_str(updated_at);
            }
            Some(_) => {}
            None => group.latest_updated_at = Some(updated_at.to_owned()),
        }
        documents.push((row.get(3)?, index));
    }
    documents.sort_unstable();
    // Chunks another process inserted without vector rows (an older binary,
    // or a direct SQLite write) are counted through the wide chunk index
    // until the next open fills them in.
    let mut statement = SqliteVectorIndex.document_chunk_counts(connection)?;
    let mut rows = statement.query([])?;
    let mut total_chunks = 0_i64;
    let mut next = 0_usize;
    while let Some(row) = rows.next()? {
        let chunks = row.get::<_, i64>(1)?;
        total_chunks += chunks;
        // Chunks whose document row is unknown have no group.
        let Some(document_rowid) = row.get::<_, Option<i64>>(0)? else {
            continue;
        };
        while documents
            .get(next)
            .is_some_and(|(rowid, _)| *rowid < document_rowid)
        {
            next += 1;
        }
        if let Some(&(rowid, group)) = documents.get(next)
            && rowid == document_rowid
        {
            groups[group].chunks += chunks;
        }
    }
    if principal_acl.is_some() {
        groups.sort_by(|left, right| {
            (&left.source, &left.project).cmp(&(&right.source, &right.project))
        });
    } else {
        groups.sort_by(|left, right| {
            (&left.project, &left.source).cmp(&(&right.project, &right.source))
        });
    }
    Ok((groups, total_chunks))
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct SourceSyncStats {
    pub source: String,
    pub project: String,
    pub status: String,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub documents: Option<i64>,
    pub bytes: Option<i64>,
    pub deleted: Option<i64>,
    pub progress_documents: i64,
    pub progress_bytes: i64,
    pub progress_updated_at: Option<String>,
    pub budget_documents: i64,
    pub budget_bytes: i64,
    pub budget_seconds: i64,
    pub secret_documents_redacted: i64,
    pub secret_documents_skipped: i64,
    /// When a sync first found no documents at all while the index still held
    /// some of this source. They are kept until a sync finds documents again
    /// or the person confirms the source is empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emptied_since: Option<String>,
}

/// What reconciling one completed source snapshot did to the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotOutcome {
    pub deleted: usize,
    /// Documents kept because the snapshot was completely empty.
    pub kept: usize,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct AuditEvent {
    pub timestamp: String,
    pub principal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub action: String,
    pub project: Option<String>,
    pub source: Option<String>,
    pub outcome: String,
    pub result_count: Option<i64>,
    pub latency_ms: i64,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct DocumentSummary {
    pub id: String,
    pub source: String,
    pub source_id: String,
    pub title: String,
    pub uri: Option<String>,
    pub updated_at: String,
    pub project: String,
    pub chunk_count: usize,
    pub content_chars: usize,
    #[serde(skip)]
    pub acl: Vec<String>,
    #[serde(skip)]
    pub content_revision: String,
}

#[derive(Clone, Debug)]
pub struct DocumentGraphLink {
    pub source: DocumentSummary,
    pub target: DocumentSummary,
}

#[derive(Clone, Debug)]
pub struct DocumentGraphMetadata {
    pub document_id: String,
    pub thread_key: Option<String>,
    pub authors: Vec<String>,
    pub entities: Vec<String>,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct DocumentReference {
    pub id: String,
    pub source: String,
    pub source_id: String,
    pub title: String,
    pub uri: Option<String>,
    pub updated_at: String,
    pub project: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct DocumentDetail {
    #[serde(flatten)]
    pub summary: DocumentSummary,
    pub content: String,
    pub metadata: Value,
    pub acl: Vec<String>,
    pub backlinks: Vec<DocumentReference>,
    pub surrounding: Vec<DocumentReference>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct DocumentChunk {
    pub id: String,
    pub ordinal: i64,
    pub content: String,
    pub truncated: bool,
    pub start_byte: Option<i64>,
    pub end_byte: Option<i64>,
    pub strategy: Option<String>,
    pub policy_version: Option<String>,
    pub embedded: bool,
}

#[derive(Debug, Serialize)]
pub struct DocumentChunkPage {
    pub chunks: Vec<DocumentChunk>,
    pub index_generation: Option<String>,
    pub revision: String,
    pub next_after: Option<i64>,
}

#[derive(Debug)]
pub struct DocumentPage {
    pub documents: Vec<DocumentSummary>,
    pub has_more: bool,
}

#[derive(Clone, Debug)]
pub struct DocumentCursor {
    pub updated_at: String,
    pub id: String,
}

#[derive(Clone, Copy, Debug)]
pub enum SyncRunStatus {
    Succeeded,
    Failed,
    Cancelled,
    BudgetExceeded,
}

/// WAL journaling with `synchronous=NORMAL`: commits skip the per-commit
/// fsync and the WAL is synced at checkpoints. A committed transaction
/// survives a process crash; only an OS crash or power loss can drop the most
/// recent commits, and the database is never corrupted. NORMAL is only safe
/// in WAL mode (in rollback-journal mode it can corrupt the database on power
/// loss), so a database that cannot switch to WAL stays on FULL.
fn configure_durability(connection: &Connection) -> Result<()> {
    let journal_mode: String =
        connection.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    if journal_mode.eq_ignore_ascii_case("wal") {
        connection.execute_batch("PRAGMA synchronous=NORMAL")?;
    } else {
        tracing::warn!(
            journal_mode,
            "SQLite could not enable WAL; keeping synchronous=FULL"
        );
        connection.execute_batch("PRAGMA synchronous=FULL")?;
    }
    Ok(())
}

impl SyncRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::BudgetExceeded => "budget_exceeded",
        }
    }
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        reject_database_symlinks(path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(DATABASE_BUSY_TIMEOUT)?;
        // Every write transaction takes the write lock when it begins, where
        // SQLite waits for another process (a running sync, the server) up to
        // the busy timeout. A deferred one that reads first cannot wait at its
        // first write: SQLite fails it at once with "database is locked".
        connection.set_transaction_behavior(TransactionBehavior::Immediate);
        configure_durability(&connection)?;
        connection.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS documents(
               id TEXT PRIMARY KEY, source TEXT NOT NULL, source_id TEXT NOT NULL,
               title TEXT NOT NULL, uri TEXT, content_hash TEXT NOT NULL,
               updated_at TEXT NOT NULL, project TEXT NOT NULL, acl_json TEXT NOT NULL,
               metadata_json TEXT NOT NULL, content TEXT NOT NULL DEFAULT '',
               UNIQUE(source, source_id));
             CREATE TABLE IF NOT EXISTS document_links(
               document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
               target TEXT NOT NULL,
               PRIMARY KEY(document_id,target));
             CREATE TABLE IF NOT EXISTS chunks(
               id TEXT PRIMARY KEY, document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
               ordinal INTEGER NOT NULL, content TEXT NOT NULL, embedding_blob BLOB,
               chunk_key TEXT, strategy TEXT,
               parent_key TEXT, previous_key TEXT, next_key TEXT,
               start_byte INTEGER, end_byte INTEGER, policy_version TEXT);
             CREATE TABLE IF NOT EXISTS code_indexes(
               document_id TEXT PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
               repository_id TEXT, revision TEXT, language TEXT NOT NULL,
               parser_version TEXT NOT NULL, content_hash TEXT NOT NULL,
               status TEXT NOT NULL, output_json TEXT NOT NULL, cache_key TEXT);
             CREATE TABLE IF NOT EXISTS embedding_cache(
               fingerprint TEXT NOT NULL, content_hash TEXT NOT NULL,
               embedding_json TEXT NOT NULL, embedding_blob BLOB, hits INTEGER NOT NULL DEFAULT 0,
               created_at TEXT NOT NULL, last_used_at TEXT NOT NULL,
               PRIMARY KEY(fingerprint,content_hash));
             CREATE TABLE IF NOT EXISTS sync_runs(
               id TEXT PRIMARY KEY, source TEXT NOT NULL, project TEXT NOT NULL,
               status TEXT NOT NULL, started_at TEXT NOT NULL, completed_at TEXT,
               documents INTEGER, bytes INTEGER, deleted INTEGER,
               progress_documents INTEGER NOT NULL DEFAULT 0,
               progress_bytes INTEGER NOT NULL DEFAULT 0,
               progress_updated_at TEXT,
               budget_documents INTEGER NOT NULL, budget_bytes INTEGER NOT NULL,
               budget_seconds INTEGER NOT NULL,
               secret_documents_redacted INTEGER NOT NULL DEFAULT 0,
               secret_documents_skipped INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS emptied_sources(
               source TEXT NOT NULL, project TEXT NOT NULL, since TEXT NOT NULL,
               PRIMARY KEY(source,project)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS query_cache(
               cache_key TEXT PRIMARY KEY, response_json TEXT NOT NULL,
               created_at TEXT NOT NULL, last_used_at TEXT NOT NULL,
               hits INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS audit_events(
               id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL,
               principal TEXT NOT NULL, action TEXT NOT NULL, project TEXT, source TEXT,
               outcome TEXT NOT NULL, result_count INTEGER, latency_ms INTEGER NOT NULL,
               user TEXT);
             CREATE TABLE IF NOT EXISTS gitlab_permission_snapshots(
               acl TEXT PRIMARY KEY, issuer TEXT NOT NULL, attempt TEXT NOT NULL,
               visibility TEXT, expires_at INTEGER);
             CREATE TABLE IF NOT EXISTS gitlab_permission_members(
               acl TEXT NOT NULL REFERENCES gitlab_permission_snapshots(acl) ON DELETE CASCADE,
               user_id INTEGER NOT NULL, expires_at INTEGER, PRIMARY KEY(user_id, acl));
             CREATE TABLE IF NOT EXISTS sync_journal(
               journal_id INTEGER PRIMARY KEY AUTOINCREMENT,
               object_kind TEXT NOT NULL,
               object_id TEXT NOT NULL,
               revision INTEGER NOT NULL,
               origin_device TEXT NOT NULL,
               fingerprint TEXT NOT NULL,
               tombstone INTEGER NOT NULL DEFAULT 0,
               changed_at TEXT NOT NULL,
               UNIQUE(object_kind, object_id, revision));
             CREATE INDEX IF NOT EXISTS idx_sync_journal_object
               ON sync_journal(object_kind, object_id, revision DESC);
             CREATE TABLE IF NOT EXISTS sync_watermarks(
               peer_device TEXT PRIMARY KEY,
               imported_watermark INTEGER NOT NULL DEFAULT 0,
               legacy_imported_watermark INTEGER NOT NULL DEFAULT 0,
               acked_watermark INTEGER NOT NULL DEFAULT 0,
               peer_incarnation TEXT,
               peer_generation INTEGER,
               recovery_high_water INTEGER NOT NULL DEFAULT 0,
               updated_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS sync_conflicts(
               conflict_id INTEGER PRIMARY KEY AUTOINCREMENT,
               object_kind TEXT NOT NULL,
               object_id TEXT NOT NULL,
               local_revision INTEGER NOT NULL,
               remote_revision INTEGER NOT NULL,
               local_origin TEXT NOT NULL,
               remote_origin TEXT NOT NULL,
               resolution TEXT NOT NULL,
               payload_json TEXT NOT NULL,
               remote_tombstone INTEGER NOT NULL DEFAULT 0,
               local_payload_json TEXT,
               remote_peer_device TEXT,
               remote_journal_id INTEGER,
               remote_fingerprint TEXT,
               remote_changed_at TEXT,
               created_at TEXT NOT NULL,
               resolved_at TEXT);
             CREATE TABLE IF NOT EXISTS sync_quarantine(
               quarantine_id INTEGER PRIMARY KEY AUTOINCREMENT,
               peer_device TEXT NOT NULL,
               reason TEXT NOT NULL,
               fence_json TEXT,
               entries_json TEXT NOT NULL,
               up_to_journal_id INTEGER NOT NULL,
               created_at TEXT NOT NULL,
               released_at TEXT);
             CREATE TABLE IF NOT EXISTS sync_peer_receipts(
               peer_device TEXT NOT NULL,
               remote_journal_id INTEGER NOT NULL,
               entry_digest TEXT NOT NULL,
               PRIMARY KEY(peer_device, remote_journal_id));
             CREATE TABLE IF NOT EXISTS sync_peer_objects(
               peer_device TEXT NOT NULL,
               object_kind TEXT NOT NULL,
               object_id TEXT NOT NULL,
               remote_journal_id INTEGER NOT NULL,
               entry_digest TEXT NOT NULL,
               PRIMARY KEY(peer_device, object_kind, object_id));
             CREATE TABLE IF NOT EXISTS memories(
               id TEXT PRIMARY KEY,
               kind TEXT NOT NULL,
               content_type TEXT NOT NULL DEFAULT 'semantic',
               retention_tier TEXT NOT NULL DEFAULT 'durable',
               scope TEXT NOT NULL DEFAULT 'workspace',
               project TEXT NOT NULL,
               title TEXT NOT NULL,
               content TEXT NOT NULL,
               source TEXT NOT NULL,
               source_id TEXT NOT NULL,
               dedupe_key TEXT,
               confidence REAL NOT NULL,
               importance REAL NOT NULL,
               status TEXT NOT NULL,
               acl_json TEXT NOT NULL,
               provenance_json TEXT NOT NULL,
               observed_at TEXT NOT NULL,
               valid_from TEXT NOT NULL,
               valid_until TEXT,
               supersedes_id TEXT,
               created_at TEXT NOT NULL,
               updated_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS memory_candidates(
               id TEXT PRIMARY KEY,
               observation_kind TEXT NOT NULL,
               content_type TEXT NOT NULL,
               retention_tier TEXT NOT NULL,
               scope TEXT NOT NULL,
               created_by TEXT NOT NULL DEFAULT 'legacy-owner',
               project TEXT NOT NULL,
               title TEXT NOT NULL,
               content TEXT NOT NULL,
               source TEXT NOT NULL,
               source_id TEXT NOT NULL,
               dedupe_key TEXT,
               confidence REAL NOT NULL,
               importance REAL NOT NULL,
               sensitivity TEXT NOT NULL,
               status TEXT NOT NULL,
               acl_json TEXT NOT NULL,
               provenance_json TEXT NOT NULL,
               expires_at TEXT NOT NULL,
               rejection_reason TEXT,
               created_at TEXT NOT NULL,
               updated_at TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS memory_consolidation_jobs(
               id TEXT PRIMARY KEY,
               candidate_id TEXT NOT NULL,
               policy_version TEXT NOT NULL,
               classification TEXT NOT NULL,
               decision TEXT NOT NULL,
               status TEXT NOT NULL,
               priority INTEGER NOT NULL,
               attempts INTEGER NOT NULL DEFAULT 0,
               last_error TEXT,
               memory_id TEXT,
               reason_code TEXT,
               explanation TEXT,
               supporting_memory_ids_json TEXT,
               created_at TEXT NOT NULL,
               updated_at TEXT NOT NULL,
               UNIQUE(candidate_id,policy_version));
             CREATE TABLE IF NOT EXISTS memory_consolidation_control(
               singleton INTEGER PRIMARY KEY CHECK(singleton=1),
               paused INTEGER NOT NULL DEFAULT 0 CHECK(paused IN (0,1)),
               updated_at TEXT NOT NULL);
             INSERT OR IGNORE INTO memory_consolidation_control(singleton,paused,updated_at)
               VALUES(1,0,'1970-01-01T00:00:00Z');
             CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
               memory_id UNINDEXED, title, content, tokenize='unicode61');
             CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
               chunk_id UNINDEXED, title, content, tokenize='unicode61');
             -- acl_json makes this index cover the scoped statistics and
             -- the ACL pass of a full vector scan, which otherwise read
             -- whole document rows, bodies included.
             CREATE INDEX IF NOT EXISTS idx_documents_scope_acl
               ON documents(project, source, updated_at, id, acl_json);
             DROP INDEX IF EXISTS idx_documents_scope_updated;
             DROP INDEX IF EXISTS idx_documents_scope;
             CREATE INDEX IF NOT EXISTS idx_documents_browse
               ON documents(updated_at DESC,id DESC);
             CREATE INDEX IF NOT EXISTS idx_document_links_target
               ON document_links(target);
             CREATE INDEX IF NOT EXISTS idx_documents_uri
               ON documents(uri) WHERE uri IS NOT NULL;
             CREATE INDEX IF NOT EXISTS idx_chunks_document_ordinal
               ON chunks(document_id,ordinal);
             CREATE INDEX IF NOT EXISTS idx_sync_runs_source
               ON sync_runs(source,project,started_at DESC);
             DROP INDEX IF EXISTS idx_audit_events_timestamp;
             CREATE INDEX IF NOT EXISTS idx_memories_scope
               ON memories(project,kind,status,updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_memories_status
               ON memories(status,updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_memory_candidates_scope
               ON memory_candidates(project,status,created_at DESC);
             CREATE INDEX IF NOT EXISTS idx_memory_candidates_expiry
               ON memory_candidates(status,expires_at);",
        )?;
        connection.execute(
            "INSERT OR IGNORE INTO meta(key,value) VALUES('corpus_revision','0')",
            [],
        )?;
        connection.execute(
            "INSERT OR IGNORE INTO meta(key,value) VALUES('memory_revision','0')",
            [],
        )?;
        ensure_document_content_column(&connection)?;
        ensure_column(&connection, "audit_events", "user", "TEXT")?;
        ensure_column(&connection, "chunks", "chunk_key", "TEXT")?;
        ensure_column(&connection, "chunks", "strategy", "TEXT")?;
        ensure_column(&connection, "chunks", "parent_key", "TEXT")?;
        ensure_column(&connection, "chunks", "previous_key", "TEXT")?;
        ensure_column(&connection, "chunks", "next_key", "TEXT")?;
        ensure_column(&connection, "chunks", "start_byte", "INTEGER")?;
        ensure_column(&connection, "chunks", "end_byte", "INTEGER")?;
        ensure_column(&connection, "chunks", "policy_version", "TEXT")?;
        ensure_column(
            &connection,
            "sync_runs",
            "progress_documents",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &connection,
            "sync_runs",
            "progress_bytes",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&connection, "sync_runs", "progress_updated_at", "TEXT")?;
        ensure_column(
            &connection,
            "sync_runs",
            "secret_documents_redacted",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &connection,
            "sync_runs",
            "secret_documents_skipped",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        let had_legacy_import_watermark =
            column_exists(&connection, "sync_watermarks", "legacy_imported_watermark")?;
        ensure_column(
            &connection,
            "sync_watermarks",
            "legacy_imported_watermark",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        if !had_legacy_import_watermark {
            connection.execute(
                "UPDATE sync_watermarks SET legacy_imported_watermark=imported_watermark",
                [],
            )?;
        }
        ensure_column(&connection, "sync_watermarks", "peer_incarnation", "TEXT")?;
        ensure_column(&connection, "sync_watermarks", "peer_generation", "INTEGER")?;
        ensure_column(
            &connection,
            "sync_watermarks",
            "recovery_high_water",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &connection,
            "sync_conflicts",
            "remote_tombstone",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&connection, "sync_conflicts", "local_payload_json", "TEXT")?;
        ensure_column(&connection, "sync_conflicts", "remote_peer_device", "TEXT")?;
        ensure_column(
            &connection,
            "sync_conflicts",
            "remote_journal_id",
            "INTEGER",
        )?;
        ensure_column(&connection, "sync_conflicts", "remote_fingerprint", "TEXT")?;
        ensure_column(&connection, "sync_conflicts", "remote_changed_at", "TEXT")?;
        backfill_document_links(&mut connection)?;
        migrate_blob_only_chunks(&mut connection)?;
        migrate_embedding_blobs(&mut connection)?;
        migrate_memory_axes(&mut connection)?;
        migrate_memory_dedupe_scope(&mut connection)?;
        migrate_memory_candidates(&mut connection)?;
        migrate_fts_rowids(&mut connection)?;
        migrate_chunk_vectors(&mut connection)?;
        sync_state::recount_tenant_documents(&connection)?;
        backfill_code_index_cache_keys(&mut connection)?;
        ensure_column(
            &connection,
            "memory_consolidation_jobs",
            "reason_code",
            "TEXT",
        )?;
        ensure_column(
            &connection,
            "memory_consolidation_jobs",
            "explanation",
            "TEXT",
        )?;
        ensure_column(
            &connection,
            "memory_consolidation_jobs",
            "supporting_memory_ids_json",
            "TEXT",
        )?;
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_memories_scope
               ON memories(project,kind,status,updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_memories_status
               ON memories(status,updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_memories_axes
               ON memories(project,content_type,retention_tier,scope,status,updated_at DESC);
             CREATE UNIQUE INDEX IF NOT EXISTS idx_memories_project_dedupe
               ON memories(project,dedupe_key) WHERE dedupe_key IS NOT NULL;
             CREATE INDEX IF NOT EXISTS idx_documents_source_id ON documents(source_id);
             CREATE INDEX IF NOT EXISTS idx_documents_project_browse
               ON documents(project,updated_at DESC,id DESC);
             CREATE INDEX IF NOT EXISTS idx_memory_candidates_creator_recent
               ON memory_candidates(created_by,created_at);
             CREATE INDEX IF NOT EXISTS idx_embedding_cache_last_used
               ON embedding_cache(last_used_at,created_at);
             CREATE INDEX IF NOT EXISTS idx_query_cache_last_used
               ON query_cache(last_used_at);",
        )?;
        secure_database_files(path)?;
        let readers = (0..read_pool_size())
            .map(|_| {
                let reader = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                reader.busy_timeout(DATABASE_BUSY_TIMEOUT)?;
                // Memory-map reads so pooled readers share the OS page cache
                // instead of each copying pages into its own 2 MB cache: a
                // full vector scan of 5k chunks drops from 9.4 to 4.8 ms. The
                // mapping is read-only and pages still in the WAL are read
                // normally.
                reader.execute_batch(READER_MMAP_PRAGMA)?;
                // Request reads cache a few dozen distinct statements
                // (search, browse, graph, detail, memory, scope variants);
                // rusqlite's default of 16 evicts and recompiles them in
                // rotation once several features are in use.
                reader.set_prepared_statement_cache_capacity(READER_STATEMENT_CACHE_CAPACITY);
                search::register_lexical_scope_function(&reader)?;
                search::register_lower_function(&reader)?;
                Ok(reader)
            })
            .collect::<Result<Vec<_>>>()?;
        // The statistics connections scan whole tables and indexes too; with
        // only a private 2 MB page cache, every recomputation after a write
        // read the corpus through it.
        let stats_connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        stats_connection.busy_timeout(DATABASE_BUSY_TIMEOUT)?;
        stats_connection.execute_batch(READER_MMAP_PRAGMA)?;
        let memory_stats_connection =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        memory_stats_connection.busy_timeout(DATABASE_BUSY_TIMEOUT)?;
        memory_stats_connection.execute_batch(READER_MMAP_PRAGMA)?;
        let probe_connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        probe_connection.busy_timeout(Duration::from_millis(250))?;
        // Ingest runs a few dozen distinct statements per document; keep
        // them all compiled (rusqlite caches 16 by default).
        connection.set_prepared_statement_cache_capacity(WRITER_STATEMENT_CACHE_CAPACITY);
        let connection = Arc::new(Mutex::new(connection));
        Ok(Self {
            cache_hits: Arc::new(cache_hits::HitLedger::new(Arc::clone(&connection))),
            audit: Arc::new(audit::AuditLedger::new(Arc::clone(&connection))),
            connection,
            readers: Arc::new(ReadPool::new(readers)),
            stats_connection: Arc::new(Mutex::new(StatsConnection::new(stats_connection))),
            memory_stats_connection: Arc::new(Mutex::new(memory_stats_connection)),
            probe_connection: Arc::new(Mutex::new(probe_connection)),
            memory_max_active: Arc::new(AtomicUsize::new(memory::DEFAULT_MEMORY_MAX_ACTIVE)),
            vector_cache: Arc::new(vector_cache::VectorCache::new()),
            vector_index: Arc::new(SqliteVectorIndex),
            remote_vectors: Arc::default(),
            code_branch: None,
        })
    }

    /// Scope code reads to one branch, or to each repository's default branch.
    /// Documents with no recorded default retain their existing visibility.
    pub fn for_code_branch(&self, branch: Option<&str>) -> Self {
        let mut scoped = self.clone();
        scoped.code_branch = Some(branch.map_or(CodeBranch::Default, |name| {
            CodeBranch::Named(name.to_owned())
        }));
        scoped
    }

    /// The writer connection. Every write and every read that must see the
    /// writer's own uncommitted state goes through it.
    pub(crate) fn writer(&self) -> std::sync::MutexGuard<'_, Connection> {
        lock_recovering(&self.connection, "store writer")
    }

    /// A read-only connection from the pool. Each statement reads the latest
    /// committed snapshot; wrap several statements in a deferred transaction
    /// when they must agree with each other.
    pub(crate) fn reader(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.readers.acquire()
    }

    /// Run a cheap control-plane probe without contending with the reader
    /// pool. This verifies that schema metadata is available while
    /// avoiding expensive document/grouped-statistics queries.
    pub fn probe(&self) -> Result<()> {
        let connection = lock_recovering(&self.probe_connection, "store probe");
        let revision: Option<String> = connection
            .query_row(
                "SELECT value FROM meta WHERE key='corpus_revision'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        anyhow::ensure!(revision.is_some(), "database metadata is unavailable");
        Ok(())
    }

    /// Configure the active-memory ceiling on this process-wide store handle.
    /// The setting is shared by all clones used by HTTP, MCP, and CLI paths.
    pub fn configure_memory_limit(&self, max_active: usize) -> Result<()> {
        anyhow::ensure!(
            (1..=1_000_000).contains(&max_active),
            "memory max_active must be between 1 and 1000000"
        );
        self.memory_max_active
            .store(max_active, AtomicOrdering::Release);
        Ok(())
    }

    /// Turn the in-memory vector cache on or off for every clone of this
    /// store, releasing a loaded cache after `idle` without a vector search.
    /// Off (the default) keeps nothing resident beyond SQLite's own caches.
    pub fn configure_vector_cache(&self, enabled: bool, idle: Duration) -> Result<()> {
        anyhow::ensure!(
            !idle.is_zero(),
            "vector cache idle period must be at least one second"
        );
        self.vector_cache.configure(enabled, idle);
        Ok(())
    }

    /// Partition cached snapshots of at least 50,000 vectors into an
    /// approximate nearest-neighbour index, built in the background after
    /// the cache loads. Searches then score only the partitions nearest the
    /// query before the exact rescoring. Needs the vector cache; off by
    /// default.
    pub fn configure_vector_ann(&self, enabled: bool) {
        self.vector_cache.configure_ann(
            if enabled {
                ann::DEFAULT_ANN_MIN_ROWS
            } else {
                0
            },
            false,
        );
    }

    /// [`Store::configure_vector_ann`] with an explicit row threshold (zero
    /// is off), building the index on the loading search's thread. For tests
    /// and benchmarks.
    #[doc(hidden)]
    pub fn configure_vector_ann_synchronous(&self, min_rows: usize) {
        self.vector_cache.configure_ann(min_rows, true);
    }

    /// Bytes the loaded vector cache holds; zero when off or released.
    #[doc(hidden)]
    pub fn vector_cache_resident_bytes(&self) -> usize {
        self.vector_cache.resident_bytes()
    }

    pub fn corpus_revision(&self) -> Result<u64> {
        let connection = self.reader();
        let value: String = connection.query_row(
            "SELECT value FROM meta WHERE key='corpus_revision'",
            [],
            |row| row.get(0),
        )?;
        value.parse().context("invalid corpus revision")
    }

    pub fn memory_revision(&self) -> Result<u64> {
        let connection = self.reader();
        let value: String = connection.query_row(
            "SELECT value FROM meta WHERE key='memory_revision'",
            [],
            |row| row.get(0),
        )?;
        value.parse().context("invalid memory revision")
    }

    pub fn cached_query(&self, cache_key: &str, ttl_seconds: u64) -> Result<Option<String>> {
        if ttl_seconds == 0 {
            return Ok(None);
        }
        // Hits read from the pool and are counted in memory; only an expired
        // or unreadable row takes the writer, to delete it.
        let value: Option<(String, String)> = self
            .reader()
            .query_row(
                "SELECT response_json,created_at FROM query_cache WHERE cache_key=?1",
                [cache_key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((response, created_at)) = value else {
            return Ok(None);
        };
        let fresh = DateTime::parse_from_rfc3339(&created_at).is_ok_and(|created_at| {
            // An age below zero means the clock was set back since: how old
            // the answer really is cannot be told.
            let age = (Utc::now() - created_at.with_timezone(&Utc)).num_seconds();
            u64::try_from(age).is_ok_and(|age| age <= ttl_seconds)
        });
        if !fresh {
            // Delete only the row read here: another request may have cached
            // a fresh answer under this key since.
            self.cache_hits.forget_query(cache_key);
            let connection = self.writer();
            optional_write(&connection, || {
                connection.execute(
                    "DELETE FROM query_cache WHERE cache_key=?1 AND created_at=?2",
                    params![cache_key, created_at],
                )
            })?;
            return Ok(None);
        }
        self.cache_hits.record_query(cache_key);
        Ok(Some(response))
    }

    /// Remove one answer-cache row after the caller detects that its payload
    /// no longer matches the current response contract. Cache cleanup is
    /// best-effort, just like hit counters, so a busy writer must not turn a
    /// valid retrieval into an error.
    pub fn invalidate_cached_query(&self, cache_key: &str) -> Result<()> {
        self.cache_hits.forget_query(cache_key);
        let connection = self.writer();
        optional_write(&connection, || {
            connection.execute("DELETE FROM query_cache WHERE cache_key=?1", [cache_key])
        })?;
        Ok(())
    }

    pub fn cache_query(&self, cache_key: &str, response: &str, max_entries: usize) -> Result<()> {
        if max_entries == 0 {
            return Ok(());
        }
        let now = Utc::now().to_rfc3339();
        let connection = self.writer();
        connection.execute(
            "INSERT INTO query_cache(cache_key,response_json,created_at,last_used_at,hits)
             VALUES(?1,?2,?3,?3,0)
             ON CONFLICT(cache_key) DO UPDATE SET
               response_json=excluded.response_json,created_at=excluded.created_at,
               last_used_at=excluded.last_used_at",
            params![cache_key, response, now],
        )?;
        // Recent hits decide which rows the LRU bound keeps.
        let _ = self.cache_hits.flush_with(&connection);
        connection.execute(
            "DELETE FROM query_cache WHERE cache_key IN (
               SELECT cache_key FROM query_cache
               ORDER BY last_used_at DESC
               LIMIT -1 OFFSET ?1
             )",
            [i64::try_from(max_entries).unwrap_or(i64::MAX)],
        )?;
        Ok(())
    }

    /// Read one bounded metadata value from the key-value meta table.
    pub fn meta_get(&self, key: &str) -> Result<Option<String>> {
        let connection = self.reader();
        let mut statement = connection.prepare_cached("SELECT value FROM meta WHERE key = ?1")?;
        let mut rows = statement.query([key])?;
        match rows.next()? {
            Some(row) => Ok(Some(row.get(0)?)),
            None => Ok(None),
        }
    }

    /// Write one bounded metadata value into the key-value meta table,
    /// waiting up to the normal busy timeout for another writer.
    pub fn meta_set(&self, key: &str, value: &str) -> Result<()> {
        let connection = self.writer();
        connection.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Write several metadata values that only make sense together: either
    /// all of them are stored or none is.
    pub(crate) fn meta_set_all(&self, entries: &[(&str, &str)]) -> Result<()> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        for (key, value) in entries {
            transaction.execute(
                "INSERT INTO meta(key, value) VALUES(?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

#[derive(Clone)]
enum CodeBranch {
    Default,
    Named(String),
}

impl CodeBranch {
    fn name(branch: Option<&Self>) -> Option<&str> {
        match branch {
            Some(Self::Named(name)) => Some(name),
            _ => None,
        }
    }

    /// All branch-aware statements alias the documents table as `d`.
    fn filter(branch: Option<&Self>, parameter: usize) -> String {
        let name = "json_extract(d.metadata_json,'$.code.branch')";
        let default = "json_extract(d.metadata_json,'$.code.default_branch')";
        match branch {
            None => format!("?{parameter} IS NULL"),
            Some(Self::Default) => format!(
                "?{parameter} IS NULL AND CASE WHEN json_valid(d.metadata_json)
                 THEN ({default} IS NULL OR {name}={default}) ELSE 0 END"
            ),
            Some(Self::Named(_)) => {
                format!("CASE WHEN json_valid(d.metadata_json) THEN {name}=?{parameter} ELSE 0 END")
            }
        }
    }
}

/// `WHERE` terms for optional project (`?1`) and source (`?2`) filters on
/// documents aliased `d`. `(?1 IS NULL OR d.project=?1)` hides the filter
/// from the planner, which then scans instead of using the documents
/// indexes, so each combination gets its own statement. Unused parameters
/// stay bound (`?n IS NULL`) so callers pass both values unconditionally.
fn document_scope_filter(project: Option<&str>, source: Option<&str>) -> &'static str {
    match (project.is_some(), source.is_some()) {
        (true, true) => "d.project=?1 AND d.source=?2",
        (true, false) => "d.project=?1 AND ?2 IS NULL",
        (false, true) => "?1 IS NULL AND d.source=?2",
        (false, false) => "?1 IS NULL AND ?2 IS NULL",
    }
}

pub(crate) fn metadata_reference_strings(value: &Value) -> Vec<String> {
    let mut values = HashSet::new();
    collect_metadata_reference_strings(value, &mut values);
    let mut values = values.into_iter().collect::<Vec<_>>();
    values.sort();
    values
}

fn safe_graph_metadata_value(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn collect_metadata_reference_strings(value: &Value, values: &mut HashSet<String>) {
    if values.len() >= 256 {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                collect_metadata_reference_strings(item, values);
            }
        }
        Value::Object(items) => {
            for (key, item) in items {
                if is_reference_metadata_key(key) {
                    collect_reference_values(item, values);
                } else {
                    collect_metadata_reference_strings(item, values);
                }
            }
        }
        _ => {}
    }
}

fn is_reference_metadata_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "uri"
            | "url"
            | "link"
            | "links"
            | "ref"
            | "refs"
            | "reference"
            | "references"
            | "related"
            | "source_id"
            | "document_id"
            | "parent_uri"
            | "parent_id"
    )
}

fn collect_reference_values(value: &Value, values: &mut HashSet<String>) {
    if values.len() >= 256 {
        return;
    }
    match value {
        Value::String(value) if !value.is_empty() && value.len() <= 4096 => {
            values.insert(value.clone());
        }
        Value::Array(items) => {
            for item in items {
                collect_reference_values(item, values);
            }
        }
        Value::Object(items) => {
            for item in items.values() {
                collect_reference_values(item, values);
            }
        }
        _ => {}
    }
}

fn evict_embedding_if_unchanged(
    connection: &Connection,
    fingerprint: &str,
    content_hash: &str,
    blob: Option<&[u8]>,
    json: &str,
) -> Result<Option<usize>> {
    optional_write(connection, || {
        connection.execute(
            "DELETE FROM embedding_cache WHERE fingerprint=?1 AND content_hash=?2
             AND embedding_blob IS ?3 AND embedding_json=?4",
            params![fingerprint, content_hash, blob, json],
        )
    })
}

fn optional_write<T>(
    connection: &Connection,
    operation: impl FnOnce() -> rusqlite::Result<T>,
) -> Result<Option<T>> {
    connection.busy_timeout(Duration::ZERO)?;
    let result = operation();
    connection.busy_timeout(DATABASE_BUSY_TIMEOUT)?;
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn verify_database(path: &Path) -> Result<()> {
    open_verified_database(path).map(drop)
}

fn open_verified_database(path: &Path) -> Result<Connection> {
    reject_database_symlinks(path)?;
    anyhow::ensure!(
        path.is_file(),
        "database does not exist: {}",
        path.display()
    );
    let metadata = std::fs::metadata(path)?;
    anyhow::ensure!(metadata.len() > 0, "database is empty: {}", path.display());
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // Pin the same SQLite read snapshot for verification and the later copy.
    connection.execute_batch("BEGIN")?;
    let result: String = connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    anyhow::ensure!(result == "ok", "database integrity check failed: {result}");
    // These core tables and columns existed in the earliest Cortana stores.
    // Integrity alone only proves that a file is SQLite, not that restoring it
    // would preserve a usable Cortana index. Later columns remain optional so
    // older snapshots can still be migrated when opened.
    for (table, query) in [
        ("meta", "SELECT key,value FROM meta LIMIT 0"),
        (
            "documents",
            "SELECT id,source,source_id,title,uri,content_hash,updated_at,project,acl_json,metadata_json FROM documents LIMIT 0",
        ),
        (
            "chunks",
            "SELECT id,document_id,ordinal,content FROM chunks LIMIT 0",
        ),
    ] {
        let present: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |row| row.get(0),
        )?;
        anyhow::ensure!(present, "not a Cortana snapshot: missing {table} table");
        connection
            .prepare(query)
            .with_context(|| format!("not a Cortana snapshot: incompatible {table} schema"))?;
    }
    anyhow::ensure!(
        column_exists(&connection, "chunks", "embedding_blob")?
            || column_exists(&connection, "chunks", "embedding_json")?,
        "not a Cortana snapshot: incompatible chunks schema"
    );
    Ok(connection)
}

#[cfg(unix)]
fn secure_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    reject_symlink(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to secure {}", path.display()))
}

#[cfg(not(unix))]
fn secure_file(_path: &Path) -> Result<()> {
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing to use symlinked database path {}", path.display());
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("failed to inspect database path {}", path.display())),
    }
}

fn reject_database_symlinks(database: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = database.as_os_str().to_os_string();
        path.push(suffix);
        reject_symlink(&PathBuf::from(path))?;
    }
    Ok(())
}

fn secure_database_files(database: &Path) -> Result<()> {
    reject_database_symlinks(database)?;
    for suffix in ["", "-wal", "-shm"] {
        let mut path = database.as_os_str().to_os_string();
        path.push(suffix);
        let path = PathBuf::from(path);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => secure_file(&path)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("failed to inspect database sidecar {}", path.display())
                });
            }
        }
    }
    Ok(())
}

/// A stored ACL, or `None` (logged) when it is not a JSON string array.
/// Request reads hide such a document from every principal, as status
/// statistics and the code index do, instead of failing the whole search or
/// page; `StoredDocumentState` reports it stale, so its next sync rewrites
/// it.
pub(crate) fn readable_acl(acl_json: &str, document: &str) -> Option<Vec<String>> {
    match serde_json::from_str::<Vec<String>>(acl_json) {
        Ok(acl) => Some(acl),
        Err(error) => {
            tracing::warn!(document, %error, "skipping a document with an unreadable ACL");
            None
        }
    }
}

fn row_to_chunk(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredChunk> {
    let mut chunk = row_to_chunk_without_embedding(row)?;
    let embedding_blob: Option<Vec<u8>> = row.get(7)?;
    let embedding = embedding_blob.map_or_else(
        || {
            let embedding_json: String = row.get(8)?;
            serde_json::from_str(&embedding_json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(8, Type::Text, Box::new(error))
            })
        },
        |blob| {
            decode_embedding(&blob).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(7, Type::Blob, error.into())
            })
        },
    )?;
    chunk.embedding = embedding;
    Ok(chunk)
}

/// Read a chunk row (same column layout as `row_to_chunk`) without touching
/// columns 7 and 8, the stored vector.
fn row_to_chunk_without_embedding(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredChunk> {
    let acl_json: String = row.get(6)?;
    let acl = serde_json::from_str(&acl_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(6, Type::Text, Box::new(error))
    })?;
    let updated_at: String = row.get(9)?;
    Ok(StoredChunk {
        id: row.get(0)?,
        source: row.get(1)?,
        source_id: row.get(2)?,
        title: row.get(3)?,
        uri: row.get(4)?,
        content: row.get(5)?,
        acl,
        embedding: Vec::new(),
        updated_at: DateTime::parse_from_rfc3339(&updated_at)
            .map(|value| value.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
        strategy: row.get(10)?,
        parent_key: row.get(11)?,
        previous_key: row.get(12)?,
        next_key: row.get(13)?,
        metadata: serde_json::from_str(&row.get::<_, String>(14)?).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(14, Type::Text, Box::new(error))
        })?,
    })
}

fn reconstruct_chunk_rows(rows: &mut rusqlite::Rows<'_>, maximum: usize) -> Result<(String, bool)> {
    let mut content = String::new();
    while let Some(row) = rows.next()? {
        let chunk_bytes = row.get::<_, Vec<u8>>(0)?;
        let original_bytes = usize::try_from(row.get::<_, i64>(1)?).unwrap_or(usize::MAX);
        let chunk = bounded_utf8_bytes(chunk_bytes, maximum.saturating_add(512));
        if append_reconstructed_chunk(&mut content, &chunk, maximum)
            || original_bytes > maximum.saturating_add(512)
        {
            return Ok((content, true));
        }
    }
    Ok((content, false))
}

// Return whether any bytes were omitted, including part of a separator.
fn append_reconstructed_chunk(content: &mut String, chunk: &str, maximum: usize) -> bool {
    let Some(last) = content.chars().next_back() else {
        return append_bounded(content, chunk, maximum);
    };
    // A matching prefix must end with the final character of the previous chunk.
    let window = previous_char_boundary(chunk, content.len().min(512));
    let overlap = chunk[..window]
        .rmatch_indices(last)
        .map(|(start, matched)| start + matched.len())
        .find(|&end| content.ends_with(&chunk[..end]))
        .unwrap_or_default();
    if overlap == 0 && append_bounded(content, "\n\n", maximum) {
        return true;
    }
    append_bounded(content, &chunk[overlap..], maximum)
}

fn append_bounded(content: &mut String, suffix: &str, maximum: usize) -> bool {
    let remaining = maximum.saturating_sub(content.len());
    let end = previous_char_boundary(suffix, remaining);
    if end < suffix.len() {
        content.reserve_exact(end);
    }
    content.push_str(&suffix[..end]);
    end < suffix.len()
}

fn bounded_utf8_bytes(mut content: Vec<u8>, maximum: usize) -> String {
    content.truncate(maximum);
    while std::str::from_utf8(&content).is_err() {
        content.pop();
    }
    String::from_utf8(content).expect("validated UTF-8")
}

fn previous_char_boundary(content: &str, maximum: usize) -> usize {
    let mut end = maximum.min(content.len());
    while end > 0 && !content.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn encode_embedding(embedding: &[f32]) -> Vec<u8> {
    embedding
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn decode_embedding(value: &[u8]) -> Result<Vec<f32>> {
    anyhow::ensure!(
        value.len().is_multiple_of(std::mem::size_of::<f32>()),
        "embedding blob length is not divisible by four"
    );
    Ok(value
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect())
}

/// Symmetric int8 quantization of one embedding for the vector-scan
/// prefilter: each component scaled by 127 / max |component|. Cosine
/// similarity does not depend on the scale, so it is not stored. A vector
/// that cannot be quantized (empty, all zeros, or not finite) is stored as
/// an empty blob, which the scan always rescores exactly.
fn quantize_embedding(embedding: &[f32]) -> Vec<u8> {
    let maximum = embedding
        .iter()
        .fold(0.0_f32, |maximum, value| maximum.max(value.abs()));
    if !maximum.is_finite() || maximum == 0.0 || embedding.iter().any(|value| !value.is_finite()) {
        return Vec::new();
    }
    let scale = 127.0 / maximum;
    embedding
        .iter()
        .map(|value| (value * scale).round().clamp(-127.0, 127.0) as i8 as u8)
        .collect()
}

/// Approximate cosine similarity between `query` and an int8 vector from
/// [`quantize_embedding`] of the same dimension. (An integer dot product
/// with an `i16`-scaled query measured no faster: the scan is bound by
/// stepping rows, not by this arithmetic.)
fn cosine_with_quantized(query: &[f32], query_norm: f32, quantized: &[u8]) -> f32 {
    let (dot, stored_norm) = dot_and_stored_norm(query, quantized, |value| f32::from(value as i8));
    cosine_from_parts(dot, query_norm, stored_norm)
}

/// The dot product of `query` and an int8 vector, summed exactly as
/// [`dot_and_stored_norm`] sums it, so with [`quantized_norm`] it gives
/// [`cosine_with_quantized`]'s score bit for bit.
#[inline]
fn quantized_dot(query: &[f32], stored: &[i8]) -> f32 {
    const LANES: usize = 8;
    let (query_lanes, query_tail) = query.as_chunks::<LANES>();
    let (stored_lanes, stored_tail) = stored.as_chunks::<LANES>();
    let mut dot = [0.0_f32; LANES];
    for (left, right) in query_lanes.iter().zip(stored_lanes) {
        for lane in 0..LANES {
            dot[lane] += left[lane] * f32::from(right[lane]);
        }
    }
    let mut dot_sum =
        ((dot[0] + dot[1]) + (dot[2] + dot[3])) + ((dot[4] + dot[5]) + (dot[6] + dot[7]));
    for (left, right) in query_tail.iter().zip(stored_tail) {
        dot_sum += left * f32::from(*right);
    }
    dot_sum
}

/// The squared norm of an int8 vector as [`dot_and_stored_norm`] sums it;
/// `zeros` is a zero query of the same length.
fn quantized_norm(zeros: &[f32], quantized: &[u8]) -> f32 {
    dot_and_stored_norm(zeros, quantized, |value| f32::from(value as i8)).1
}

fn embedding_is_compatible(embedding: &[f32], expected_dimension: Option<usize>) -> bool {
    !embedding.is_empty()
        && expected_dimension.is_none_or(|dimension| embedding.len() == dimension)
        && embedding.iter().all(|value| value.is_finite())
}

fn embedding_norm(embedding: &[f32]) -> f32 {
    embedding
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt()
}

/// Cosine similarity between `query` (whose norm the caller computed once)
/// and a little-endian `f32` blob, without decoding the blob into a vector.
/// Both this and [`cosine`] accumulate through [`dot_and_stored_norm`], so
/// they return bit-identical scores for the same inputs.
fn cosine_with_encoded(query: &[f32], query_norm: f32, encoded: &[u8]) -> Result<f32> {
    let (values, remainder) = encoded.as_chunks::<4>();
    anyhow::ensure!(
        remainder.is_empty(),
        "embedding blob length is not divisible by four"
    );
    if values.len() != query.len() || query.is_empty() {
        return Ok(0.0);
    }
    let (dot, stored_norm) = dot_and_stored_norm(query, values, f32::from_le_bytes);
    Ok(cosine_from_parts(dot, query_norm, stored_norm))
}

#[cfg(test)]
fn cosine(left: &[f32], right: &[f32]) -> f32 {
    if left.len() != right.len() || left.is_empty() {
        return 0.0;
    }
    let (dot, right_norm) = dot_and_stored_norm(left, right, |value| value);
    cosine_from_parts(dot, embedding_norm(left), right_norm)
}

fn cosine_from_parts(dot: f32, query_norm: f32, stored_norm: f32) -> f32 {
    let stored_norm = stored_norm.sqrt();
    if query_norm == 0.0 || stored_norm == 0.0 {
        0.0
    } else {
        dot / (query_norm * stored_norm)
    }
}

/// The dot product of `query` and `stored`, and the squared norm of
/// `stored`, summed in eight independent lanes. One running sum is a serial
/// dependency chain the compiler may not reorder; eight lanes let it use
/// SIMD, which halves the vector-scan cost of a full-corpus search. The
/// lanes are combined in a fixed order, so results are deterministic.
/// Callers guarantee equal lengths.
#[inline]
fn dot_and_stored_norm<T: Copy>(
    query: &[f32],
    stored: &[T],
    value: impl Fn(T) -> f32,
) -> (f32, f32) {
    const LANES: usize = 8;
    let (query_lanes, query_tail) = query.as_chunks::<LANES>();
    let (stored_lanes, stored_tail) = stored.as_chunks::<LANES>();
    let mut dot = [0.0_f32; LANES];
    let mut norm = [0.0_f32; LANES];
    for (left, right) in query_lanes.iter().zip(stored_lanes) {
        for lane in 0..LANES {
            let right = value(right[lane]);
            dot[lane] += left[lane] * right;
            norm[lane] += right * right;
        }
    }
    let mut dot_sum =
        ((dot[0] + dot[1]) + (dot[2] + dot[3])) + ((dot[4] + dot[5]) + (dot[6] + dot[7]));
    let mut norm_sum =
        ((norm[0] + norm[1]) + (norm[2] + norm[3])) + ((norm[4] + norm[5]) + (norm[6] + norm[7]));
    for (left, right) in query_tail.iter().zip(stored_tail) {
        let right = value(*right);
        dot_sum += left * right;
        norm_sum += right * right;
    }
    (dot_sum, norm_sum)
}

pub(crate) fn stable_id(source: &str, source_id: &str) -> String {
    hex_digest(format!("{source}\0{source_id}").as_bytes())
}

fn hex_digest(value: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(value);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    hex
}

fn document_hash(document: &Document) -> Result<String> {
    // Field order matches the sorted JSON object persisted by earlier versions.
    #[derive(Serialize)]
    struct Payload<'a> {
        acl: &'a [String],
        content: &'a str,
        metadata: &'a Value,
        project: &'a str,
        title: &'a str,
        uri: Option<&'a str>,
    }
    let mut metadata = std::borrow::Cow::Borrowed(&document.metadata);
    // A scan timestamp is provenance, not a change to the searchable payload.
    if metadata
        .get("code")
        .and_then(|code| code.get("observed_at"))
        .is_some()
        && let Some(code) = metadata
            .to_mut()
            .get_mut("code")
            .and_then(Value::as_object_mut)
    {
        code.remove("observed_at");
    }
    let value = serde_json::to_vec(&Payload {
        acl: &document.acl,
        content: &document.content,
        metadata: &metadata,
        project: &document.project,
        title: &document.title,
        uri: document.uri.as_deref(),
    })?;
    Ok(hex_digest(&value))
}

fn cache_embedding_with_connection(
    connection: &Connection,
    fingerprint: &str,
    content: &str,
    embedding: &[f32],
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    connection
        .prepare_cached(
            "INSERT INTO embedding_cache(
               fingerprint,content_hash,embedding_json,embedding_blob,hits,created_at,last_used_at)
             VALUES(?1,?2,'[]',?3,0,?4,?4)
             ON CONFLICT(fingerprint,content_hash) DO UPDATE SET
               embedding_json='[]',embedding_blob=excluded.embedding_blob,
               last_used_at=excluded.last_used_at",
        )?
        .execute(params![
            fingerprint,
            hex_digest(content.as_bytes()),
            encode_embedding(embedding),
            now
        ])?;
    Ok(())
}

fn write_document_and_links(
    transaction: &Transaction<'_>,
    id: &str,
    hash: &str,
    document: &Document,
) -> Result<()> {
    transaction.prepare_cached(
        "INSERT INTO documents(id,source,source_id,title,uri,content_hash,updated_at,project,acl_json,metadata_json,content)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(id) DO UPDATE SET title=excluded.title,uri=excluded.uri,
         content_hash=excluded.content_hash,updated_at=excluded.updated_at,project=excluded.project,
         acl_json=excluded.acl_json,metadata_json=excluded.metadata_json,content=excluded.content",
    )?
    .execute(params![id, document.source, document.source_id, document.title, document.uri, hash,
        document.updated_at.to_rfc3339(), document.project,
        serde_json::to_string(&document.acl)?, document.metadata.to_string(),
        document.content])?;
    transaction
        .prepare_cached("DELETE FROM document_links WHERE document_id=?1")?
        .execute([id])?;
    let mut insert_link = transaction
        .prepare_cached("INSERT OR IGNORE INTO document_links(document_id,target) VALUES(?1,?2)")?;
    for target in metadata_reference_strings(&document.metadata) {
        insert_link.execute(params![id, target])?;
    }
    Ok(())
}

fn same_embedding_bits(left: &[f32], right: &[f32]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.to_bits() == right.to_bits())
}

fn lexical_query_terms(query: &str) -> Vec<String> {
    const STOPWORDS: [&str; 30] = [
        "a", "an", "and", "are", "be", "can", "did", "do", "does", "for", "from", "how", "i", "in",
        "is", "it", "my", "of", "on", "or", "our", "should", "the", "this", "to", "was", "were",
        "what", "when", "with",
    ];
    let raw = query
        .split_whitespace()
        // The index holds no word for bare punctuation ("a - b"); an empty
        // phrase would make every all-terms search match nothing. NUL would
        // end the MATCH expression early.
        .filter(|token| token.chars().any(char::is_alphanumeric))
        .map(|token| {
            token
                .trim_matches(|character: char| {
                    !character.is_alphanumeric()
                        && character != '_'
                        && character != '-'
                        && character != '.'
                })
                .replace('"', "")
                .replace('\0', " ")
                .to_lowercase()
        })
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let meaningful = raw
        .iter()
        .filter(|token| !STOPWORDS.contains(&token.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let selected = if meaningful.is_empty() {
        raw
    } else {
        meaningful
    };
    selected
        .into_iter()
        .map(|token| format!("\"{token}\""))
        .collect()
}

#[cfg(test)]
mod tests;
