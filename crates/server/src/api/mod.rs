use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, Path as AxumPath, Query as AxumQuery, State},
    http::{HeaderValue, Request, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::{DefaultMakeSpan, DefaultOnResponse, TraceLayer};
use tracing::Level;
use uuid::Uuid;

use crate::{
    answer::{AnswerEngine, AnswerRequest, AnswerResponse, QueryRuntimeStatus},
    auth::{
        ADMIN_SCOPE, AuthPolicy, MEMORY_SCOPE, Principal, PrincipalRateLimiter, QUERY_SCOPE,
        STATUS_SCOPE, acl_allows,
    },
    code_intelligence::{
        CodeSymbolFilters, Language, RelationQuery, decode_relation_cursor, encode_relation_cursor,
    },
    config::{Config, WorkspaceConfig},
    context::{self as context_bundle, ContextBundle},
    contracts::API_CONTRACT_VERSION,
    derived::{DerivedMemoryResponse, derive_authorized_memory},
    embed::Embedder,
    knowledge_graph::{
        EdgeKind, EdgeOrigin, GraphContract, GraphEdge, GraphNodeId, NodeKind, RelationshipSupport,
        require_acl_intersection,
    },
    memory::MemoryInput,
    observation::ObservationCandidateInput,
    retrieval,
    source_status::{self, ConfiguredSourceStatus},
    store::{AuditEvent, DocumentCursor, DocumentPage, DocumentSummary, Store, StoreStats},
    supervisor,
};

#[cfg(test)]
use crate::model::Evidence;

const MAX_DOCUMENT_CONTENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_DOCUMENT_SCOPE_LENGTH: usize = 256;
const MAX_DOCUMENT_QUERY_LENGTH: usize = 256;
const MAX_DOCUMENT_ID_LENGTH: usize = 128;
const MAX_VISIBLE_WORKSPACES: usize = 128;
const MAX_GRAPH_LABEL_BYTES: usize = 512;
const MAX_GRAPH_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Backfill bound for per-page document graph links; sized to keep a full
/// list page's link payload well inside MAX_GRAPH_RESPONSE_BYTES.
const DOCUMENT_PAGE_LINK_LIMIT: usize = 200;
const READY_EMBEDDING_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const READY_STORE_STATS_TIMEOUT: Duration = Duration::from_secs(2);

mod local_lane_routes;

mod auth;
mod code;
mod documents;
mod graph;
mod health;
mod mcp_http;
mod memory;
mod search;
mod sync;

use self::{auth::*, code::*, documents::*, graph::*, health::*, memory::*, search::*, sync::*};

pub use local_lane_routes::AddonRuntime;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub embedder: Arc<dyn Embedder>,
    reranker: Option<Arc<dyn crate::rerank::Reranker>>,
    metrics: Arc<RuntimeMetrics>,
    auth: Arc<RwLock<AuthRuntime>>,
    auth_admin: Arc<tokio::sync::Mutex<()>>,
    ingestion: Arc<IngestionStatus>,
    workspaces: Arc<Vec<WorkspaceConfig>>,
    graph_edge_kinds: Arc<BTreeSet<EdgeKind>>,
    answer: AnswerEngine,
    retrieval_tuning: retrieval::RetrievalTuning,
    context_tokens: usize,
    memory_defaults: crate::memory::MemoryDefaults,
    mcp: Option<cortana_mcp::mcp::BrainServer>,
    audit_max_events: usize,
    auth_config_path: Option<std::path::PathBuf>,
    runtime_status_path: Option<std::path::PathBuf>,
    status_stats_cache: Arc<Mutex<HashMap<String, CachedStatusStats>>>,
    /// Present only when this server runs from an installed App Library
    /// add-on root; enables the loopback lane and proposal routes.
    addon: Option<Arc<AddonRuntime>>,
}

#[derive(Clone)]
struct CachedStatusStats {
    captured_at: Instant,
    stats: StoreStats,
}

#[derive(Clone)]
struct AuthRuntime {
    /// Shared, so the per-request snapshot clones a pointer rather than every
    /// credential and principal.
    policy: Arc<AuthPolicy>,
    /// A remote listener must never be left without a bearer policy after a
    /// reload. Loopback-only services can bypass bearer auth only through the
    /// explicit unsafe auth opt-out.
    remote_listener: bool,
    rate_limiter: PrincipalRateLimiter,
}

impl AuthRuntime {
    fn new(policy: AuthPolicy, remote_listener: bool) -> Self {
        let rate_limiter = PrincipalRateLimiter::new(policy.rate_limit_config().clone())
            .expect("AuthPolicy validates the rate-limit config");
        Self {
            policy: Arc::new(policy),
            remote_listener,
            rate_limiter,
        }
    }
}

impl AppState {
    pub fn new(store: Store, embedder: Arc<dyn Embedder>) -> Self {
        let answer = AnswerEngine::new(
            store.clone(),
            embedder.clone(),
            None,
            crate::config::QueryConfig::default(),
        );
        Self {
            store,
            embedder,
            reranker: None,
            metrics: Arc::new(RuntimeMetrics::new()),
            auth: Arc::new(RwLock::new(AuthRuntime::new(AuthPolicy::default(), false))),
            auth_admin: Arc::default(),
            ingestion: Arc::new(IngestionStatus::default()),
            workspaces: Arc::new(Vec::new()),
            graph_edge_kinds: Arc::new(
                crate::config::KnowledgeGraphConfig::default()
                    .enabled_edge_kinds
                    .into_iter()
                    .collect(),
            ),
            answer,
            retrieval_tuning: retrieval::RetrievalTuning::default(),
            context_tokens: crate::config::QueryConfig::default().context_tokens,
            memory_defaults: crate::memory::MemoryDefaults::default(),
            mcp: None,
            audit_max_events: crate::config::AuthConfig::default().audit_max_events,
            auth_config_path: None,
            runtime_status_path: None,
            status_stats_cache: Arc::new(Mutex::new(HashMap::new())),
            addon: None,
        }
    }

    pub fn with_config(mut self, config: &Config, scheduled: bool) -> Self {
        self.runtime_status_path = Some(supervisor::status_path(&config.data_dir));
        self.ingestion = Arc::new(IngestionStatus::from_config(config, scheduled));
        self.workspaces = Arc::new(config.workspaces.clone());
        self.graph_edge_kinds = Arc::new(
            config
                .knowledge_graph
                .enabled_edge_kinds
                .iter()
                .copied()
                .collect(),
        );
        self.memory_defaults = crate::memory::MemoryDefaults {
            confidence: config.memory.default_confidence,
            importance: config.memory.default_importance,
        };
        self.audit_max_events = config.auth.audit_max_events;
        self.retrieval_tuning = config.query.retrieval_tuning();
        self.context_tokens = config.query.context_tokens;
        self
    }

    pub fn with_answer_engine(mut self, answer: AnswerEngine) -> Self {
        self.retrieval_tuning = answer.retrieval_tuning();
        self.answer = answer;
        self
    }

    pub fn with_reranker(mut self, reranker: Option<Arc<dyn crate::rerank::Reranker>>) -> Self {
        self.answer = self.answer.with_reranker(reranker.clone());
        self.reranker = reranker;
        self
    }

    pub fn with_mcp(mut self, mcp: cortana_mcp::mcp::BrainServer) -> Self {
        self.mcp = Some(mcp);
        self
    }

    pub fn with_memory_defaults(mut self, confidence: f32, importance: f32) -> Self {
        self.memory_defaults = crate::memory::MemoryDefaults {
            confidence,
            importance,
        };
        self
    }

    /// Serve the add-on lane from `data_root` (the machine's app data root;
    /// the add-on owns `<data_root>/addons/cortana`).
    pub fn with_addon_root(mut self, data_root: impl Into<std::path::PathBuf>) -> Self {
        self.addon = Some(Arc::new(AddonRuntime::new(data_root)));
        self
    }

    pub fn with_addon_root_option(self, data_root: Option<std::path::PathBuf>) -> Self {
        match data_root {
            Some(root) => self.with_addon_root(root),
            None => self,
        }
    }

    pub fn with_auth_config_path(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.auth_config_path = Some(path.into());
        self
    }

    pub fn auth_policy(&self) -> AuthPolicy {
        self.auth_snapshot().policy.as_ref().clone()
    }

    pub fn with_auth_policy(mut self, auth: AuthPolicy) -> Self {
        self.auth = Arc::new(RwLock::new(AuthRuntime::new(auth, false)));
        self
    }

    pub fn with_auth_policy_for_listener(
        mut self,
        auth: AuthPolicy,
        remote_listener: bool,
    ) -> Self {
        self.auth = Arc::new(RwLock::new(AuthRuntime::new(auth, remote_listener)));
        self
    }

    fn auth_snapshot(&self) -> AuthRuntime {
        self.auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn cache_status_stats(&self, key: String, stats: StoreStats) {
        let mut cache = self
            .status_stats_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A bounded cache keeps a rotating set of scoped principals from
        // becoming an unbounded memory consumer. The oldest entry is not
        // required for correctness; any entry is safe to evict because a
        // cache miss still fails closed when a fresh probe is unavailable.
        if cache.len() >= 32
            && !cache.contains_key(&key)
            && let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, value)| value.captured_at)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest_key);
        }
        cache.insert(
            key,
            CachedStatusStats {
                captured_at: Instant::now(),
                stats,
            },
        );
    }

    fn cached_status_stats(&self, key: &str) -> Option<CachedStatusStats> {
        self.status_stats_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned()
    }

    fn replace_auth_policy(&self, policy: AuthPolicy) -> Result<()> {
        let mut runtime = self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        validate_listener_policy(runtime.remote_listener, &policy)?;
        runtime
            .rate_limiter
            .reconfigure(policy.rate_limit_config().clone())?;
        runtime.policy = Arc::new(policy);
        Ok(())
    }

    fn set_remote_listener(&self, remote_listener: bool) -> Result<()> {
        let mut runtime = self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        anyhow::ensure!(
            !remote_listener
                || (runtime.policy.requires_token()
                    && runtime.policy.allowed_hosts().next().is_some()),
            "remote listeners require a bearer principal and a non-empty auth.allowed_hosts"
        );
        runtime.remote_listener = remote_listener;
        Ok(())
    }
}

fn validate_listener_policy(remote_listener: bool, policy: &AuthPolicy) -> Result<()> {
    anyhow::ensure!(
        !remote_listener || (policy.requires_token() && policy.allowed_hosts().next().is_some()),
        "remote listeners must retain a bearer principal and a non-empty auth.allowed_hosts"
    );
    Ok(())
}

struct RuntimeMetrics {
    started: Instant,
    searches: AtomicU64,
    contexts: AtomicU64,
    answers: AtomicU64,
    errors: AtomicU64,
    retrieval_fallbacks: AtomicU64,
    principals: Mutex<HashMap<String, PrincipalMetrics>>,
}

#[derive(Clone, Copy, Default)]
struct PrincipalMetrics {
    searches: u64,
    contexts: u64,
    answers: u64,
    errors: u64,
    retrieval_fallbacks: u64,
}

impl RuntimeMetrics {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            searches: AtomicU64::new(0),
            contexts: AtomicU64::new(0),
            answers: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            retrieval_fallbacks: AtomicU64::new(0),
            principals: Mutex::new(HashMap::new()),
        }
    }

    fn uptime_seconds(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    fn record(&self, principal: &Principal, metric: PrincipalMetric) {
        match metric {
            PrincipalMetric::Search => self.searches.fetch_add(1, Ordering::Relaxed),
            PrincipalMetric::Context => self.contexts.fetch_add(1, Ordering::Relaxed),
            PrincipalMetric::Answer => self.answers.fetch_add(1, Ordering::Relaxed),
            PrincipalMetric::Error => self.errors.fetch_add(1, Ordering::Relaxed),
            PrincipalMetric::RetrievalFallback => {
                self.retrieval_fallbacks.fetch_add(1, Ordering::Relaxed)
            }
        };
        let mut principals = self
            .principals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let counters = principals.entry(principal.name.clone()).or_default();
        match metric {
            PrincipalMetric::Search => counters.searches = counters.searches.saturating_add(1),
            PrincipalMetric::Context => counters.contexts = counters.contexts.saturating_add(1),
            PrincipalMetric::Answer => counters.answers = counters.answers.saturating_add(1),
            PrincipalMetric::Error => counters.errors = counters.errors.saturating_add(1),
            PrincipalMetric::RetrievalFallback => {
                counters.retrieval_fallbacks = counters.retrieval_fallbacks.saturating_add(1)
            }
        }
    }

    fn counters_for(&self, principal: &Principal, owner: bool) -> PrincipalMetrics {
        if owner {
            return PrincipalMetrics {
                searches: self.searches.load(Ordering::Relaxed),
                contexts: self.contexts.load(Ordering::Relaxed),
                answers: self.answers.load(Ordering::Relaxed),
                errors: self.errors.load(Ordering::Relaxed),
                retrieval_fallbacks: self.retrieval_fallbacks.load(Ordering::Relaxed),
            };
        }
        self.principals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&principal.name)
            .copied()
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
enum PrincipalMetric {
    Search,
    Context,
    Answer,
    Error,
    RetrievalFallback,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchRequest {
    query: String,
    project: Option<String>,
    source: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CodeSymbolRequest {
    query: String,
    project: Option<String>,
    branch: Option<String>,
    source: Option<String>,
    repository_id: Option<String>,
    revision: Option<String>,
    language: Option<String>,
    file: Option<String>,
    qualified_name: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CodeRelationQuery {
    symbol_id: String,
    project: Option<String>,
    branch: Option<String>,
    #[serde(default)]
    query: RelationQuery,
    #[serde(default = "default_relation_depth")]
    depth: usize,
    cursor: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Serialize, schemars::JsonSchema)]
struct CodeSymbolResponse {
    contract_version: &'static str,
    corpus_revision: u64,
    embedding_fingerprint: String,
    correlation_id: String,
    results: Vec<crate::code_intelligence::SymbolSearchHit>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct CodeRelationResponse {
    contract_version: &'static str,
    corpus_revision: u64,
    embedding_fingerprint: String,
    correlation_id: String,
    page: crate::code_intelligence::RelationPage,
}

const fn default_relation_depth() -> usize {
    1
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextRequest {
    query: String,
    project: Option<String>,
    source: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    /// Omitted: the configured `[query].context_tokens`.
    max_tokens: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryRememberRequest {
    kind: String,
    content_type: Option<String>,
    retention_tier: Option<String>,
    scope: Option<String>,
    project: String,
    title: String,
    content: String,
    source: Option<String>,
    source_id: Option<String>,
    dedupe_key: Option<String>,
    confidence: Option<f32>,
    importance: Option<f32>,
    acl: Option<Vec<String>>,
    provenance: Option<serde_json::Value>,
    supersedes_id: Option<String>,
    valid_until: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryRecallRequest {
    query: String,
    project: Option<String>,
    kind: Option<String>,
    content_type: Option<String>,
    retention_tier: Option<String>,
    scope: Option<String>,
    #[serde(default = "default_memory_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryExportParams {
    project: Option<String>,
    kind: Option<String>,
    content_type: Option<String>,
    retention_tier: Option<String>,
    scope: Option<String>,
    #[serde(default = "default_memory_export_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DerivedMemoryParams {
    project: Option<String>,
    #[serde(default = "default_derived_memory_limit")]
    limit: usize,
}

fn default_derived_memory_limit() -> usize {
    64
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryForgetRequest {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryCandidateRequest {
    observation_kind: String,
    content_type: String,
    retention_tier: String,
    scope: String,
    project: String,
    title: String,
    content: String,
    source: String,
    source_id: String,
    dedupe_key: Option<String>,
    confidence: f32,
    importance: f32,
    sensitivity: String,
    acl: Option<Vec<String>>,
    provenance: serde_json::Value,
    expires_at: String,
}

#[derive(Debug, Deserialize)]
struct MemoryCandidateListParams {
    project: Option<String>,
    observation_kind: Option<String>,
    scope: Option<String>,
    #[serde(default = "default_memory_candidate_limit")]
    limit: usize,
    query: Option<String>,
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryConsolidationRequest {
    policy: crate::consolidation::ConsolidationPolicy,
    #[serde(default)]
    explicit_approval: bool,
    #[serde(default)]
    action: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryCandidateEditRequest {
    title: String,
    content: String,
}

fn default_memory_candidate_limit() -> usize {
    100
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct MemoryForgetResponse {
    id: String,
    forgotten: bool,
    /// Present (true) when the memory was already retracted, so this repeat
    /// changed nothing; a forget is idempotent for a caller that can see it.
    #[serde(skip_serializing_if = "is_false")]
    already_forgotten: bool,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct Health {
    status: &'static str,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct Status {
    status: &'static str,
    #[serde(skip_serializing_if = "is_false")]
    stats_stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats_age_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats_warning: Option<&'static str>,
    uptime_seconds: u64,
    searches_total: u64,
    contexts_total: u64,
    answers_total: u64,
    errors_total: u64,
    retrieval_fallbacks_total: u64,
    index_generation: Option<String>,
    query: QueryRuntimeStatus,
    ingestion: IngestionStatus,
    workspaces: Vec<WorkspaceConfig>,
    memory: crate::memory::MemoryStats,
    #[serde(flatten)]
    stats: StoreStats,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentListParams {
    project: Option<String>,
    source: Option<String>,
    query: Option<String>,
    cursor: Option<String>,
    #[serde(default = "default_document_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphParams {
    project: Option<String>,
    source: Option<String>,
    query: Option<String>,
    cursor: Option<String>,
    focus_document_id: Option<String>,
    edge_kind: Option<EdgeKind>,
    origin: Option<EdgeOrigin>,
    min_confidence: Option<f32>,
    #[serde(default = "default_document_limit")]
    limit: usize,
    #[serde(default)]
    include_derived: bool,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct EncodedDocumentCursor {
    updated_at: String,
    id: String,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct EncodedGraphCursor {
    contract_version: String,
    corpus_revision: u64,
    scope_hash: String,
    updated_at: String,
    id: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct DocumentListResponse {
    documents: Vec<DocumentSummary>,
    next_cursor: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct GraphNode {
    contract_version: &'static str,
    id: GraphNodeId,
    kind: NodeKind,
    label: String,
    project: String,
    source: Option<String>,
    canonical_record_id: Option<String>,
    /// Compatibility alias for pre-M10 Desktop clients.
    document_id: Option<String>,
    updated_at: String,
    acl: Vec<String>,
    content_revision: String,
    lifecycle_status: &'static str,
    #[serde(flatten)]
    derived: Option<GraphDerivedMetadata>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct GraphDerivedMetadata {
    representation_contract_version: String,
    derivation_version: String,
    memory_revision: u64,
    supporting_memory_ids: Vec<String>,
    contradicting_memory_ids: Vec<String>,
    citation_authority: bool,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct GraphResponse {
    contract_version: &'static str,
    corpus_revision: u64,
    response_bytes: usize,
    nodes: Vec<GraphNode>,
    edges: Vec<GraphEdge>,
    next_cursor: Option<String>,
    truncated: bool,
    limits: GraphResponseLimits,
    derivation: GraphDerivationStatus,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct GraphResponseLimits {
    page_size: usize,
    max_nodes: usize,
    max_edges: usize,
    max_response_bytes: usize,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct GraphDerivationStatus {
    version: &'static str,
    mode: &'static str,
    semantic_neighbors_enabled: bool,
    enabled_edge_kinds: Vec<EdgeKind>,
    disabled_edge_kinds: Vec<EdgeKind>,
    rebuild_required: bool,
    failures: Vec<String>,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
struct IngestionStatus {
    #[serde(skip)]
    data_dir: std::path::PathBuf,
    mode: &'static str,
    scheduled: bool,
    max_documents_per_source: usize,
    max_bytes_per_source: u64,
    max_duration_seconds: u64,
    request_concurrency: usize,
    validation_max_age_hours: u64,
    sync_freshness_hours: u64,
    validation_state_error: Option<String>,
    configured_sources: Vec<ConfiguredSourceStatus>,
    #[serde(skip)]
    validation_fingerprints: BTreeMap<String, String>,
}

impl Default for IngestionStatus {
    fn default() -> Self {
        Self::from_config(&Config::default(), false)
    }
}

impl IngestionStatus {
    fn from_config(config: &Config, scheduled: bool) -> Self {
        let configured_sources = config
            .sources
            .iter()
            .map(|source| source_status::configured_source_status(config, source))
            .collect();
        let validation_fingerprints = source_status::validation_fingerprints(config);
        Self {
            data_dir: config.data_dir.clone(),
            mode: if scheduled { "scheduled" } else { "manual" },
            scheduled,
            max_documents_per_source: config.ingestion.max_documents_per_source,
            max_bytes_per_source: config.ingestion.max_bytes_per_source,
            max_duration_seconds: config.ingestion.max_duration_seconds,
            request_concurrency: config.ingestion.request_concurrency,
            validation_max_age_hours: config.ingestion.validation_max_age_hours,
            sync_freshness_hours: config.ingestion.sync_freshness_hours,
            validation_state_error: None,
            configured_sources,
            validation_fingerprints,
        }
        .refreshed()
    }

    fn refreshed(&self) -> Self {
        let mut status = self.clone();
        match source_status::refresh_source_validations(
            &mut status.configured_sources,
            &self.data_dir,
            self.validation_max_age_hours,
            &self.validation_fingerprints,
        ) {
            Ok(()) => status.validation_state_error = None,
            Err(message) => {
                tracing::warn!(%message, "failed to load source validation state");
                status.validation_state_error = Some(message);
                for source in &mut status.configured_sources {
                    source.validation = None;
                }
            }
        }
        status
    }

    fn visible_to(mut self, principal: &Principal) -> Self {
        if principal.is_owner() {
            return self;
        }
        let acl = principal.acl_labels();
        self.configured_sources
            .retain(|source| acl_allows(&source.acl, &acl));
        self
    }

    /// Canonical (source, project) keys of the ACL-visible configured sources.
    /// Sync runs are recorded under these keys, so the scoped stats query can
    /// keep surfacing failed/running/budget-exceeded health for an authorized
    /// source that has not indexed any documents yet.
    fn visible_sync_source_keys(&self) -> HashSet<(String, String)> {
        self.configured_sources
            .iter()
            .map(|source| (source.source.clone(), source.project.clone()))
            .collect()
    }
}

mod route_reference;
use route_reference::Routes;

async fn liveness() -> Json<Health> {
    Json(Health { status: "ok" })
}

fn api_routes() -> Routes {
    Routes::new()
        .get("/healthz", liveness)
        .get("/readyz", ready)
        .get("/metrics", metrics)
        .get("/v1/status", status)
        .get("/v1/runtime", runtime_status)
        .get("/v1/provider/capabilities", provider_capabilities)
        .get("/v1/documents", list_documents)
        .get("/v1/documents/{id}", document)
        .get("/v1/documents/{id}/chunks", document_chunks)
        .get("/v1/graph", graph)
        .post("/v1/search", search)
        .post("/v1/code/symbols", code_symbols)
        .get("/v1/code/relations", code_relations)
        .post("/v1/context", context)
        .post("/v1/memory", remember_memory)
        .post("/v1/memory/recall", recall_memories)
        .post("/v1/memory/forget", forget_memory)
        .get("/v1/memory/export", export_memories)
        .get("/v1/memory/derived", derived_memories)
        .post("/v1/memory/reflect", reflect_memory)
        .post("/v1/memory/candidates", propose_memory_candidate)
        .get("/v1/memory/candidates", list_memory_candidates)
        .get("/v1/memory/candidates/export", export_memory_candidates)
        .post("/v1/memory/candidates/{id}/cancel", cancel_memory_candidate)
        .post("/v1/memory/candidates/{id}/redact", redact_memory_candidate)
        .post(
            "/v1/memory/candidates/{id}/classify",
            classify_memory_candidate,
        )
        .post(
            "/v1/memory/candidates/{id}/consolidate",
            consolidate_memory_candidate,
        )
        .post("/v1/memory/candidates/{id}/edit", edit_memory_candidate)
        .post(
            "/v1/memory/candidates/{id}/working",
            mark_memory_candidate_working,
        )
        .post("/v1/memory/candidates/{id}/retry", retry_memory_candidate)
        .post("/v1/memory/consolidation/pause", pause_memory_consolidation)
        .post(
            "/v1/memory/consolidation/resume",
            resume_memory_consolidation,
        )
        .get(
            "/v1/memory/consolidation/status",
            memory_consolidation_status,
        )
        .post("/v1/answer", answer)
        .get("/v1/audit", audit_events)
        .get("/v1/sync/status", sync_status)
        .get("/v1/sync/conflicts", sync_conflicts)
        .post("/v1/sync/conflicts/{id}/resolve", resolve_sync_conflict)
        .post("/v1/auth/reload", reload_auth)
        .get("/v1/auth/principals", list_principals)
        .post("/v1/auth/principals", edit_principal)
        .merge(local_lane_routes::routes())
}

pub fn http_reference() -> serde_json::Value {
    let mut routes = api_routes().reference;
    routes.push(route_reference::Route::new("POST", mcp_http::PATH));
    serde_json::json!({"contract_version": API_CONTRACT_VERSION, "routes": routes})
}

pub fn router(state: AppState) -> Router {
    let brain = state.mcp.clone().unwrap_or_else(|| {
        cortana_mcp::mcp::BrainServer::new(state.store.clone(), state.embedder.clone())
            .with_audit_limit(state.audit_max_events)
            .with_retrieval_tuning(state.retrieval_tuning)
            .with_context_tokens(state.context_tokens)
            .with_reranker(state.reranker.clone())
            .with_memory_defaults(
                state.memory_defaults.confidence,
                state.memory_defaults.importance,
            )
    });
    api_routes()
        .into_router()
        .route_service(mcp_http::PATH, mcp_http::service(brain))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(60),
        ))
        .layer(middleware::from_fn(render_error_envelope))
        // Per-request spans and response lines are DEBUG: at INFO they cost
        // about 50 us per request (formatting plus a stderr write), more than
        // a cached status or capability call itself, and a polled local
        // service filled its log with them. Server errors still log through
        // the default `on_failure`; `RUST_LOG=tower_http=debug` restores the
        // access log.
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(Level::DEBUG))
                .on_response(DefaultOnResponse::new().level(Level::DEBUG)),
        )
        .layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state)
}

async fn authorize(
    State(state): State<AppState>,
    mut request: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let started = Instant::now();
    let path = request.uri().path();
    let auth = state.auth_snapshot();
    let authority = match request_authority(&request) {
        Ok(authority) => authority,
        Err(status) => return host_error(status),
    };
    if !auth.policy.allows_host(&authority, auth.remote_listener) {
        return host_error(StatusCode::MISDIRECTED_REQUEST);
    }
    // Liveness is intentionally public so local service managers can probe it.
    // Readiness performs bounded store/provider work and must not be an
    // unauthenticated remote probe; `remote_listener` is carried with the
    // policy snapshot so loopback Desktop checks remain frictionless.
    if path == "/healthz" || (path == "/readyz" && !auth.remote_listener) {
        return next.run(request).await;
    }
    let is_mcp = path == mcp_http::PATH;
    let principal = if auth.policy.requires_token() || is_mcp {
        request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .and_then(|token| auth.policy.authenticate(token))
    } else {
        Some(Principal::local("local-http"))
    };
    let Some(mut principal) = principal else {
        if let Some(action) = code_audit_action(path) {
            record_audit(
                &state,
                &Principal::local("http-unauthenticated"),
                action,
                None,
                None,
                "unauthorized",
                None,
                started,
            );
            return code_http_error(StatusCode::UNAUTHORIZED);
        }
        let mut response = ApiError::new(StatusCode::UNAUTHORIZED, "authorization required".into())
            .into_response();
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"cortana\""),
        );
        return response;
    };
    if let Some(retry_after) = auth.rate_limiter.check(&principal) {
        if let Some(action) = code_audit_action(path) {
            record_audit(
                &state,
                &principal,
                action,
                None,
                None,
                "rate_limited",
                None,
                started,
            );
        }
        return rate_limited_error(retry_after);
    }
    if principal.gitlab_identity().is_some() {
        let store = state.store.clone();
        principal = match run_store(move || {
            store.apply_gitlab_membership(&mut principal);
            Ok(principal)
        })
        .await
        {
            Ok(principal) => principal,
            Err(error) => return internal_error(error).into_response(),
        };
    }
    if is_mcp {
        // Individual tools check the same scopes and ACLs as their HTTP equivalents.
        request.extensions_mut().insert(principal);
        return next.run(request).await;
    }
    let required_scope = match path {
        "/metrics" | "/v1/audit" | "/v1/auth/reload" | "/v1/auth/principals" | "/v1/runtime" => {
            ADMIN_SCOPE
        }
        path if path.starts_with("/v1/sync/") => ADMIN_SCOPE,
        "/v1/memory"
        | "/v1/memory/recall"
        | "/v1/memory/forget"
        | "/v1/memory/export"
        | "/v1/memory/derived"
        | "/v1/memory/reflect"
        | "/v1/memory/candidates"
        | "/v1/memory/consolidation/pause"
        | "/v1/memory/consolidation/resume"
        | "/v1/memory/consolidation/status" => MEMORY_SCOPE,
        path if path.starts_with("/v1/memory/candidates/") => MEMORY_SCOPE,
        path if path.starts_with(local_lane_routes::PROPOSALS_PATH) => MEMORY_SCOPE,
        "/v1/status" | "/v1/provider/capabilities" | "/readyz" => STATUS_SCOPE,
        _ => QUERY_SCOPE,
    };
    if !principal.has_scope(required_scope) {
        if let Some(action) = code_audit_action(path) {
            record_audit(
                &state,
                &principal,
                action,
                None,
                None,
                "forbidden",
                None,
                started,
            );
            return code_http_error(StatusCode::FORBIDDEN);
        }
        if path.ends_with("/consolidate") && path.starts_with("/v1/memory/candidates/") {
            record_audit(
                &state,
                &principal,
                "memory.candidate.consolidate",
                None,
                None,
                "forbidden",
                None,
                started,
            );
        }
        return ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{required_scope} scope required"),
        )
        .into_response();
    }
    // Only the code routes audit here after the handler runs; every other
    // request hands its principal over without a copy.
    let code_audit = code_audit_action(path).map(|action| (action, principal.clone()));
    request.extensions_mut().insert(principal);
    let response = next.run(request).await;
    // A code handler audits its own outcome and renders its own error body;
    // only failures it never saw (extractor rejections, the body limit, the
    // request timeout) are audited and rendered here.
    if let Some((action, audit_principal)) = code_audit
        && response
            .extensions()
            .get::<code::CodeRequestAudited>()
            .is_none()
        && (response.status().is_client_error() || response.status().is_server_error())
    {
        record_audit(
            &state,
            &audit_principal,
            action,
            None,
            None,
            if response.status().is_client_error() {
                "transport_invalid"
            } else {
                "transport_failed"
            },
            None,
            started,
        );
        return code_http_error(response.status());
    }
    response
}

fn request_authority(request: &Request<axum::body::Body>) -> Result<String, StatusCode> {
    let mut values = request.headers().get_all(header::HOST).iter();
    let host = values
        .next()
        .map(|value| value.to_str().map(str::to_string))
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if values.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let uri_authority = request.uri().authority().map(|value| value.as_str());
    match (host, uri_authority) {
        (Some(host), Some(authority)) if !host.eq_ignore_ascii_case(authority) => {
            Err(StatusCode::MISDIRECTED_REQUEST)
        }
        (Some(host), _) => Ok(host),
        (None, Some(authority)) => Ok(authority.to_string()),
        (None, None) => Err(StatusCode::BAD_REQUEST),
    }
}

fn host_error(status: StatusCode) -> Response {
    ApiError::new(status, "request Host is not allowed".into()).into_response()
}

fn rate_limited_error(retry_after_seconds: u64) -> Response {
    let mut response = ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "request rate limit exceeded".into(),
    )
    .into_response();
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from_str(&retry_after_seconds.to_string())
            .expect("decimal retry delay is a valid header value"),
    );
    response
}

/// Renders framework-generated failures on API routes (JSON, query and path
/// extractor rejections, the 413 body limit, the 408 request timeout, 405)
/// in the same contract envelope as handler errors. Those come out of axum
/// and tower-http as plain text; responses that are already JSON pass
/// through untouched.
async fn render_error_envelope(request: Request<axum::body::Body>, next: Next) -> Response {
    const MAX_REJECTION_TEXT_BYTES: usize = 4 * 1024;
    let api_route = request.uri().path().starts_with("/v1/");
    let response = next.run(request).await;
    let status = response.status();
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if !api_route || is_json || !(status.is_client_error() || status.is_server_error()) {
        return response;
    }
    let (parts, body) = response.into_parts();
    let text = axum::body::to_bytes(body, MAX_REJECTION_TEXT_BYTES)
        .await
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
        .unwrap_or_default();
    let message = if text.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("request failed")
            .to_ascii_lowercase()
    } else {
        text
    };
    let mut rendered = ApiError::new(status, message).into_response();
    for (name, value) in &parts.headers {
        if name != header::CONTENT_TYPE && name != header::CONTENT_LENGTH {
            rendered.headers_mut().insert(name.clone(), value.clone());
        }
    }
    rendered
}

fn code_audit_action(path: &str) -> Option<&'static str> {
    match path {
        "/v1/code/symbols" => Some("code.symbols"),
        "/v1/code/relations" => Some("code.relations"),
        _ => None,
    }
}

fn code_http_error(status: StatusCode) -> Response {
    let correlation_id = Uuid::new_v4().to_string();
    let (code, message, retryable) = if status == StatusCode::UNAUTHORIZED {
        ("unauthorized", "authorization required", false)
    } else if status == StatusCode::FORBIDDEN {
        ("forbidden", "query scope required", false)
    } else if status.is_client_error() {
        ("invalid_request", "code query request is invalid", false)
    } else {
        ("index_unavailable", "code query is unavailable", true)
    };
    let mut response = Json(serde_json::json!({
        "code": code,
        "message": message,
        "retryable": retryable,
        "contract_version": API_CONTRACT_VERSION,
        "correlation_id": correlation_id,
    }))
    .into_response();
    *response.status_mut() = status;
    response.headers_mut().insert(
        "x-cortana-correlation-id",
        HeaderValue::from_str(&correlation_id).expect("UUID is a valid header value"),
    );
    response
}

/// Structured error for every handler-return lane: renders the public-api
/// contract envelope (`code`, `message`, `retryable`, `contract_version`,
/// `correlation_id`) instead of a bare text body, so external consumers get
/// one error shape regardless of route.
#[derive(Debug, Clone)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: String) -> Self {
        Self { status, message }
    }

    fn code(&self) -> &'static str {
        match self.status {
            StatusCode::UNAUTHORIZED => "unauthorized",
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::NOT_FOUND => "not_found",
            StatusCode::CONFLICT => "conflict",
            StatusCode::UNPROCESSABLE_ENTITY => "validation_failed",
            StatusCode::TOO_MANY_REQUESTS => "rate_limited",
            StatusCode::BAD_REQUEST => "invalid_request",
            StatusCode::MISDIRECTED_REQUEST => "misdirected_request",
            _ if self.status.is_server_error() => "internal_error",
            _ => "invalid_request",
        }
    }

    fn retryable(&self) -> bool {
        self.status.is_server_error()
            || self.status == StatusCode::REQUEST_TIMEOUT
            || self.status == StatusCode::TOO_MANY_REQUESTS
            || self.status == StatusCode::CONFLICT
    }
}

impl From<(StatusCode, String)> for ApiError {
    fn from((status, message): (StatusCode, String)) -> Self {
        Self::new(status, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let correlation_id = Uuid::new_v4().to_string();
        let mut response = Json(serde_json::json!({
            "code": self.code(),
            "message": self.message,
            "retryable": self.retryable(),
            "contract_version": API_CONTRACT_VERSION,
            "correlation_id": correlation_id,
        }))
        .into_response();
        *response.status_mut() = self.status;
        response.headers_mut().insert(
            "x-cortana-correlation-id",
            HeaderValue::from_str(&correlation_id).expect("UUID is a valid header value"),
        );
        response
    }
}

/// The descriptor is a process constant: encode it once and hand out the
/// shared bytes.
async fn provider_capabilities() -> Response {
    static ENCODED: std::sync::OnceLock<Bytes> = std::sync::OnceLock::new();
    let body = ENCODED.get_or_init(|| {
        serde_json::to_vec(&crate::provider::CapabilityDescriptor::current())
            .map(Bytes::from)
            .expect("the capability descriptor encodes")
    });
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body.clone(),
    )
        .into_response()
}

fn default_document_limit() -> usize {
    50
}

#[derive(Deserialize)]
struct AuditParams {
    #[serde(default = "default_audit_limit")]
    limit: usize,
}

async fn audit_events(
    State(state): State<AppState>,
    Extension(_principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<AuditParams>,
) -> Result<Json<Vec<AuditEvent>>, ApiError> {
    let store = state.store.clone();
    let limit = params.limit.clamp(1, 500);
    run_store(move || store.audit_events(limit))
        .await
        .map(Json)
        .map_err(|e| ApiError::from(internal_error(e)))
}

/// Run synchronous store work on Tokio's blocking pool, resuming a panic on
/// the caller so failures look the same as running inline.
async fn run_store<T, F>(work: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => panic!("store task was cancelled: {error}"),
    }
}

#[allow(clippy::too_many_arguments)]
fn record_audit(
    state: &AppState,
    principal: &Principal,
    action: &str,
    project: Option<&str>,
    source: Option<&str>,
    outcome: &str,
    count: Option<usize>,
    started: Instant,
) {
    if let Err(error) = state.store.record_audit_as(
        &principal.name,
        principal.user.as_deref(),
        action,
        project,
        source,
        outcome,
        count,
        elapsed_ms(started),
        state.audit_max_events,
    ) {
        tracing::warn!(%error, "query audit write failed");
    }
}

fn validate_query(query: &str) -> Result<(), ApiError> {
    if query.trim().is_empty() {
        Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "query must not be empty".into(),
        ))
    } else if query.len() > retrieval::MAX_QUERY_BYTES {
        Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("query exceeds {} bytes", retrieval::MAX_QUERY_BYTES),
        ))
    } else {
        Ok(())
    }
}

fn validate_retrieval_scope(project: Option<&str>, source: Option<&str>) -> Result<(), ApiError> {
    validate_document_scope("project", project)?;
    validate_document_scope("source", source)
}

fn internal_error(error: anyhow::Error) -> (StatusCode, String) {
    tracing::error!(%error, "Cortana API request failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Cortana could not complete the request".into(),
    )
}

fn status_stats_error(error: anyhow::Error) -> (StatusCode, String) {
    let detail = error.to_string();
    if detail.contains("stats probe timed out") {
        tracing::warn!(%error, "Cortana status snapshot is temporarily unavailable");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Cortana is warming up; live status will be available shortly".into(),
        );
    }
    internal_error(error)
}

fn default_limit() -> usize {
    10
}

fn default_memory_limit() -> usize {
    10
}

fn default_memory_export_limit() -> usize {
    10_000
}

fn default_audit_limit() -> usize {
    100
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

const AUDIT_FLUSH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ServeMode {
    Local,
    LoopbackProxy,
    PlaintextRemote,
}

pub async fn serve(
    state: AppState,
    address: &str,
    web_dir: Option<&Path>,
    mode: ServeMode,
) -> Result<()> {
    let socket: std::net::SocketAddr = address.parse()?;
    let allow_remote = mode != ServeMode::Local;
    let policy = state.auth_snapshot().policy;
    let authenticated = policy.requires_token();
    anyhow::ensure!(
        socket.ip().is_loopback() || allow_remote,
        "refusing non-loopback bind without --allow-remote"
    );
    anyhow::ensure!(
        socket.ip().is_loopback() || mode == ServeMode::PlaintextRemote,
        "refusing unencrypted non-loopback HTTP without --allow-plaintext-remote; bind to loopback behind an HTTPS proxy"
    );
    anyhow::ensure!(
        !allow_remote || (authenticated && policy.allowed_hosts().next().is_some()),
        "--allow-remote requires a bearer token and auth.allowed_hosts"
    );
    anyhow::ensure!(
        authenticated
            || (!allow_remote
                && socket.ip().is_loopback()
                && policy.allows_unauthenticated_loopback()),
        "unauthenticated loopback HTTP is disabled; configure an owner bearer token or explicitly set auth.allow_unauthenticated_loopback = true"
    );
    state.set_remote_listener(allow_remote)?;
    if mode == ServeMode::PlaintextRemote && !socket.ip().is_loopback() {
        tracing::warn!(%socket, "serving unencrypted HTTP on a non-loopback address by explicit override");
    }
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("cannot listen on {address}"))?;
    // Audit rows are buffered in memory; background tasks can keep a store
    // handle alive past shutdown, so flush explicitly once serving stops.
    let store = state.store.clone();
    // A client's first `/v1/status` would otherwise pay for the full-corpus
    // statistics (about 10 ms on a 4,000-document index, most of a cold
    // start). Compute the owner snapshot while the listener comes up; the
    // store reuses it until the database changes. Fire and forget: a
    // failure here only means the first request computes it itself.
    {
        let store = store.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = store.stats() {
                tracing::debug!(%error, "could not prewarm status statistics");
            }
        });
    }
    // Recording only flushes when a later row arrives, so an idle server
    // would otherwise hold its last rows in memory until shutdown.
    let flusher = {
        let store = store.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(AUDIT_FLUSH_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let store = store.clone();
                if let Err(error) = run_store(move || store.flush_audit()).await {
                    tracing::warn!(%error, "could not flush buffered audit events");
                }
            }
        })
    };
    let mut app = router(state);
    if let Some(directory) = web_dir {
        let index = directory.join("index.html");
        anyhow::ensure!(
            index.is_file(),
            "workspace build is missing: run `bun run build` or use --no-web"
        );
        app =
            app.fallback_service(ServeDir::new(directory).not_found_service(ServeFile::new(index)));
    }
    tracing::info!(%socket, web = web_dir.is_some(), "Cortana API listening");
    let served = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    flusher.abort();
    if let Err(error) = run_store(move || store.flush_audit()).await {
        tracing::warn!(%error, "could not flush buffered audit events at shutdown");
    }
    served?;
    Ok(())
}

async fn shutdown_signal() {
    crate::shutdown::shutdown_signal().await;
    tracing::info!("shutdown signal received");
}

/// Pins the wire schemas the web hand-mirrors in `apps/web/src/types.ts`.
///
/// `schema_for!` generates each wire type's JSON Schema from the Rust
/// definition; the committed fixture is the contract the bun test
/// (`scripts/checks/wire-schema-contract.test.ts`) asserts the hand-mirror
/// against. When a wire type changes intentionally, re-run with
/// `CORTANA_REGEN_WIRE_SCHEMAS=1` to regenerate the fixture and update the
/// hand-mirror in the same commit.
#[cfg(test)]
mod wire_schema_snapshots {
    use super::{IngestionStatus, Status};
    use cortana_core::context::{self, ContextBundle};
    use cortana_core::contracts::{ContextMetadata, DegradationState};
    use cortana_core::derived::DerivedMemoryResponse;
    use cortana_core::model::Evidence;
    use cortana_retrieval::answer::AnswerResponse;
    use cortana_retrieval::reflection::ReflectResponse;
    use schemars::Schema;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn wire_schema_fixture_matches_the_rust_types() {
        let mut schemas: BTreeMap<String, Schema> = BTreeMap::new();
        schemas.insert(
            "ContextBundle".to_string(),
            schemars::schema_for!(ContextBundle),
        );
        schemas.insert(
            "DerivedMemoryResponse".to_string(),
            schemars::schema_for!(DerivedMemoryResponse),
        );
        schemas.insert(
            "ReflectResponse".to_string(),
            schemars::schema_for!(ReflectResponse),
        );
        schemas.insert(
            "AnswerResponse".to_string(),
            schemars::schema_for!(AnswerResponse),
        );
        schemas.insert("BrainStatus".to_string(), schemars::schema_for!(Status));
        schemas.insert(
            "IngestionStatus".to_string(),
            schemars::schema_for!(IngestionStatus),
        );

        check_snapshot("wire-schemas.json", &schemas);
    }

    #[test]
    fn context_wire_examples_match_native_serialization() {
        let evidence = [Evidence {
            chunk_id: "synthetic-chunk".into(),
            source: "synthetic-source".into(),
            source_id: "guide.md".into(),
            title: "Synthetic guide".into(),
            uri: None,
            content: "The synthetic handoff code is LANTERN-47.".into(),
            score: 1.0,
            semantic_rank: Some(1),
            lexical_rank: None,
            updated_at: chrono::DateTime::UNIX_EPOCH,
            metadata: json!({ "revision": "synthetic-revision" }),
        }];
        let query = "What is the synthetic handoff code?";
        let metadata = ContextMetadata {
            token_budget: 512,
            corpus_revision: 42,
            memory_revision: Some(3),
            ..ContextMetadata::default()
        };
        let hybrid = context::build(query, &evidence, 512).with_metadata(metadata.clone());
        let degraded = context::build_with_retrieval(
            query,
            &evidence,
            512,
            "lexical-fallback",
            Some("synthetic provider unavailable"),
        )
        .with_metadata(ContextMetadata {
            memory_revision: None,
            degradation: Some(DegradationState {
                code: "retrieval_degraded".into(),
                detail: None,
            }),
            ..metadata
        });
        check_snapshot(
            "context-wire-examples.json",
            &json!({
                "valid": { "hybrid": hybrid, "degraded": degraded },
                "invalid_pin_overrides": {
                    "unsupported_context_version": { "contract_version": "cortana.context.v99" },
                    "unsupported_retrieval_version": { "retrieval_contract_version": "cortana.retrieval.v99" },
                    "null_digest": { "canonical_digest": null },
                    "unsafe_web_integer": { "corpus_revision": 9_007_199_254_740_992_u64 }
                }
            }),
        );
    }

    /// The bytes the Control Plane Cortana adapter reads from the local lane
    /// (`POST /v1/provider/local/context`), produced by the native projection
    /// and failure paths. Control Plane keeps a byte copy of this file and
    /// decodes it with its own adapter, so the consumer proof runs on what
    /// Cortana actually serializes rather than on a second definition.
    #[test]
    fn local_lane_wire_examples_match_native_serialization() {
        use super::local_lane_routes::outcome_status;
        use cortana_core::addon::AddonAvailability;
        use cortana_core::local_lane::{
            LOCAL_BUNDLE_CONTRACT_VERSION, LOCAL_CONTEXT_PATH, LOCAL_LANE_CONTRACT_VERSION,
            LaneScope, LocalContextBundle, LocalContextRequest, LocalLaneRegistry,
            authorize_local_request, prefixed_sha256, project_bundle,
        };
        use cortana_core::memory::{MemoryRecord, MemorySearchResult};

        let scope_digest = prefixed_sha256(b"synthetic consumer scope");
        // Escapes, a non-BMP character and U+2028 exercise canonical JSON and
        // content digests on both sides.
        let evidence = [
            Evidence {
                chunk_id: "synthetic-chunk-1".into(),
                source: "synthetic-source".into(),
                source_id: "guide.md".into(),
                title: "Synthetic guide".into(),
                uri: Some("https://example.invalid/guide".into()),
                content: "The synthetic handoff code is LANTERN-47.".into(),
                score: 1.0,
                semantic_rank: Some(1),
                lexical_rank: Some(2),
                updated_at: chrono::DateTime::UNIX_EPOCH,
                metadata: json!({ "revision": "synthetic-revision" }),
            },
            Evidence {
                chunk_id: "synthetic-chunk-2".into(),
                source: "synthetic-source".into(),
                source_id: "notes.md".into(),
                title: "Synthetic notes".into(),
                uri: None,
                content: "Caf\u{e9} \u{1f600} tab\there \"quoted\" back\\slash line\u{2028}separator\nnext line".into(),
                score: 0.5,
                semantic_rank: None,
                lexical_rank: Some(1),
                updated_at: chrono::DateTime::UNIX_EPOCH,
                metadata: serde_json::Value::Null,
            },
        ];
        let memories = [MemorySearchResult {
            memory: MemoryRecord {
                id: "synthetic-memory-1".into(),
                kind: "fact".into(),
                content_type: "text/plain".into(),
                retention_tier: "durable".into(),
                scope: "project".into(),
                project: "synthetic-project".into(),
                title: "Synthetic preference".into(),
                content: "The synthetic team prefers short handoffs.".into(),
                source: "synthetic-agent".into(),
                source_id: "synthetic-observation".into(),
                dedupe_key: None,
                confidence: 0.9,
                importance: 0.5,
                status: "active".into(),
                acl: Vec::new(),
                provenance: json!({ "kind": "synthetic" }),
                observed_at: "1970-01-01T00:00:00Z".into(),
                valid_from: "1970-01-01T00:00:00Z".into(),
                valid_until: None,
                supersedes_id: None,
                created_at: "1970-01-01T00:00:00Z".into(),
                updated_at: "1970-01-01T00:00:00Z".into(),
            },
            lexical_score: -1.0,
            relevance_score: 0.9,
        }];
        let query = "What is the synthetic handoff code?";
        let metadata = ContextMetadata {
            token_budget: 2048,
            corpus_revision: 42,
            memory_revision: Some(3),
            embedding_fingerprint: Some("synthetic-embedding-v1".into()),
            ..ContextMetadata::default()
        };
        let both = context::build_with_retrieval_and_memory(
            query, &evidence, &memories, 2048, "hybrid", None,
        )
        .with_metadata(metadata.clone());
        let degraded = context::build_with_retrieval(
            query,
            &evidence,
            2048,
            "lexical-fallback",
            Some("synthetic provider unavailable"),
        )
        .with_metadata(ContextMetadata {
            memory_revision: None,
            embedding_fingerprint: None,
            degradation: Some(DegradationState {
                code: "retrieval_degraded".into(),
                detail: None,
            }),
            ..metadata
        });
        let scope = |include_memory: bool, maximum_tokens: usize| LaneScope {
            project: "synthetic-project".into(),
            acl: Vec::new(),
            query: query.into(),
            include_evidence: true,
            include_memory,
            maximum_tokens,
            scope_digest: scope_digest.clone(),
        };
        let hybrid = project_bundle(&both, &scope(true, 2048));
        let degraded = project_bundle(&degraded, &scope(false, 2048));
        // A budget that fits only the first slice: the tail is omitted and counted.
        let first_tokens = hybrid.memories[0].token_count;
        let trimmed = project_bundle(&both, &scope(true, first_tokens));
        assert_eq!(hybrid.memories.len(), 1);
        assert_eq!(hybrid.evidence.len(), 2);
        assert!(degraded.degraded && degraded.memories.is_empty());
        assert!(trimmed.omitted_count >= 2 && trimmed.evidence.is_empty());

        // Each failure comes from the real authorization path with an empty
        // registry, before any lookup that depends on stored state.
        let now = chrono::DateTime::UNIX_EPOCH + chrono::Duration::days(1);
        let request = |maximum_tokens: usize, deadline: &str| LocalContextRequest {
            objective: query.into(),
            operation_id: Some("operation-0000000001".into()),
            transport: "http".into(),
            mapped_project_ref: "synthetic-project".into(),
            scope_digest: scope_digest.clone(),
            principal_ref: "synthetic-agent".into(),
            maximum_tokens,
            deadline: deadline.into(),
            include_evidence: true,
            include_memory: true,
        };
        let later = "1970-01-02T00:00:30Z";
        let registry = LocalLaneRegistry::default();
        let failure = |request: LocalContextRequest, availability: AddonAvailability| {
            let outcome = authorize_local_request(&request, &registry, availability, now)
                .expect_err("synthetic request is refused");
            json!({ "status": outcome_status(outcome.code).as_u16(), "body": *outcome })
        };
        let failures = json!({
            "addon_inactive": failure(request(2048, later), AddonAvailability::Disabled),
            "deadline_passed": failure(request(2048, "1970-01-01T00:00:00Z"), AddonAvailability::Active),
            "over_budget": failure(request(1, later), AddonAvailability::Active),
            "unauthorized": failure(request(2048, later), AddonAvailability::Active),
        });

        let examples = json!({
            "path": LOCAL_CONTEXT_PATH,
            "lane_contract_version": LOCAL_LANE_CONTRACT_VERSION,
            "bundle_contract_version": LOCAL_BUNDLE_CONTRACT_VERSION,
            "request": {
                "scopeDigest": scope_digest,
                "maximumTokens": 2048,
                "trimmedMaximumTokens": first_tokens,
            },
            "valid": { "hybrid": hybrid, "degraded": degraded, "trimmed": trimmed },
            "failures": failures,
        });
        // The examples are what the native type reads back, unchanged.
        for name in ["hybrid", "degraded", "trimmed"] {
            let value = &examples["valid"][name];
            let decoded: LocalContextBundle =
                serde_json::from_value(value.clone()).expect("native bundle decodes");
            assert_eq!(&serde_json::to_value(&decoded).unwrap(), value);
            assert_eq!(decoded.bundle_digest, decoded.compute_digest());
        }
        check_snapshot("local-lane-wire-examples.json", &examples);
    }

    pub(super) fn check_snapshot(name: &str, value: &impl serde::Serialize) {
        let serialized = serde_json::to_string_pretty(value).expect("wire snapshot serializes");
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(name);

        if std::env::var("CORTANA_REGEN_WIRE_SCHEMAS").is_ok_and(|v| v == "1") {
            std::fs::write(&fixture_path, &serialized).expect("wire schema fixture is writable");
            return;
        }

        let committed = std::fs::read_to_string(&fixture_path)
            .expect("committed wire schema fixture exists; re-run with CORTANA_REGEN_WIRE_SCHEMAS=1 to regenerate");
        // Compare parsed values: pretty-print array layout can legitimately
        // differ between serde_json builds, while the content is the contract.
        let committed_value: serde_json::Value =
            serde_json::from_str(&committed).expect("committed fixture is valid JSON");
        let serialized_value: serde_json::Value =
            serde_json::from_str(&serialized).expect("serialized schemas are valid JSON");
        assert_eq!(
            committed_value, serialized_value,
            "{name} is stale; re-run with CORTANA_REGEN_WIRE_SCHEMAS=1 and review the fixture diff"
        );
    }
}

#[cfg(test)]
mod tests;
