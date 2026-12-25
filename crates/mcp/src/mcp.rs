use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use std::time::Instant;

use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ServerCapabilities, ServerConfig,
    },
    schemars,
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::{Deserialize, Serialize};

use crate::{
    auth::{
        AuthPolicy, MEMORY_SCOPE, Principal, PrincipalRateLimiter, QUERY_SCOPE, STATUS_SCOPE,
        acl_allows,
    },
    code_intelligence::{
        CodeSymbolFilters, Language, RelationQuery, decode_relation_cursor, encode_relation_cursor,
    },
    config::Config,
    context,
    contracts::API_CONTRACT_VERSION,
    embed::Embedder,
    memory::{MemoryInput, MemoryStats},
    retrieval::{self, RetrievalTuning},
    store::Store,
};

/// Tool output: `Err` reaches the client as a result with `isError: true`, so
/// agents can tell a failure apart from an empty or partial answer.
type ToolResult = Result<String, String>;

const MAX_SCOPE_BYTES: usize = 256;
const MAX_TOOL_RESULT_BYTES: usize = 2 * 1024 * 1024;
const MAX_EXPORT_MEMORY_ROWS: usize = 128;
const STATS_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchParams {
    query: String,
    project: Option<String>,
    source: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextParams {
    query: String,
    project: Option<String>,
    source: Option<String>,
    limit: Option<usize>,
    max_tokens: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DomainSearchParams {
    query: String,
    project: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CodeSearchParams {
    query: String,
    project: Option<String>,
    limit: Option<usize>,
    /// Exact branch name. If omitted, searches each repository's default branch.
    branch: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeSymbolParams {
    query: String,
    project: Option<String>,
    /// Exact branch name. If omitted, searches each repository's default branch.
    branch: Option<String>,
    repository_id: Option<String>,
    revision: Option<String>,
    language: Option<String>,
    file: Option<String>,
    qualified_name: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodeRelationParams {
    symbol_id: String,
    project: Option<String>,
    /// Exact branch name. If omitted, searches each repository's default branch.
    branch: Option<String>,
    query: Option<RelationQuery>,
    depth: Option<usize>,
    cursor: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
struct CodeSymbolToolParams(serde_json::Map<String, serde_json::Value>);

impl schemars::JsonSchema for CodeSymbolToolParams {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        <CodeSymbolParams as schemars::JsonSchema>::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        <CodeSymbolParams as schemars::JsonSchema>::json_schema(generator)
    }
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
struct CodeRelationToolParams(serde_json::Map<String, serde_json::Value>);

impl schemars::JsonSchema for CodeRelationToolParams {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        <CodeRelationParams as schemars::JsonSchema>::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        <CodeRelationParams as schemars::JsonSchema>::json_schema(generator)
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryRememberParams {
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
    // `serde_json::Value` intentionally preserves arbitrary JSON provenance
    // from existing clients. Advertise it as an object to MCP consumers,
    // because schemars represents an untyped Value as the boolean schema
    // `true`, which causes strict clients to reject the entire tools/list
    // response before they can call any tool.
    #[schemars(with = "Option<std::collections::BTreeMap<String, serde_json::Value>>")]
    provenance: Option<serde_json::Value>,
    supersedes_id: Option<String>,
    valid_until: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryRecallParams {
    query: String,
    project: Option<String>,
    kind: Option<String>,
    content_type: Option<String>,
    retention_tier: Option<String>,
    scope: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryExportParams {
    project: Option<String>,
    kind: Option<String>,
    content_type: Option<String>,
    retention_tier: Option<String>,
    scope: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DerivedMemoryParams {
    project: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryForgetParams {
    id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryCandidateParams {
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
    #[schemars(with = "std::collections::BTreeMap<String, serde_json::Value>")]
    provenance: std::collections::BTreeMap<String, serde_json::Value>,
    expires_at: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryCandidateListParams {
    project: Option<String>,
    observation_kind: Option<String>,
    scope: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryCandidateIdParams {
    id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryConsolidationParams {
    id: String,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    explicit_approval: bool,
}

/// Safe, non-secret source configuration exposed to agents through
/// `brain_status`. This deliberately omits credential paths, environment names,
/// and connector arguments.
pub use crate::source_status::ConfiguredSourceStatus;

#[derive(Debug, Serialize)]
struct BrainStatus {
    #[serde(flatten)]
    stats: crate::store::StoreStats,
    memory: crate::memory::MemoryStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats_warning: Option<&'static str>,
    configured_sources: Vec<ConfiguredSourceStatus>,
    retrieval_fallbacks_total: u64,
}

#[derive(Clone)]
pub struct BrainServer {
    store: Store,
    embedder: Arc<dyn Embedder>,
    reranker: Option<Arc<dyn crate::rerank::Reranker>>,
    tool_router: ToolRouter<Self>,
    audit_max_events: usize,
    principal: PrincipalSource,
    code_sources: Vec<String>,
    message_sources: Vec<String>,
    configured_sources: Vec<ConfiguredSourceStatus>,
    validation_state: Option<Arc<ValidationState>>,
    retrieval_fallbacks: Arc<AtomicU64>,
    memory_defaults: crate::memory::MemoryDefaults,
    retrieval_tuning: RetrievalTuning,
    context_tokens: usize,
    rate_limiter: PrincipalRateLimiter,
}

/// Where the persisted source validations live, so status reports their
/// current freshness instead of the freshness when the server started.
struct ValidationState {
    data_dir: PathBuf,
    max_age_hours: u64,
    fingerprints: std::collections::BTreeMap<String, String>,
}

#[derive(Clone)]
enum PrincipalSource {
    Static(Principal),
    AuthorizedHttp(Principal),
    Reloadable {
        config_path: PathBuf,
        token_env: String,
        cache: Arc<std::sync::Mutex<Option<CachedPrincipal>>>,
    },
}

/// The principal resolved from the policy files as they were when it was read.
/// Every tool call still checks the files, but parsing the config, reading the
/// env file and rebuilding the auth policy only happen when one changed.
struct CachedPrincipal {
    env_file: Option<PathBuf>,
    files: Vec<FileStamp>,
    // The policy and token, not the resolved principal: authenticating on
    // every call keeps credential expiry exact while the files are unchanged.
    policy: AuthPolicy,
    token: String,
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    mode: u32,
}

impl FileStamp {
    fn of(path: &std::path::Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(&metadata),
            #[cfg(unix)]
            mode: std::os::unix::fs::MetadataExt::mode(&metadata),
        })
    }
}

fn policy_stamps(
    config_path: &std::path::Path,
    env_file: Option<&std::path::Path>,
) -> Vec<FileStamp> {
    [Some(config_path), env_file]
        .into_iter()
        .flatten()
        .map(|path| {
            FileStamp::of(path).unwrap_or(FileStamp {
                len: u64::MAX,
                modified: None,
                #[cfg(unix)]
                inode: 0,
                #[cfg(unix)]
                mode: 0,
            })
        })
        .collect()
}

impl PrincipalSource {
    fn resolve(&self) -> anyhow::Result<(Principal, Option<crate::config::AuthRateLimitConfig>)> {
        match self {
            Self::Static(principal) | Self::AuthorizedHttp(principal) => {
                Ok((principal.clone(), None))
            }
            Self::Reloadable {
                config_path,
                token_env,
                cache,
            } => {
                let mut cache = cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(cached) = cache.as_ref()
                    && cached.files == policy_stamps(config_path, cached.env_file.as_deref())
                {
                    let principal = cached.policy.authenticate(&cached.token).ok_or_else(|| {
                        anyhow::anyhow!("MCP token does not match a configured principal")
                    })?;
                    return Ok((principal, Some(cached.policy.rate_limit_config().clone())));
                }
                // Stamp before reading, so a write that lands during the read
                // invalidates the entry on the next call.
                *cache = None;
                let before_config = FileStamp::of(config_path);
                let mut config = Config::load(Some(config_path))?;
                config.load_environment()?;
                let token = config
                    .environment
                    .get(token_env)
                    .cloned()
                    .or_else(|| std::env::var(token_env).ok())
                    .ok_or_else(|| anyhow::anyhow!("MCP token environment variable is not set"))?;
                let policy = AuthPolicy::from_config_file_preferred(&config)?;
                let principal = policy.authenticate(&token).ok_or_else(|| {
                    anyhow::anyhow!("MCP token does not match a configured principal")
                })?;
                let rate_limit = policy.rate_limit_config().clone();
                let files = policy_stamps(config_path, config.runtime.env_file.as_deref());
                if before_config.is_some() && files.first() == before_config.as_ref() {
                    *cache = Some(CachedPrincipal {
                        env_file: config.runtime.env_file.clone(),
                        files,
                        policy,
                        token,
                    });
                }
                Ok((principal, Some(rate_limit)))
            }
        }
    }
}

#[derive(Debug)]
struct RetryableRateLimit {
    retry_after_seconds: u64,
}

impl std::fmt::Display for RetryableRateLimit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "MCP request rate limit exceeded; retry after {} second(s)",
            self.retry_after_seconds
        )
    }
}

impl std::error::Error for RetryableRateLimit {}

#[tool_router]
impl BrainServer {
    pub fn new(store: Store, embedder: Arc<dyn Embedder>) -> Self {
        Self {
            store,
            embedder,
            reranker: None,
            tool_router: Self::tool_router(),
            audit_max_events: 10_000,
            principal: PrincipalSource::Static(Principal::local("local-mcp")),
            code_sources: Vec::new(),
            message_sources: Vec::new(),
            configured_sources: Vec::new(),
            validation_state: None,
            retrieval_fallbacks: Arc::new(AtomicU64::new(0)),
            memory_defaults: crate::memory::MemoryDefaults::default(),
            retrieval_tuning: RetrievalTuning::default(),
            context_tokens: crate::config::QueryConfig::default().context_tokens,
            rate_limiter: PrincipalRateLimiter::new(crate::config::AuthRateLimitConfig::default())
                .expect("default auth rate-limit config is valid"),
        }
    }

    pub fn with_principal(mut self, principal: Principal) -> Self {
        self.principal = PrincipalSource::Static(principal);
        self
    }

    /// Used by the HTTP transport after shared bearer authentication and rate limiting.
    pub fn with_authorized_http_principal(mut self, principal: Principal) -> Self {
        self.principal = PrincipalSource::AuthorizedHttp(principal);
        self
    }

    pub fn with_memory_defaults(mut self, confidence: f32, importance: f32) -> Self {
        self.memory_defaults = crate::memory::MemoryDefaults {
            confidence,
            importance,
        };
        self
    }

    pub fn with_reranker(mut self, reranker: Option<Arc<dyn crate::rerank::Reranker>>) -> Self {
        self.reranker = reranker;
        self
    }

    pub fn with_retrieval_tuning(mut self, tuning: RetrievalTuning) -> Self {
        self.retrieval_tuning = tuning.bounded();
        self
    }

    /// The token budget of a `context` call that names none.
    pub fn with_context_tokens(mut self, context_tokens: usize) -> Self {
        self.context_tokens = context_tokens;
        self
    }

    /// Resolve the MCP bearer principal from the file-backed configuration for
    /// every tool call. This makes token rotation and revocation effective
    /// without restarting the stdio process; malformed or unreadable policy
    /// fails closed for that call.
    pub fn with_reloadable_principal(
        mut self,
        config_path: impl Into<PathBuf>,
        token_env: impl Into<String>,
    ) -> Self {
        self.principal = PrincipalSource::Reloadable {
            config_path: config_path.into(),
            token_env: token_env.into(),
            cache: Arc::default(),
        };
        self
    }

    fn resolve_principal(&self) -> anyhow::Result<Principal> {
        if let PrincipalSource::AuthorizedHttp(principal) = &self.principal {
            return Ok(principal.clone());
        }
        let (mut principal, rate_limit) = self.principal.resolve()?;
        if let Some(rate_limit) = rate_limit {
            self.rate_limiter.reconfigure(rate_limit)?;
        }
        if let Some(retry_after_seconds) = self.rate_limiter.check(&principal) {
            return Err(anyhow::Error::new(RetryableRateLimit {
                retry_after_seconds,
            }));
        }
        self.store.apply_gitlab_membership(&mut principal);
        Ok(principal)
    }

    pub fn with_rate_limit(
        mut self,
        config: crate::config::AuthRateLimitConfig,
    ) -> anyhow::Result<Self> {
        self.rate_limiter = PrincipalRateLimiter::new(config)?;
        Ok(self)
    }

    /// Run synchronous store work on the blocking pool so a slow query or a
    /// write waiting on SQLite's lock never stalls the stdio service.
    async fn on_store<T, F>(&self, work: F) -> T
    where
        F: FnOnce(&Store) -> T + Send + 'static,
        T: Send + 'static,
    {
        let store = self.store.clone();
        run_store(move || work(&store)).await
    }

    pub fn with_audit_limit(mut self, max_events: usize) -> Self {
        self.audit_max_events = max_events;
        self
    }

    pub fn with_source_groups(
        mut self,
        code_sources: Vec<String>,
        message_sources: Vec<String>,
    ) -> Self {
        self.code_sources = normalized_sources(code_sources);
        self.message_sources = normalized_sources(message_sources);
        self
    }

    pub fn with_configured_sources(mut self, sources: Vec<ConfiguredSourceStatus>) -> Self {
        self.configured_sources = sources;
        self
    }

    /// Re-read the persisted source validations for every status call, as the
    /// HTTP status route does: an MCP session can outlive a validation's
    /// freshness window or a new validation by days.
    pub fn with_validation_state(
        mut self,
        data_dir: impl Into<PathBuf>,
        max_age_hours: u64,
        fingerprints: std::collections::BTreeMap<String, String>,
    ) -> Self {
        self.validation_state = Some(Arc::new(ValidationState {
            data_dir: data_dir.into(),
            max_age_hours,
            fingerprints,
        }));
        self
    }

    #[tool(
        description = "Hybrid semantic and exact-term search across configured knowledge sources"
    )]
    async fn search(&self, Parameters(params): Parameters<SearchParams>) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.search",
                    params.project.as_deref(),
                    params.source.as_deref(),
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(QUERY_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.search",
                params.project.as_deref(),
                params.source.as_deref(),
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: query scope required".into());
        }
        if let Err(error) = validate_request(
            &params.query,
            params.project.as_deref(),
            params.source.as_deref(),
        ) {
            self.audit_principal(
                &principal,
                "mcp.search",
                params.project.as_deref(),
                params.source.as_deref(),
                "invalid",
                None,
                started,
            );
            return Err(format!("invalid request: {error}"));
        }
        let acl = principal.visible_acl();
        match retrieval::retrieve_scoped_with_reranker(
            &self.store,
            &self.embedder,
            &params.query,
            params.project.as_deref(),
            params.source.as_deref(),
            params
                .limit
                .unwrap_or(10)
                .clamp(1, retrieval::MAX_RESULT_LIMIT),
            &acl,
            self.retrieval_tuning,
            self.reranker.as_deref(),
        )
        .await
        {
            Ok(retrieval) => {
                if retrieval.degraded() {
                    self.retrieval_fallbacks.fetch_add(1, Ordering::Relaxed);
                }
                self.audit_principal(
                    &principal,
                    "mcp.search",
                    params.project.as_deref(),
                    params.source.as_deref(),
                    if retrieval.degraded() {
                        "degraded"
                    } else {
                        "succeeded"
                    },
                    Some(retrieval.evidence.len()),
                    started,
                );
                json_output(&retrieval.evidence)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.search",
                    params.project.as_deref(),
                    params.source.as_deref(),
                    "failed",
                    None,
                    started,
                );
                Err(format!("retrieval error: {error}"))
            }
        }
    }

    #[tool(
        description = "Build a token-bounded, citation-ready context bundle. Agents should prefer this tool before answering questions about the user or their work."
    )]
    async fn context(&self, Parameters(params): Parameters<ContextParams>) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.context",
                    params.project.as_deref(),
                    params.source.as_deref(),
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(QUERY_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.context",
                params.project.as_deref(),
                params.source.as_deref(),
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: query scope required".into());
        }
        if let Err(error) = validate_request(
            &params.query,
            params.project.as_deref(),
            params.source.as_deref(),
        ) {
            self.audit_principal(
                &principal,
                "mcp.context",
                params.project.as_deref(),
                params.source.as_deref(),
                "invalid",
                None,
                started,
            );
            return Err(format!("invalid request: {error}"));
        }
        let acl = principal.visible_acl();
        // Memory recall and the revision reads are synchronous SQLite work
        // that does not depend on retrieval: run them on the blocking pool
        // while retrieval embeds the query and ranks evidence.
        let include_memory = principal.has_scope(MEMORY_SCOPE);
        let memory_work = {
            let store = self.store.clone();
            let query = params.query.clone();
            let project = params.project.clone();
            let limit = params
                .limit
                .unwrap_or(20)
                .clamp(1, crate::memory::MAX_MEMORY_RECALL_LIMIT);
            let owner = principal.is_owner();
            let acl = acl.clone();
            run_store(move || {
                let memories = if !include_memory {
                    Vec::new()
                } else {
                    let recalled = if owner {
                        store.recall_memories_as_owner(&query, project.as_deref(), None, limit)
                    } else {
                        store.recall_memories(&query, project.as_deref(), None, limit, &acl)
                    };
                    recalled.unwrap_or_else(|error| {
                        tracing::warn!(
                            %error,
                            "native memory recall unavailable while building MCP context"
                        );
                        Vec::new()
                    })
                };
                let memory_revision = include_memory.then(|| store.memory_revision()).transpose();
                (memories, memory_revision, store.corpus_revision())
            })
        };
        let retrieval_work = retrieval::retrieve_scoped_with_reranker(
            &self.store,
            &self.embedder,
            &params.query,
            params.project.as_deref(),
            params.source.as_deref(),
            params
                .limit
                .unwrap_or(20)
                .clamp(1, retrieval::MAX_RESULT_LIMIT),
            &acl,
            self.retrieval_tuning,
            self.reranker.as_deref(),
        );
        let (retrieval, (memories, memory_revision, corpus_revision)) =
            tokio::join!(retrieval_work, memory_work);
        match retrieval {
            Ok(retrieval) => {
                if retrieval.degraded() {
                    self.retrieval_fallbacks.fetch_add(1, Ordering::Relaxed);
                }
                self.audit_principal(
                    &principal,
                    "mcp.context",
                    params.project.as_deref(),
                    params.source.as_deref(),
                    if retrieval.degraded() {
                        "degraded"
                    } else {
                        "succeeded"
                    },
                    Some(retrieval.evidence.len().saturating_add(memories.len())),
                    started,
                );
                let max_tokens = params.max_tokens.unwrap_or(self.context_tokens);
                let corpus_revision =
                    corpus_revision.map_err(|error| format!("context contract error: {error}"))?;
                let memory_revision =
                    memory_revision.map_err(|error| format!("context contract error: {error}"))?;
                let bundle = context::build_with_score_floor(
                    &params.query,
                    &retrieval.evidence,
                    &memories,
                    max_tokens,
                    retrieval.mode.as_str(),
                    retrieval.warning.as_deref(),
                    self.retrieval_tuning.minimum_fused_score,
                )
                .with_metadata(context::metadata(context::ContextMetadataInput {
                    token_budget: max_tokens,
                    corpus_revision,
                    memory_revision,
                    embedding_fingerprint: Some(self.embedder.fingerprint()),
                    project: params.project.as_deref(),
                    source: params.source.as_deref(),
                    acl: &acl,
                    retrieval_warning: retrieval.warning.as_deref(),
                }));
                json_output(&bundle)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.context",
                    params.project.as_deref(),
                    params.source.as_deref(),
                    "failed",
                    None,
                    started,
                );
                Err(format!("retrieval error: {error}"))
            }
        }
    }

    #[tool(
        description = "Search configured code and filesystem indexes with hybrid retrieval and bounded neighboring context"
    )]
    async fn search_code(&self, Parameters(params): Parameters<CodeSearchParams>) -> ToolResult {
        self.domain_search(
            "mcp.search_code",
            &self.code_sources,
            DomainSearchParams {
                query: params.query,
                project: params.project,
                limit: params.limit,
            },
            Some(params.branch.as_deref()),
        )
        .await
    }

    #[tool(
        description = "Look up revision-aware code definitions and declarations. Exact identifiers rank first; duplicate definitions are marked ambiguous."
    )]
    async fn lookup_symbol(
        &self,
        Parameters(CodeSymbolToolParams(raw)): Parameters<CodeSymbolToolParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) if principal.has_scope(QUERY_SCOPE) => principal,
            Ok(principal) => {
                self.audit_principal(
                    &principal,
                    "mcp.lookup_symbol",
                    None,
                    None,
                    "forbidden",
                    None,
                    started,
                );
                return Err(code_error("forbidden", "query scope required", false));
            }
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.lookup_symbol",
                    None,
                    None,
                    "unauthorized",
                    None,
                    started,
                );
                if error.is::<RetryableRateLimit>() {
                    return Err(principal_error_message(&error));
                }
                tracing::warn!(%error, "MCP code lookup authorization failed");
                return Err(code_error("unauthorized", "authorization required", false));
            }
        };
        let params =
            match serde_json::from_value::<CodeSymbolParams>(serde_json::Value::Object(raw)) {
                Ok(params) => params,
                Err(_) => {
                    self.audit_principal(
                        &principal,
                        "mcp.lookup_symbol",
                        None,
                        None,
                        "invalid",
                        None,
                        started,
                    );
                    return Err(code_error(
                        "invalid_request",
                        "tool arguments do not match the code symbol schema",
                        false,
                    ));
                }
            };
        if let Err(error) = validate_request(&params.query, params.project.as_deref(), None) {
            self.audit_principal(
                &principal,
                "mcp.lookup_symbol",
                params.project.as_deref(),
                None,
                "invalid",
                None,
                started,
            );
            return Err(code_error("invalid_request", &error.to_string(), false));
        }
        for (name, value, max) in [
            ("repository_id", params.repository_id.as_deref(), 128),
            ("revision", params.revision.as_deref(), 256),
            ("branch", params.branch.as_deref(), 256),
            ("file", params.file.as_deref(), 1_024),
            ("qualified_name", params.qualified_name.as_deref(), 1_024),
        ] {
            if let Err(error) = validate_code_filter(name, value, max) {
                self.audit_principal(
                    &principal,
                    "mcp.lookup_symbol",
                    params.project.as_deref(),
                    None,
                    "invalid",
                    None,
                    started,
                );
                return Err(code_error("invalid_request", &error, false));
            }
        }
        let language = params.language.as_deref().and_then(Language::from_filter);
        if params.language.is_some() && language.is_none() {
            self.audit_principal(
                &principal,
                "mcp.lookup_symbol",
                params.project.as_deref(),
                None,
                "invalid",
                None,
                started,
            );
            return Err(code_error(
                "invalid_request",
                "language is unsupported",
                false,
            ));
        }
        let filters = CodeSymbolFilters {
            repository_id: params.repository_id.clone(),
            revision: params.revision.clone(),
            language,
            file: params.file.clone(),
            qualified_name: params.qualified_name.clone(),
        };
        let acl = principal.visible_acl();
        let looked_up = {
            let query = params.query.clone();
            let project = params.project.clone();
            let limit = params.limit.unwrap_or(20).min(retrieval::MAX_RESULT_LIMIT);
            let branch = params.branch.clone();
            self.on_store(move |store| {
                store
                    .for_code_branch(branch.as_deref())
                    .search_code_symbols(&query, project.as_deref(), None, &filters, &acl, limit)
                    .map(|results| (results, store.corpus_revision()))
            })
            .await
        };
        match looked_up {
            Ok((results, corpus_revision)) => {
                let corpus_revision = match corpus_revision {
                    Ok(revision) => revision,
                    Err(_) => {
                        self.audit_principal(
                            &principal,
                            "mcp.lookup_symbol",
                            params.project.as_deref(),
                            None,
                            "failed",
                            None,
                            started,
                        );
                        return Err(code_error("index_unavailable", "query unavailable", true));
                    }
                };
                let result_count = results.len();
                let response = CodeSymbolToolResponse {
                    contract_version: API_CONTRACT_VERSION,
                    corpus_revision,
                    correlation_id: uuid::Uuid::new_v4().to_string(),
                    embedding_fingerprint: self.embedder.fingerprint(),
                    results,
                };
                let encoded = match bounded_code_json(&response) {
                    Ok(encoded) => encoded,
                    Err(error) => {
                        self.audit_principal(
                            &principal,
                            "mcp.lookup_symbol",
                            params.project.as_deref(),
                            None,
                            "failed",
                            None,
                            started,
                        );
                        return Err(code_error("response_budget", error, true));
                    }
                };
                self.audit_principal(
                    &principal,
                    "mcp.lookup_symbol",
                    params.project.as_deref(),
                    None,
                    "succeeded",
                    Some(result_count),
                    started,
                );
                Ok(encoded)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.lookup_symbol",
                    params.project.as_deref(),
                    None,
                    "failed",
                    None,
                    started,
                );
                tracing::warn!(%error, "MCP code symbol lookup failed");
                Err(code_error("index_unavailable", "query unavailable", true))
            }
        }
    }

    #[tool(
        description = "Return one bounded, ACL-filtered page of callers, callees, imports, dependencies, and references for a code symbol."
    )]
    async fn code_relations(
        &self,
        Parameters(CodeRelationToolParams(raw)): Parameters<CodeRelationToolParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) if principal.has_scope(QUERY_SCOPE) => principal,
            Ok(principal) => {
                self.audit_principal(
                    &principal,
                    "mcp.code_relations",
                    None,
                    None,
                    "forbidden",
                    None,
                    started,
                );
                return Err(code_error("forbidden", "query scope required", false));
            }
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.code_relations",
                    None,
                    None,
                    "unauthorized",
                    None,
                    started,
                );
                if error.is::<RetryableRateLimit>() {
                    return Err(principal_error_message(&error));
                }
                tracing::warn!(%error, "MCP code relations authorization failed");
                return Err(code_error("unauthorized", "authorization required", false));
            }
        };
        let params =
            match serde_json::from_value::<CodeRelationParams>(serde_json::Value::Object(raw)) {
                Ok(params) => params,
                Err(_) => {
                    self.audit_principal(
                        &principal,
                        "mcp.code_relations",
                        None,
                        None,
                        "invalid",
                        None,
                        started,
                    );
                    return Err(code_error(
                        "invalid_request",
                        "tool arguments do not match the code relation schema",
                        false,
                    ));
                }
            };
        if params.symbol_id.trim().is_empty() || params.symbol_id.len() > 256 {
            self.audit_principal(
                &principal,
                "mcp.code_relations",
                params.project.as_deref(),
                None,
                "invalid",
                None,
                started,
            );
            return Err(code_error(
                "invalid_request",
                "symbol_id must contain 1 to 256 bytes",
                false,
            ));
        }
        if let Err(error) = validate_scopes(params.project.as_deref(), None) {
            self.audit_principal(
                &principal,
                "mcp.code_relations",
                params.project.as_deref(),
                None,
                "invalid",
                None,
                started,
            );
            return Err(code_error("invalid_request", &error.to_string(), false));
        }
        if let Err(error) = validate_code_filter("branch", params.branch.as_deref(), 256) {
            self.audit_principal(
                &principal,
                "mcp.code_relations",
                params.project.as_deref(),
                None,
                "invalid",
                None,
                started,
            );
            return Err(code_error("invalid_request", &error, false));
        }
        let query = params.query.unwrap_or_default();
        let depth = params.depth.unwrap_or(1);
        let corpus_revision = match self.store.corpus_revision() {
            Ok(revision) => revision,
            Err(_) => {
                self.audit_principal(
                    &principal,
                    "mcp.code_relations",
                    params.project.as_deref(),
                    None,
                    "failed",
                    None,
                    started,
                );
                return Err(code_error("index_unavailable", "query unavailable", true));
            }
        };
        let acl = principal.visible_acl();
        let cursor = match params.cursor.as_deref() {
            Some(cursor) => match decode_relation_cursor(
                cursor,
                corpus_revision,
                &params.symbol_id,
                params.project.as_deref(),
                &acl,
                query,
                depth,
                params.branch.as_deref(),
            ) {
                Ok(cursor) => cursor,
                Err(error) => {
                    self.audit_principal(
                        &principal,
                        "mcp.code_relations",
                        params.project.as_deref(),
                        None,
                        "invalid",
                        None,
                        started,
                    );
                    return Err(code_error("invalid_cursor", &error.to_string(), false));
                }
            },
            None => None,
        };
        let relations = {
            let symbol_id = params.symbol_id.clone();
            let project = params.project.clone();
            let acl = acl.clone();
            let limit = params.limit.unwrap_or(20).min(retrieval::MAX_RESULT_LIMIT);
            let branch = params.branch.clone();
            self.on_store(move |store| {
                store.for_code_branch(branch.as_deref()).code_relations(
                    &symbol_id,
                    project.as_deref(),
                    &acl,
                    query,
                    depth,
                    cursor.as_deref(),
                    limit,
                )
            })
            .await
        };
        match relations {
            Ok(mut page) => {
                if let Some(after_id) = page.next_cursor.take() {
                    page.next_cursor = match encode_relation_cursor(
                        Some(after_id),
                        corpus_revision,
                        &params.symbol_id,
                        params.project.as_deref(),
                        &acl,
                        query,
                        depth,
                        params.branch.as_deref(),
                    ) {
                        Ok(cursor) => Some(cursor),
                        Err(_) => {
                            self.audit_principal(
                                &principal,
                                "mcp.code_relations",
                                params.project.as_deref(),
                                None,
                                "failed",
                                None,
                                started,
                            );
                            return Err(code_error("index_unavailable", "query unavailable", true));
                        }
                    };
                }
                let result_count = page.relations.len();
                let response = CodeRelationToolResponse {
                    contract_version: API_CONTRACT_VERSION,
                    corpus_revision,
                    correlation_id: uuid::Uuid::new_v4().to_string(),
                    embedding_fingerprint: self.embedder.fingerprint(),
                    page,
                };
                let encoded = match bounded_code_json(&response) {
                    Ok(encoded) => encoded,
                    Err(error) => {
                        self.audit_principal(
                            &principal,
                            "mcp.code_relations",
                            params.project.as_deref(),
                            None,
                            "failed",
                            None,
                            started,
                        );
                        return Err(code_error("response_budget", error, true));
                    }
                };
                self.audit_principal(
                    &principal,
                    "mcp.code_relations",
                    params.project.as_deref(),
                    None,
                    "succeeded",
                    Some(result_count),
                    started,
                );
                Ok(encoded)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.code_relations",
                    params.project.as_deref(),
                    None,
                    "failed",
                    None,
                    started,
                );
                tracing::warn!(%error, "MCP code relations lookup failed");
                Err(code_error("index_unavailable", "query unavailable", true))
            }
        }
    }

    #[tool(
        description = "Search configured Buzz, Gmail, Slack, Discord, and other communication evidence without generating an answer"
    )]
    async fn search_messages(
        &self,
        Parameters(params): Parameters<DomainSearchParams>,
    ) -> ToolResult {
        self.domain_search("mcp.search_messages", &self.message_sources, params, None)
            .await
    }

    #[tool(
        description = "Find communication evidence about people who may know a subject; returns cited source records rather than inferred profiles"
    )]
    async fn who_knows(&self, Parameters(params): Parameters<DomainSearchParams>) -> ToolResult {
        self.domain_search("mcp.who_knows", &self.message_sources, params, None)
            .await
    }

    #[tool(
        description = "Write one explicit, provenance-bearing memory to Cortana's native memory store. Use this for durable facts, preferences, procedures, episodes, or short-lived working state; do not copy whole source documents."
    )]
    async fn remember(&self, Parameters(params): Parameters<MemoryRememberParams>) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.remember",
                    None,
                    None,
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.remember",
                Some(&params.project),
                None,
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: memory scope required".into());
        }
        let requested_acl = params.acl.unwrap_or_default();
        let visible_acl = principal.visible_acl();
        let acl = if principal.is_owner() {
            requested_acl
        } else if requested_acl.is_empty() {
            visible_acl.clone()
        } else if requested_acl
            .iter()
            .all(|label| visible_acl.iter().any(|visible| visible == label))
        {
            requested_acl
        } else {
            self.audit_principal(
                &principal,
                "mcp.remember",
                Some(&params.project),
                None,
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: memory ACL exceeds principal visibility".into());
        };
        let input = MemoryInput {
            kind: params.kind,
            project: params.project.clone(),
            title: params.title,
            content: params.content,
            source: params.source.unwrap_or_else(|| "agent".into()),
            source_id: params.source_id.unwrap_or_default(),
            dedupe_key: params.dedupe_key,
            confidence: params.confidence.unwrap_or(self.memory_defaults.confidence),
            importance: params.importance.unwrap_or(self.memory_defaults.importance),
            acl,
            provenance: params.provenance.unwrap_or_else(|| {
                serde_json::json!({
                    "principal": principal.name,
                    "interface": "mcp"
                })
            }),
            supersedes_id: params.supersedes_id,
            valid_until: params.valid_until,
        };
        let axes = match crate::memory::MemoryAxes::with_overrides(
            &input.kind,
            params.content_type.as_deref(),
            params.retention_tier.as_deref(),
            params.scope.as_deref(),
        ) {
            Ok(axes) => axes,
            Err(error) => return Err(format!("invalid memory axes: {error}")),
        };
        let (input, remembered) = {
            let owner = principal.is_owner();
            self.on_store(move |store| {
                let remembered = store.remember_scoped_with_axes(&input, &visible_acl, owner, axes);
                (input, remembered)
            })
            .await
        };
        match remembered {
            Ok(memory) => {
                self.audit_principal(
                    &principal,
                    "mcp.remember",
                    Some(&memory.project),
                    Some(&memory.source),
                    "succeeded",
                    Some(1),
                    started,
                );
                json_output(&memory)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.remember",
                    Some(&input.project),
                    Some(&input.source),
                    if crate::memory::is_authorization_error(&error) {
                        "forbidden"
                    } else {
                        "invalid"
                    },
                    None,
                    started,
                );
                if crate::memory::is_authorization_error(&error) {
                    Err("authorization error: memory ACL denied".into())
                } else {
                    Err(format!("memory error: {error}"))
                }
            }
        }
    }

    #[tool(
        description = "Submit one bounded, provenance-bearing observation for review. This never writes canonical memory or changes memory revision; full transcripts and sensitive proposals are rejected."
    )]
    async fn propose_memory_candidate(
        &self,
        Parameters(params): Parameters<MemoryCandidateParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.memory_candidate.create",
                    Some(&params.project),
                    Some(&params.source),
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.memory_candidate.create",
                Some(&params.project),
                Some(&params.source),
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: memory scope required".into());
        }
        let requested_acl = params.acl.unwrap_or_default();
        let visible_acl = principal.visible_acl();
        let acl = if principal.is_owner() {
            requested_acl
        } else if requested_acl.is_empty() {
            visible_acl.clone()
        } else if requested_acl
            .iter()
            .all(|label| visible_acl.iter().any(|visible| visible == label))
        {
            requested_acl
        } else {
            self.audit_principal(
                &principal,
                "mcp.memory_candidate.create",
                Some(&params.project),
                Some(&params.source),
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: candidate ACL exceeds principal visibility".into());
        };
        let input = crate::observation::ObservationCandidateInput {
            observation_kind: params.observation_kind,
            content_type: params.content_type,
            retention_tier: params.retention_tier,
            scope: params.scope,
            project: params.project.clone(),
            title: params.title,
            content: params.content,
            source: params.source.clone(),
            source_id: params.source_id,
            dedupe_key: params.dedupe_key,
            confidence: params.confidence,
            importance: params.importance,
            sensitivity: params.sensitivity,
            acl,
            provenance: serde_json::Value::Object(params.provenance.into_iter().collect()),
            expires_at: params.expires_at,
        };
        let proposed = {
            let principal_name = principal.name.clone();
            let owner = principal.is_owner();
            self.on_store(move |store| {
                store.propose_memory_candidate(&input, &principal_name, &visible_acl, owner)
            })
            .await
        };
        match proposed {
            Ok(candidate) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.create",
                    Some(&candidate.project),
                    Some(&candidate.source),
                    "succeeded",
                    Some(1),
                    started,
                );
                json_output(&candidate)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.create",
                    Some(&params.project),
                    Some(&params.source),
                    "rejected",
                    None,
                    started,
                );
                Err(format!("candidate rejected: {error}"))
            }
        }
    }

    #[tool(
        description = "List bounded observation candidates visible to the current principal; candidates are not canonical memory recall results."
    )]
    async fn list_memory_candidates(
        &self,
        Parameters(params): Parameters<MemoryCandidateListParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => return Err(principal_error_message(&error)),
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            return Err("authorization error: memory scope required".into());
        }
        let candidates = {
            let project = params.project.clone();
            let observation_kind = params.observation_kind;
            let scope = params.scope;
            let requested = params.limit;
            let limit = requested.unwrap_or(100);
            let principal_name = principal.name.clone();
            let visible_acl = principal.visible_acl();
            let owner = principal.is_owner();
            self.on_store(move |store| {
                store
                    .export_memory_candidates_page(
                        project.as_deref(),
                        observation_kind.as_deref(),
                        scope.as_deref(),
                        limit.min(crate::observation::MAX_CANDIDATE_LIST_LIMIT),
                        &principal_name,
                        &visible_acl,
                        owner,
                    )
                    .and_then(|page| requested_candidates(page, requested))
            })
            .await
        };
        match candidates {
            Ok(candidates) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.list",
                    params.project.as_deref(),
                    None,
                    "succeeded",
                    Some(candidates.len()),
                    started,
                );
                json_output(&candidates)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.list",
                    params.project.as_deref(),
                    None,
                    "failed",
                    None,
                    started,
                );
                Err(format!("candidate list error: {error}"))
            }
        }
    }

    #[tool(
        description = "Export bounded observation candidates visible to the current principal, including lifecycle tombstones, for audit or backup."
    )]
    async fn export_memory_candidates(
        &self,
        Parameters(params): Parameters<MemoryCandidateListParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => return Err(principal_error_message(&error)),
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            return Err("authorization error: memory scope required".into());
        }
        let candidates = {
            let project = params.project.clone();
            let observation_kind = params.observation_kind;
            let scope = params.scope;
            let requested = params.limit;
            let limit = requested.unwrap_or(100);
            let principal_name = principal.name.clone();
            let visible_acl = principal.visible_acl();
            let owner = principal.is_owner();
            self.on_store(move |store| {
                store
                    .export_memory_candidates_page(
                        project.as_deref(),
                        observation_kind.as_deref(),
                        scope.as_deref(),
                        limit.min(crate::observation::MAX_CANDIDATE_EXPORT_LIMIT),
                        &principal_name,
                        &visible_acl,
                        owner,
                    )
                    .and_then(|page| requested_candidates(page, requested))
            })
            .await
        };
        match candidates {
            Ok(candidates) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.export",
                    params.project.as_deref(),
                    None,
                    "succeeded",
                    Some(candidates.len()),
                    started,
                );
                json_output(&candidates)
            }
            Err(error) => Err(format!("candidate export error: {error}")),
        }
    }

    #[tool(
        description = "Cancel a pending observation candidate without changing canonical memory."
    )]
    async fn cancel_memory_candidate(
        &self,
        Parameters(params): Parameters<MemoryCandidateIdParams>,
    ) -> ToolResult {
        self.update_memory_candidate(params.id, false).await
    }

    #[tool(
        description = "Redact a pending observation candidate while retaining an audit tombstone."
    )]
    async fn redact_memory_candidate(
        &self,
        Parameters(params): Parameters<MemoryCandidateIdParams>,
    ) -> ToolResult {
        self.update_memory_candidate(params.id, true).await
    }

    #[tool(
        description = "Classify one visible pending memory candidate against same-scope canonical memory. This is deterministic, provider-free, review-only, and never mutates canonical memory."
    )]
    async fn classify_memory_candidate(
        &self,
        Parameters(params): Parameters<MemoryCandidateIdParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => return Err(principal_error_message(&error)),
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            return Err("authorization error: memory scope required".into());
        }
        let classified = {
            let id = params.id.clone();
            let principal_name = principal.name.clone();
            let visible_acl = principal.visible_acl();
            let owner = principal.is_owner();
            self.on_store(move |store| {
                store.classify_memory_candidate(&id, &principal_name, &visible_acl, owner)
            })
            .await
        };
        match classified {
            Ok(result) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.classify",
                    None,
                    None,
                    "succeeded",
                    Some(1),
                    started,
                );
                json_output(&result)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.classify",
                    None,
                    None,
                    "failed",
                    None,
                    started,
                );
                Err(format!("candidate classification error: {error}"))
            }
        }
    }

    #[tool(
        description = "Reflect over authorized active memory and optional scoped evidence without mutating canonical memory."
    )]
    async fn reflect_memory(
        &self,
        Parameters(request): Parameters<crate::reflection::ReflectRequest>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => return Err(principal_error_message(&error)),
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            return Err("authorization error: memory scope required".into());
        }
        if request.include_evidence && !principal.has_scope(QUERY_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.memory.reflect",
                request.project.as_deref(),
                request.source.as_deref(),
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: query scope required to include evidence".into());
        }
        match crate::reflection::reflect_authorized(
            &self.store,
            &self.embedder,
            &request,
            &principal.visible_acl(),
            principal.is_owner(),
        )
        .await
        {
            Ok(response) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory.reflect",
                    request.project.as_deref(),
                    request.source.as_deref(),
                    "succeeded",
                    Some(response.metrics.memories_included),
                    started,
                );
                json_output(&response)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory.reflect",
                    request.project.as_deref(),
                    request.source.as_deref(),
                    "failed",
                    None,
                    started,
                );
                Err(format!("memory reflection error: {error}"))
            }
        }
    }

    #[tool(
        description = "Apply the versioned consolidation policy to one visible memory candidate. enabled=true permits review processing, but automatic retention remains release-gated and cannot be enabled by MCP input; explicit approval remains separate."
    )]
    async fn consolidate_memory_candidate(
        &self,
        Parameters(params): Parameters<MemoryConsolidationParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => return Err(principal_error_message(&error)),
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            return Err("authorization error: memory scope required".into());
        }
        let policy = crate::consolidation::ConsolidationPolicy {
            enabled: params.enabled,
            ..Default::default()
        };
        let consolidated = {
            let id = params.id;
            let principal_name = principal.name.clone();
            let visible_acl = principal.visible_acl();
            let owner = principal.is_owner();
            let explicit_approval = params.explicit_approval;
            self.on_store(move |store| {
                store.consolidate_memory_candidate(
                    &id,
                    &policy,
                    &principal_name,
                    &visible_acl,
                    owner,
                    explicit_approval,
                )
            })
            .await
        };
        match consolidated {
            Ok(outcome) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.consolidate",
                    None,
                    None,
                    &outcome.status,
                    Some(1),
                    started,
                );
                json_output(&outcome)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_candidate.consolidate",
                    None,
                    None,
                    "failed",
                    None,
                    started,
                );
                Err(format!("candidate consolidation error: {error}"))
            }
        }
    }

    async fn update_memory_candidate(&self, id: String, redact: bool) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => return Err(principal_error_message(&error)),
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            return Err("authorization error: memory scope required".into());
        }
        let action = if redact {
            "mcp.memory_candidate.redact"
        } else {
            "mcp.memory_candidate.cancel"
        };
        let result = {
            let id = id.clone();
            let principal_name = principal.name.clone();
            let visible_acl = principal.visible_acl();
            let owner = principal.is_owner();
            self.on_store(move |store| {
                if redact {
                    store.redact_memory_candidate_scoped(&id, &principal_name, &visible_acl, owner)
                } else {
                    store.cancel_memory_candidate_scoped(&id, &principal_name, &visible_acl, owner)
                }
            })
            .await
        };
        match result {
            Ok(true) => {
                self.audit_principal(
                    &principal,
                    action,
                    None,
                    None,
                    "succeeded",
                    Some(1),
                    started,
                );
                Ok(serde_json::json!({"id": id, "updated": true}).to_string())
            }
            Ok(false) => {
                self.audit_principal(
                    &principal,
                    action,
                    None,
                    None,
                    "not_found",
                    Some(0),
                    started,
                );
                Err("pending candidate not found".into())
            }
            Err(error) => {
                self.audit_principal(&principal, action, None, None, "failed", None, started);
                Err(format!("candidate update error: {error}"))
            }
        }
    }

    #[tool(
        description = "Recall relevant active memories from Cortana's native store with project, type, confidence, provenance, and ACL filtering."
    )]
    async fn recall(&self, Parameters(params): Parameters<MemoryRecallParams>) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.recall",
                    params.project.as_deref(),
                    None,
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.recall",
                params.project.as_deref(),
                None,
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: memory scope required".into());
        }
        if let Err(error) = validate_request(&params.query, params.project.as_deref(), None) {
            self.audit_principal(
                &principal,
                "mcp.recall",
                params.project.as_deref(),
                None,
                "invalid",
                None,
                started,
            );
            return Err(format!("invalid request: {error}"));
        }
        let recalled = {
            let query = params.query;
            let project = params.project.clone();
            let kind = params.kind;
            let content_type = params.content_type;
            let retention_tier = params.retention_tier;
            let scope = params.scope;
            let limit = params.limit.unwrap_or(10);
            let visible_acl = (!principal.is_owner()).then(|| principal.visible_acl());
            self.on_store(move |store| match visible_acl {
                None => store.recall_memories_with_axes_as_owner(
                    &query,
                    project.as_deref(),
                    kind.as_deref(),
                    content_type.as_deref(),
                    retention_tier.as_deref(),
                    scope.as_deref(),
                    limit,
                ),
                Some(visible_acl) => store.recall_memories_with_axes(
                    &query,
                    project.as_deref(),
                    kind.as_deref(),
                    content_type.as_deref(),
                    retention_tier.as_deref(),
                    scope.as_deref(),
                    limit,
                    &visible_acl,
                ),
            })
            .await
        };
        match recalled {
            Ok(memories) => {
                self.audit_principal(
                    &principal,
                    "mcp.recall",
                    params.project.as_deref(),
                    None,
                    "succeeded",
                    Some(memories.len()),
                    started,
                );
                json_output(&memories)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.recall",
                    params.project.as_deref(),
                    None,
                    "failed",
                    None,
                    started,
                );
                Err(format!("memory recall error: {error}"))
            }
        }
    }

    #[tool(
        description = "Redact one native memory while retaining a minimal tombstone for auditability."
    )]
    async fn forget(&self, Parameters(params): Parameters<MemoryForgetParams>) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.forget",
                    None,
                    None,
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.forget",
                None,
                None,
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: memory scope required".into());
        }
        let visible_acl = principal.visible_acl();
        let owner = principal.is_owner();
        // An unknown ID and one outside the principal's scope or ACL answer
        // the same way, as the HTTP route does, so the reply never confirms
        // that a foreign memory exists.
        let memory = match self.store.memory(&params.id) {
            Ok(Some(memory)) if crate::memory::forget_permitted(&memory, &visible_acl, owner) => {
                memory
            }
            Ok(found) => {
                self.audit_principal(
                    &principal,
                    "mcp.forget",
                    None,
                    None,
                    if found.is_some() {
                        "forbidden"
                    } else {
                        "not_found"
                    },
                    None,
                    started,
                );
                return Err("memory not found".into());
            }
            Err(error) => return Err(format!("memory error: {error}")),
        };
        let audit = |outcome: &str, count: Option<usize>| {
            self.audit_principal(
                &principal,
                "mcp.forget",
                Some(&memory.project),
                Some(&memory.source),
                outcome,
                count,
                started,
            );
        };
        // Already retracted (a repeat, or one that raced this call):
        // forgetting is idempotent for a principal that could see it.
        let (forgotten, already_forgotten) = {
            let id = params.id.clone();
            self.on_store(move |store| {
                let forgotten = store.forget_memory_scoped(&id, &visible_acl, owner);
                let already_forgotten = matches!(forgotten, Ok(false))
                    && store.memory(&id).ok().flatten().is_some_and(|memory| {
                        crate::memory::already_forgotten_by(&memory, &visible_acl, owner)
                    });
                (forgotten, already_forgotten)
            })
            .await
        };
        match forgotten {
            Ok(true) => {
                audit("succeeded", Some(1));
                Ok(serde_json::json!({"id": params.id, "forgotten": true}).to_string())
            }
            Ok(false) if already_forgotten => {
                audit("already_forgotten", Some(1));
                Ok(serde_json::json!({
                    "id": params.id,
                    "forgotten": true,
                    "already_forgotten": true,
                })
                .to_string())
            }
            Ok(false) => {
                audit("not_found", None);
                Err("memory not found".into())
            }
            Err(error) if crate::memory::is_authorization_error(&error) => {
                audit("forbidden", None);
                Err("memory not found".into())
            }
            Err(error) => Err(format!("memory error: {error}")),
        }
    }

    #[tool(
        description = "Export bounded native memory records visible to this principal, including redacted tombstones"
    )]
    async fn export_memory(
        &self,
        Parameters(params): Parameters<MemoryExportParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.memory_export",
                    params.project.as_deref(),
                    None,
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.memory_export",
                params.project.as_deref(),
                None,
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: memory scope required".into());
        }
        let limit = params
            .limit
            .unwrap_or(MAX_EXPORT_MEMORY_ROWS)
            .min(MAX_EXPORT_MEMORY_ROWS);
        let scan_limit = limit + usize::from(limit == MAX_EXPORT_MEMORY_ROWS);
        let exported = {
            let project = params.project.clone();
            let kind = params.kind;
            let content_type = params.content_type;
            let retention_tier = params.retention_tier;
            let scope = params.scope;
            let visible_acl = (!principal.is_owner()).then(|| principal.visible_acl());
            self.on_store(move |store| match visible_acl {
                None => store.export_memories_with_axes_as_owner(
                    project.as_deref(),
                    kind.as_deref(),
                    content_type.as_deref(),
                    retention_tier.as_deref(),
                    scope.as_deref(),
                    scan_limit,
                ),
                Some(visible_acl) => store.export_memories_with_axes(
                    project.as_deref(),
                    kind.as_deref(),
                    content_type.as_deref(),
                    retention_tier.as_deref(),
                    scope.as_deref(),
                    scan_limit,
                    &visible_acl,
                ),
            })
            .await
        };
        match exported {
            Ok(memories) => {
                let exceeds_scan_limit = memories.len() > limit;
                self.audit_principal(
                    &principal,
                    "mcp.memory_export",
                    params.project.as_deref(),
                    None,
                    if exceeds_scan_limit {
                        "truncated"
                    } else {
                        "succeeded"
                    },
                    Some(memories.len()),
                    started,
                );
                if exceeds_scan_limit {
                    return Err(truncated_tool_result(
                        "try a smaller export limit or narrower filters",
                    ));
                }
                json_output(&memories)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_export",
                    params.project.as_deref(),
                    None,
                    "failed",
                    None,
                    started,
                );
                Err(format!("memory export error: {error}"))
            }
        }
    }

    #[tool(
        description = "Inspect or export bounded provenance-bearing experiences, observations, mental models, beliefs, and memory relations. Results are derived, never canonical memory or citation authority."
    )]
    async fn inspect_memory_representations(
        &self,
        Parameters(params): Parameters<DerivedMemoryParams>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => return Err(principal_error_message(&error)),
        };
        if !principal.has_scope(MEMORY_SCOPE) {
            return Err("authorization error: memory scope required".into());
        }
        if let Err(error) = validate_scopes(params.project.as_deref(), None) {
            return Err(format!("invalid derived memory scope: {error}"));
        }
        let limit = params
            .limit
            .unwrap_or(64)
            .clamp(1, crate::derived::MAX_DERIVED_INPUTS);
        let result = {
            let project = params.project.clone();
            let visible_acl = principal.visible_acl();
            let owner = principal.is_owner();
            self.on_store(move |store| {
                crate::derived::derive_authorized_memory(
                    store,
                    project.as_deref(),
                    limit,
                    &visible_acl,
                    owner,
                )
            })
            .await
        };
        match result {
            Ok(response) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_derived.read",
                    params.project.as_deref(),
                    None,
                    "succeeded",
                    Some(response.representations.len() + response.relations.len()),
                    started,
                );
                json_output(&response)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.memory_derived.read",
                    params.project.as_deref(),
                    None,
                    "failed",
                    None,
                    started,
                );
                Err(format!("derived memory error: {error}"))
            }
        }
    }

    #[tool(
        description = "Report the versioned Cortana provider operations, transport profiles, and limits without exposing endpoints or credentials"
    )]
    async fn provider_capabilities(&self) -> ToolResult {
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => return Err(principal_error_message(&error)),
        };
        if !principal.has_scope(STATUS_SCOPE) {
            return Err("authorization error: status scope required".into());
        }
        json_output(&crate::provider::CapabilityDescriptor::current())
    }

    #[tool(
        description = "Report index health, configured source coverage, embedding identity, and persistent cache telemetry without exposing credentials"
    )]
    async fn brain_status(&self) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    "mcp.brain_status",
                    None,
                    None,
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(STATUS_SCOPE) {
            self.audit_principal(
                &principal,
                "mcp.brain_status",
                None,
                None,
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: status scope required".into());
        }
        let acl = principal.visible_acl();
        let visible_sources = self
            .configured_sources
            .iter()
            .filter(|source| acl_allows(&source.acl, &acl))
            .cloned()
            .collect::<Vec<_>>();
        // The validation files, the main statistics and the memory statistics
        // are independent reads: run them side by side.
        let configured_sources = async {
            let Some(state) = self.validation_state.clone() else {
                return visible_sources;
            };
            run_store(move || {
                let mut sources = visible_sources;
                if let Err(message) = crate::source_status::refresh_source_validations(
                    &mut sources,
                    &state.data_dir,
                    state.max_age_hours,
                    &state.fingerprints,
                ) {
                    tracing::warn!(%message, "failed to load source validation state for MCP status");
                    for source in &mut sources {
                        source.validation = None;
                    }
                }
                sources
            })
            .await
        };
        let memory = memory_stats_with_timeout(
            self.store.clone(),
            (!principal.is_owner()).then(|| acl.clone()),
            STATS_TIMEOUT,
        );
        let stats = async {
            if principal.is_owner() {
                let store = self.store.clone();
                stats_with_timeout(STATS_TIMEOUT, move || store.stats()).await
            } else {
                let store = self.store.clone();
                let stats_acl = acl.clone();
                let allowed_sync_sources = self
                    .configured_sources
                    .iter()
                    .filter(|source| acl_allows(&source.acl, &acl))
                    .map(|source| (source.source.clone(), source.project.clone()))
                    .collect::<HashSet<_>>();
                stats_with_timeout(STATS_TIMEOUT, move || {
                    store.stats_scoped(&stats_acl, &allowed_sync_sources)
                })
                .await
            }
        };
        let (stats, memory, configured_sources) = tokio::join!(stats, memory, configured_sources);
        // Zero memory counts would read as "no memories"; say they are missing,
        // as the HTTP status route does.
        let (memory, stats_warning) = match memory {
            Ok(memory) => (memory, None),
            Err(error) => {
                tracing::warn!(%error, "memory statistics are unavailable for MCP status");
                (
                    MemoryStats::default(),
                    Some(
                        "memory statistics are temporarily unavailable; memory counts are not current",
                    ),
                )
            }
        };
        match stats {
            Ok(stats) => {
                let count = usize::try_from(stats.documents).ok();
                let result = serde_json::to_string(&BrainStatus {
                    stats,
                    memory,
                    stats_warning,
                    configured_sources,
                    retrieval_fallbacks_total: self.retrieval_fallbacks.load(Ordering::Relaxed),
                });
                match result {
                    Ok(payload) => {
                        self.audit_principal(
                            &principal,
                            "mcp.brain_status",
                            None,
                            None,
                            "succeeded",
                            count,
                            started,
                        );
                        Ok(payload)
                    }
                    Err(error) => {
                        self.audit_principal(
                            &principal,
                            "mcp.brain_status",
                            None,
                            None,
                            "failed",
                            None,
                            started,
                        );
                        Err(error.to_string())
                    }
                }
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    "mcp.brain_status",
                    None,
                    None,
                    "failed",
                    None,
                    started,
                );
                Err(format!("status error: {error}"))
            }
        }
    }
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

/// The rows of a candidate page. A page that holds as many rows as the caller
/// asked for is complete; any other page cut short by the row or byte ceiling is an
/// error, because an array cannot say that rows are missing.
fn requested_candidates(
    page: crate::store::BoundedMemoryCandidates<crate::observation::ObservationCandidate>,
    requested: Option<usize>,
) -> anyhow::Result<Vec<crate::observation::ObservationCandidate>> {
    anyhow::ensure!(
        !page.truncated || requested.is_some_and(|limit| page.candidates.len() >= limit),
        "more candidates match than one response can hold; pass a smaller limit or narrow the project or scope filter"
    );
    Ok(page.candidates)
}

async fn stats_with_timeout<F>(
    timeout: Duration,
    stats: F,
) -> anyhow::Result<crate::store::StoreStats>
where
    F: FnOnce() -> anyhow::Result<crate::store::StoreStats> + Send + 'static,
{
    let task = tokio::task::spawn_blocking(stats);
    match tokio::time::timeout(timeout, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(anyhow::anyhow!("MCP stats probe worker failed: {error}")),
        Err(_) => Err(anyhow::anyhow!(
            "MCP stats probe timed out after {timeout:?}"
        )),
    }
}

async fn memory_stats_with_timeout(
    store: Store,
    principal_acl: Option<Vec<String>>,
    timeout: Duration,
) -> anyhow::Result<MemoryStats> {
    let task = tokio::task::spawn_blocking(move || match principal_acl {
        Some(acl) => store.memory_stats_scoped(&acl),
        None => store.memory_stats(),
    });
    match tokio::time::timeout(timeout, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(anyhow::anyhow!(
            "MCP memory stats probe worker failed: {error}"
        )),
        Err(_) => Err(anyhow::anyhow!(
            "MCP memory stats probe timed out after {timeout:?}"
        )),
    }
}

impl BrainServer {
    async fn domain_search(
        &self,
        action: &str,
        sources: &[String],
        params: DomainSearchParams,
        code_branch: Option<Option<&str>>,
    ) -> ToolResult {
        let started = Instant::now();
        let principal = match self.resolve_principal() {
            Ok(principal) => principal,
            Err(error) => {
                self.audit_as(
                    "mcp-unauthenticated",
                    action,
                    params.project.as_deref(),
                    None,
                    "unauthorized",
                    None,
                    started,
                );
                return Err(principal_error_message(&error));
            }
        };
        if !principal.has_scope(QUERY_SCOPE) {
            self.audit_principal(
                &principal,
                action,
                params.project.as_deref(),
                None,
                "forbidden",
                None,
                started,
            );
            return Err("authorization error: query scope required".into());
        }
        if let Err(error) = validate_request(&params.query, params.project.as_deref(), None) {
            self.audit_principal(
                &principal,
                action,
                params.project.as_deref(),
                None,
                "invalid",
                None,
                started,
            );
            return Err(format!("invalid request: {error}"));
        }
        let requested_branch = code_branch.flatten();
        if let Err(error) = validate_code_filter("branch", requested_branch, 256) {
            self.audit_principal(
                &principal,
                action,
                params.project.as_deref(),
                None,
                "invalid",
                None,
                started,
            );
            return Err(format!("invalid request: {error}"));
        }
        let scoped_store = code_branch.map(|branch| self.store.for_code_branch(branch));
        let store = scoped_store.as_ref().unwrap_or(&self.store);
        let acl = principal.visible_acl();
        match retrieval::retrieve_sources_scoped_with_reranker(
            store,
            &self.embedder,
            &params.query,
            params.project.as_deref(),
            sources,
            params.limit.unwrap_or(10).clamp(1, 50),
            &acl,
            self.retrieval_tuning,
            self.reranker.as_deref(),
        )
        .await
        {
            Ok(retrieval) => {
                if retrieval.degraded() {
                    self.retrieval_fallbacks.fetch_add(1, Ordering::Relaxed);
                }
                self.audit_principal(
                    &principal,
                    action,
                    params.project.as_deref(),
                    None,
                    if retrieval.degraded() {
                        "degraded"
                    } else {
                        "succeeded"
                    },
                    Some(retrieval.evidence.len()),
                    started,
                );
                json_output(&retrieval.evidence)
            }
            Err(error) => {
                self.audit_principal(
                    &principal,
                    action,
                    params.project.as_deref(),
                    None,
                    "failed",
                    None,
                    started,
                );
                Err(format!("retrieval error: {error}"))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_as(
        &self,
        principal: &str,
        action: &str,
        project: Option<&str>,
        source: Option<&str>,
        outcome: &str,
        count: Option<usize>,
        started: Instant,
    ) {
        if let Err(error) = self.store.record_audit(
            principal,
            action,
            project,
            source,
            outcome,
            count,
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            self.audit_max_events,
        ) {
            tracing::warn!(%error, "MCP audit write failed");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_principal(
        &self,
        principal: &Principal,
        action: &str,
        project: Option<&str>,
        source: Option<&str>,
        outcome: &str,
        count: Option<usize>,
        started: Instant,
    ) {
        if let Err(error) = self.store.record_audit_as(
            &principal.name,
            principal.user.as_deref(),
            action,
            project,
            source,
            outcome,
            count,
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            self.audit_max_events,
        ) {
            tracing::warn!(%error, "MCP audit write failed");
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for BrainServer {
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        match self
            .tool_router
            .call(ToolCallContext::new(self, request, context))
            .await?
        {
            CallToolResponse::Complete(result) => Ok(cap_tool_result(result).into()),
            response => Ok(response),
        }
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("cortana", env!("CARGO_PKG_VERSION")))
            .with_instructions(
            "Call context before answering questions about the user or their work. Use recall for durable agent memory, remember only explicit conclusions with provenance, and forget when a memory is withdrawn. Prefer search_code, search_messages, or who_knows for narrow discovery.",
        )
    }
}

pub fn tool_reference() -> serde_json::Value {
    serde_json::json!({
        "max_response_bytes": MAX_TOOL_RESULT_BYTES,
        "max_export_memory_rows": MAX_EXPORT_MEMORY_ROWS,
        "tools": BrainServer::tool_router().list_all(),
    })
}

fn truncated_tool_result(message: &str) -> String {
    serde_json::json!({
        "code": "response_too_large",
        "truncated": true,
        "max_response_bytes": MAX_TOOL_RESULT_BYTES,
        "message": message,
    })
    .to_string()
}

fn cap_tool_result(result: CallToolResult) -> CallToolResult {
    struct Budget(usize);
    impl std::io::Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(std::io::ErrorKind::FileTooLarge)?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    if serde_json::to_writer(Budget(MAX_TOOL_RESULT_BYTES), &result).is_ok() {
        return result;
    }
    CallToolResult::error(vec![ContentBlock::text(truncated_tool_result(
        "Cortana tool response exceeded its byte budget; narrow the request and retry",
    ))])
}

fn normalized_sources(sources: Vec<String>) -> Vec<String> {
    let mut sources = sources
        .into_iter()
        .map(|source| source.trim().to_string())
        .filter(|source| !source.is_empty())
        .collect::<Vec<_>>();
    sources.sort();
    sources.dedup();
    sources.truncate(32);
    sources
}

fn validate_scopes(project: Option<&str>, source: Option<&str>) -> Result<(), String> {
    for (name, value) in [("project", project), ("source", source)] {
        if value.is_some_and(|value| {
            value.is_empty()
                || value.len() > MAX_SCOPE_BYTES
                || value.chars().any(|character| character.is_control())
        }) {
            return Err(format!("{name} must contain 1 to {MAX_SCOPE_BYTES} bytes"));
        }
    }
    Ok(())
}

fn validate_request(
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
) -> Result<(), String> {
    if query.trim().is_empty() {
        return Err("query must not be empty".into());
    }
    if query.len() > retrieval::MAX_QUERY_BYTES {
        return Err(format!(
            "query exceeds {} bytes",
            retrieval::MAX_QUERY_BYTES
        ));
    }
    validate_scopes(project, source)
}

fn validate_code_filter(name: &str, value: Option<&str>, max: usize) -> Result<(), String> {
    if value.is_some_and(|value| {
        value.is_empty() || value.len() > max || value.chars().any(char::is_control)
    }) {
        return Err(format!("{name} must contain 1 to {max} bytes"));
    }
    Ok(())
}

const MAX_CODE_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

// Fields in key order, matching the sorted objects these replies used to be
// built as, without converting the results into a `serde_json::Value` first.
#[derive(Serialize)]
struct CodeSymbolToolResponse {
    contract_version: &'static str,
    corpus_revision: u64,
    correlation_id: String,
    embedding_fingerprint: String,
    results: Vec<crate::code_intelligence::SymbolSearchHit>,
}

#[derive(Serialize)]
struct CodeRelationToolResponse {
    contract_version: &'static str,
    corpus_revision: u64,
    correlation_id: String,
    embedding_fingerprint: String,
    page: crate::code_intelligence::RelationPage,
}

fn bounded_code_json(value: &impl Serialize) -> Result<String, &'static str> {
    let encoded =
        serde_json::to_string(value).map_err(|_| "code index error: query unavailable")?;
    if encoded.len() > MAX_CODE_RESPONSE_BYTES {
        return Err("code index error: response budget exceeded");
    }
    Ok(encoded)
}

/// Serialize a tool's success payload; a serialization failure is a tool error.
fn json_output(value: &impl Serialize) -> ToolResult {
    serde_json::to_string(value).map_err(|error| format!("serialization error: {error}"))
}

fn code_error(code: &str, message: &str, retryable: bool) -> String {
    serde_json::json!({
        "code": code,
        "message": message,
        "retryable": retryable,
        "contract_version": API_CONTRACT_VERSION,
        "correlation_id": uuid::Uuid::new_v4().to_string(),
    })
    .to_string()
}

fn principal_error_message(error: &anyhow::Error) -> String {
    if let Some(error) = error.downcast_ref::<RetryableRateLimit>() {
        return serde_json::json!({
            "code": "rate_limited",
            "message": "MCP request rate limit exceeded",
            "retryable": true,
            "retry_after_seconds": error.retry_after_seconds,
            "contract_version": API_CONTRACT_VERSION,
            "correlation_id": uuid::Uuid::new_v4().to_string(),
        })
        .to_string();
    }
    format!("authorization error: {error}")
}

/// How long a recorded audit row may wait in memory while the session is
/// idle. Agent hosts usually stop MCP servers with a signal rather than by
/// closing stdin, so rows still buffered at that moment would be lost.
const AUDIT_FLUSH_INTERVAL: Duration = Duration::from_secs(2);

pub async fn serve(server: BrainServer) -> anyhow::Result<()> {
    let store = server.store.clone();
    let flusher = {
        let store = store.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(AUDIT_FLUSH_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let store = store.clone();
                if let Err(error) = run_store(move || store.flush_audit()).await {
                    tracing::warn!(%error, "could not flush buffered MCP audit events");
                }
            }
        })
    };
    let served = async {
        server.serve(stdio()).await?.waiting().await?;
        anyhow::Ok(())
    }
    .await;
    flusher.abort();
    if let Err(error) = run_store(move || store.flush_audit()).await {
        tracing::warn!(%error, "could not flush buffered MCP audit events at shutdown");
    }
    served
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn principal_error_message_preserves_non_rate_limit_context() {
        let message = principal_error_message(&anyhow::anyhow!("configured token is unavailable"));
        assert_eq!(
            message,
            "authorization error: configured token is unavailable"
        );
    }

    /// Tool text whether the call succeeded or not; tests that care which
    /// assert on the `Result` directly.
    trait ToolText {
        fn text(self) -> String;
    }

    impl ToolText for ToolResult {
        fn text(self) -> String {
            self.unwrap_or_else(|error| error)
        }
    }
    use crate::auth::{ADMIN_SCOPE, AuthPolicy};
    use crate::config::{AuthTokenConfig, Config};
    use crate::embed::DeterministicEmbedder;
    use crate::model::{Document, Evidence};
    use crate::source_validation::{self, SourceValidationStatus};

    /// Mirror of the `mcp` command wiring in `main.rs`: build the safe status
    /// views for every configured source and attach persisted validation.
    fn configured_sources(config: &Config) -> Vec<ConfiguredSourceStatus> {
        let mut sources = config
            .sources
            .iter()
            .map(|source| crate::source_status::configured_source_status(config, source))
            .collect::<Vec<_>>();
        let fingerprints = crate::source_status::validation_fingerprints(config);
        crate::source_status::refresh_source_validations(
            &mut sources,
            &config.data_dir,
            config.ingestion.validation_max_age_hours,
            &fingerprints,
        )
        .expect("validation refresh");
        sources
    }

    fn write_private_fixture(path: &std::path::Path, body: &str) {
        std::fs::write(path, body).expect("write fixture");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .expect("secure fixture");
        }
    }

    #[tokio::test]
    async fn forget_is_idempotent_and_hides_memories_outside_the_principal_acl() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let remember = |project: &str, acl: &str| {
            store
                .remember(&MemoryInput {
                    kind: "semantic".into(),
                    project: project.into(),
                    title: format!("{project} memory"),
                    content: format!("A {project} fact."),
                    source: "agent".into(),
                    source_id: String::new(),
                    dedupe_key: Some(format!("test:forget-{project}")),
                    confidence: 0.9,
                    importance: 0.8,
                    acl: vec![acl.into()],
                    provenance: serde_json::json!({"test": true}),
                    supersedes_id: None,
                    valid_until: None,
                })
                .expect("memory")
        };
        let work = remember("work", "work");
        let personal = remember("personal", "personal");
        let mut config = Config::default();
        config
            .environment
            .insert("MEMORY_TOKEN".into(), "memory-secret".into());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "memory-agent".into(),
            token_env: "MEMORY_TOKEN".into(),
            scopes: vec![MEMORY_SCOPE.into()],
            acl: vec!["work".into()],
        }];
        let principal = AuthPolicy::from_config(&config)
            .expect("policy")
            .authenticate("memory-secret")
            .expect("principal");
        let server = BrainServer::new(store.clone(), embedder).with_principal(principal);
        let forget = |id: &str| server.forget(Parameters(MemoryForgetParams { id: id.into() }));

        let first: serde_json::Value =
            serde_json::from_str(&forget(&work.id).await.expect("forget")).expect("JSON");
        assert_eq!(first, serde_json::json!({"id": work.id, "forgotten": true}));
        let repeat: serde_json::Value =
            serde_json::from_str(&forget(&work.id).await.expect("repeat")).expect("JSON");
        assert_eq!(repeat["forgotten"], true);
        assert_eq!(repeat["already_forgotten"], true);

        // Foreign memories, active or retracted, answer like unknown IDs.
        let foreign = forget(&personal.id).await;
        assert_eq!(foreign, forget("no-such-memory").await);
        assert_eq!(foreign, Err("memory not found".to_string()));
        assert!(store.forget_memory(&personal.id).expect("owner forget"));
        assert_eq!(forget(&personal.id).await, foreign);
        assert!(
            store
                .memory(&work.id)
                .expect("read")
                .is_some_and(|memory| memory.status == "retracted")
        );
    }

    #[tokio::test]
    async fn configured_mcp_principal_enforces_scope_acl_and_audit_identity() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        for (source_id, acl) in [("work-note", "work"), ("personal-note", "personal")] {
            let content = format!("shared launch phrase for {source_id}");
            let vector = embedder
                .embed(std::slice::from_ref(&content))
                .await
                .expect("embedding")
                .remove(0);
            store
                .upsert(
                    &Document {
                        source: "notes".into(),
                        source_id: source_id.into(),
                        title: source_id.into(),
                        content: content.clone(),
                        uri: None,
                        updated_at: Utc::now(),
                        project: "demo".into(),
                        acl: vec![acl.into()],
                        metadata: serde_json::json!({}),
                    },
                    &[(content, vector)],
                )
                .expect("document");
        }
        let mut config = Config::default();
        config
            .environment
            .insert("WORK_TOKEN".into(), "work-secret".into());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "work-agent".into(),
            token_env: "WORK_TOKEN".into(),
            scopes: vec![QUERY_SCOPE.into()],
            acl: vec!["work".into()],
        }];
        let principal = AuthPolicy::from_config(&config)
            .expect("policy")
            .authenticate("work-secret")
            .expect("principal");
        let server = BrainServer::new(store.clone(), embedder)
            .with_principal(principal)
            .with_audit_limit(10);

        let payload = server
            .search(Parameters(SearchParams {
                query: "shared launch phrase".into(),
                project: Some("demo".into()),
                source: None,
                limit: Some(10),
            }))
            .await
            .text();
        let rows: Vec<Evidence> = serde_json::from_str(&payload).expect("search rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source_id, "work-note");
        assert_eq!(
            server.brain_status().await,
            Err("authorization error: status scope required".to_string())
        );
        let audit = store.audit_events(10).expect("audit");
        assert_eq!(audit[0].principal, "work-agent");
        assert_eq!(audit[0].action, "mcp.brain_status");
        assert_eq!(audit[1].action, "mcp.search");
        // A refused call reaches the client flagged as an error, not as text
        // that looks like a successful answer.
        let refused = rmcp::handler::server::tool::IntoCallToolResult::into_call_tool_result(
            server.brain_status().await,
        )
        .expect("tool result");
        let rmcp::model::CallToolResponse::Complete(refused) = refused else {
            panic!("expected a complete tool result");
        };
        assert_eq!(refused.is_error, Some(true));
    }

    #[tokio::test]
    async fn reloadable_mcp_principal_tracks_file_rotation_and_fails_closed() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let config_path = directory.path().join("config.toml");
        let secrets_path = directory.path().join("secrets.env");
        let mut config = Config {
            data_dir: directory.path().to_path_buf(),
            ..Config::default()
        };
        config.runtime.env_file = Some(secrets_path.clone());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "old-agent".into(),
            token_env: "MCP_TOKEN".into(),
            scopes: vec![STATUS_SCOPE.into()],
            acl: vec!["work".into()],
        }];
        std::fs::write(
            &config_path,
            toml::to_string(&config).expect("serialize config"),
        )
        .expect("write config");
        write_private_fixture(&secrets_path, "MCP_TOKEN=old-secret\n");

        let server = BrainServer::new(store.clone(), embedder)
            .with_reloadable_principal(&config_path, "MCP_TOKEN")
            .with_audit_limit(10);
        assert!(
            server
                .brain_status()
                .await
                .text()
                .contains("configured_sources")
        );
        assert_eq!(
            store.audit_events(1).expect("audit")[0].principal,
            "old-agent"
        );

        config.auth.tokens[0].principal = "replacement-agent".into();
        std::fs::write(
            &config_path,
            toml::to_string(&config).expect("serialize rotation"),
        )
        .expect("rotate config");
        write_private_fixture(&secrets_path, "MCP_TOKEN=replacement-secret\n");
        assert!(
            server
                .brain_status()
                .await
                .text()
                .contains("configured_sources")
        );
        assert_eq!(
            store.audit_events(1).expect("audit")[0].principal,
            "replacement-agent"
        );

        write_private_fixture(&secrets_path, "MCP_TOKEN=\n");
        assert!(
            server
                .brain_status()
                .await
                .is_err_and(|error| error.starts_with("authorization error:"))
        );
        assert_eq!(
            store.audit_events(1).expect("audit")[0].principal,
            "mcp-unauthenticated"
        );
    }

    #[tokio::test]
    async fn reloadable_mcp_rate_limit_is_retryable_and_tracks_config_changes() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let config_path = directory.path().join("config.toml");
        let secrets_path = directory.path().join("secrets.env");
        let mut config = Config {
            data_dir: directory.path().to_path_buf(),
            ..Config::default()
        };
        config.runtime.env_file = Some(secrets_path.clone());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "rate-limited-agent".into(),
            token_env: "MCP_TOKEN".into(),
            scopes: vec![STATUS_SCOPE.into()],
            acl: vec!["work".into()],
        }];
        config.auth.rate_limit.requests_per_minute = 60;
        config.auth.rate_limit.burst = 1;
        std::fs::write(
            &config_path,
            toml::to_string(&config).expect("serialize config"),
        )
        .expect("write config");
        write_private_fixture(&secrets_path, "MCP_TOKEN=stable-secret\n");

        let server = BrainServer::new(store, embedder)
            .with_reloadable_principal(&config_path, "MCP_TOKEN")
            .with_rate_limit(config.auth.rate_limit.clone())
            .expect("rate limiter");
        assert!(
            server
                .brain_status()
                .await
                .text()
                .contains("configured_sources")
        );

        let limited = server.brain_status().await;
        let error = limited.as_ref().expect_err("second call is rate limited");
        let response: serde_json::Value = serde_json::from_str(error).expect("retry contract");
        assert_eq!(response["code"], "rate_limited");
        assert_eq!(response["retryable"], true);
        assert_eq!(response["retry_after_seconds"], 1);
        let tool = rmcp::handler::server::tool::IntoCallToolResult::into_call_tool_result(limited)
            .expect("MCP result");
        let rmcp::model::CallToolResponse::Complete(tool) = tool else {
            panic!("expected complete tool response");
        };
        assert_eq!(tool.is_error, Some(true));

        config.auth.rate_limit.burst = 2;
        std::fs::write(
            &config_path,
            toml::to_string(&config).expect("serialize reloaded config"),
        )
        .expect("write rate-limit update");
        assert!(
            server
                .brain_status()
                .await
                .text()
                .contains("configured_sources")
        );
    }

    #[tokio::test]
    async fn admin_mcp_principal_with_named_acl_can_access_records_outside_acl_scope() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        for (source_id, acl) in [("work-note", "work"), ("personal-note", "personal")] {
            let content = format!("shared launch phrase for {source_id}");
            let vector = embedder
                .embed(std::slice::from_ref(&content))
                .await
                .expect("embedding")
                .remove(0);
            store
                .upsert(
                    &Document {
                        source: "notes".into(),
                        source_id: source_id.into(),
                        title: source_id.into(),
                        content: content.clone(),
                        uri: None,
                        updated_at: Utc::now(),
                        project: "demo".into(),
                        acl: vec![acl.into()],
                        metadata: serde_json::json!({}),
                    },
                    &[(content, vector)],
                )
                .expect("document");
        }
        store
            .remember(&MemoryInput {
                kind: "semantic".into(),
                project: "demo".into(),
                title: "Launch memory".into(),
                content: "The shared launch phrase is approved for work.".into(),
                source: "agent".into(),
                source_id: String::new(),
                dedupe_key: Some("test:admin-launch-memory".into()),
                confidence: 0.9,
                importance: 0.8,
                acl: vec!["work".into()],
                provenance: serde_json::json!({"test":true}),
                supersedes_id: None,
                valid_until: None,
            })
            .expect("memory");
        let mut config = Config::default();
        config
            .environment
            .insert("WORK_TOKEN".into(), "work-secret".into());
        config
            .environment
            .insert("ADMIN_TOKEN".into(), "admin-secret".into());
        config.auth.tokens = vec![
            AuthTokenConfig {
                principal: "work-agent".into(),
                token_env: "WORK_TOKEN".into(),
                scopes: vec![QUERY_SCOPE.into()],
                acl: vec!["work".into()],
            },
            AuthTokenConfig {
                principal: "admin-agent".into(),
                token_env: "ADMIN_TOKEN".into(),
                scopes: vec![QUERY_SCOPE.into(), ADMIN_SCOPE.into(), MEMORY_SCOPE.into()],
                acl: vec!["work".into()],
            },
        ];
        let work_principal = AuthPolicy::from_config(&config)
            .expect("policy")
            .authenticate("work-secret")
            .expect("work principal");
        let admin_principal = AuthPolicy::from_config(&config)
            .expect("policy")
            .authenticate("admin-secret")
            .expect("admin principal");

        let work_server =
            BrainServer::new(store.clone(), embedder.clone()).with_principal(work_principal);
        let admin_server = BrainServer::new(store, embedder).with_principal(admin_principal);

        let work_rows: Vec<Evidence> = serde_json::from_str(
            &work_server
                .search(Parameters(SearchParams {
                    query: "shared launch phrase".into(),
                    project: Some("demo".into()),
                    source: None,
                    limit: Some(10),
                }))
                .await
                .text(),
        )
        .expect("work rows");
        assert_eq!(work_rows.len(), 1);
        assert_eq!(work_rows[0].source_id, "work-note");

        let admin_rows: Vec<Evidence> = serde_json::from_str(
            &admin_server
                .search(Parameters(SearchParams {
                    query: "shared launch phrase".into(),
                    project: Some("demo".into()),
                    source: None,
                    limit: Some(10),
                }))
                .await
                .text(),
        )
        .expect("admin rows");
        assert_eq!(admin_rows.len(), 2);
        let admin_ids = admin_rows
            .iter()
            .map(|evidence| evidence.source_id.as_str())
            .collect::<std::collections::HashSet<_>>();
        assert!(admin_ids.contains("work-note"));
        assert!(admin_ids.contains("personal-note"));

        let work_context: serde_json::Value = serde_json::from_str(
            &work_server
                .context(Parameters(ContextParams {
                    query: "shared launch phrase".into(),
                    project: Some("demo".into()),
                    source: None,
                    limit: Some(10),
                    max_tokens: Some(1024),
                }))
                .await
                .text(),
        )
        .expect("work context");
        assert_eq!(work_context["evidence"].as_array().map(Vec::len), Some(1));
        assert!(work_context.get("memories").is_none());

        assert_eq!(
            work_server
                .recall(Parameters(MemoryRecallParams {
                    query: "shared launch phrase".into(),
                    project: Some("demo".into()),
                    kind: None,
                    content_type: None,
                    retention_tier: None,
                    scope: None,
                    limit: Some(10),
                }))
                .await,
            Err("authorization error: memory scope required".to_string())
        );

        let admin_context: serde_json::Value = serde_json::from_str(
            &admin_server
                .context(Parameters(ContextParams {
                    query: "shared launch phrase".into(),
                    project: Some("demo".into()),
                    source: None,
                    limit: Some(10),
                    max_tokens: Some(1024),
                }))
                .await
                .text(),
        )
        .expect("admin context");
        assert_eq!(admin_context["evidence"].as_array().map(Vec::len), Some(2));
        assert_eq!(admin_context["memories"].as_array().map(Vec::len), Some(1));

        let admin_memories: Vec<crate::memory::MemorySearchResult> = serde_json::from_str(
            &admin_server
                .recall(Parameters(MemoryRecallParams {
                    query: "shared launch phrase".into(),
                    project: Some("demo".into()),
                    kind: None,
                    content_type: None,
                    retention_tier: None,
                    scope: None,
                    limit: Some(10),
                }))
                .await
                .text(),
        )
        .expect("admin memory recall");
        assert_eq!(admin_memories.len(), 1);
    }

    #[tokio::test]
    async fn task_specific_tools_search_only_configured_source_groups() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        for (source, source_id, content) in [
            ("code-index", "repository", "shared symbol implementation"),
            ("code-index", "feature", "shared symbol implementation"),
            ("slack-work", "thread", "Avery knows the cache architecture"),
            ("notes", "private-note", "shared symbol personal reminder"),
        ] {
            let content = content.to_string();
            let vector = embedder
                .embed(std::slice::from_ref(&content))
                .await
                .expect("embedding")
                .remove(0);
            store
                .upsert(
                    &Document {
                        source: source.into(),
                        source_id: source_id.into(),
                        title: source_id.into(),
                        content: content.clone(),
                        uri: None,
                        updated_at: Utc::now(),
                        project: "demo".into(),
                        acl: Vec::new(),
                        metadata: if source_id == "feature" {
                            serde_json::json!({"code": {"branch": "feature/a", "default_branch": "main"}})
                        } else {
                            serde_json::json!({})
                        },
                    },
                    &[(content, vector)],
                )
                .expect("document");
        }
        let server = BrainServer::new(store.clone(), embedder).with_source_groups(
            vec!["code-index".into(), "code-index".into(), String::new()],
            vec!["slack-work".into()],
        );

        let code: Vec<Evidence> = serde_json::from_str(
            &server
                .search_code(Parameters(CodeSearchParams {
                    branch: None,
                    query: "shared symbol".into(),
                    project: Some("demo".into()),
                    limit: Some(10),
                }))
                .await
                .text(),
        )
        .expect("code evidence");
        assert_eq!(code.len(), 1);
        assert_eq!(code[0].source, "code-index");

        let feature: Vec<Evidence> = serde_json::from_str(
            &server
                .search_code(Parameters(CodeSearchParams {
                    branch: Some("feature/a".into()),
                    query: "shared symbol".into(),
                    project: Some("demo".into()),
                    limit: Some(1),
                }))
                .await
                .text(),
        )
        .expect("feature evidence");
        assert_eq!(feature.len(), 1);
        assert_eq!(feature[0].source_id, "feature");

        let people: Vec<Evidence> = serde_json::from_str(
            &server
                .who_knows(Parameters(DomainSearchParams {
                    query: "cache architecture".into(),
                    project: Some("demo".into()),
                    limit: Some(10),
                }))
                .await
                .text(),
        )
        .expect("expertise evidence");
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].source, "slack-work");
        assert!(people[0].content.contains("Avery"));

        let audit = store.audit_events(10).expect("audit");
        assert_eq!(audit[0].action, "mcp.who_knows");
        assert_eq!(audit[1].action, "mcp.search_code");
    }

    #[tokio::test]
    async fn code_tools_enforce_acl_filters_audit_and_shared_row_cap() {
        fn object(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
            value.as_object().expect("JSON object").clone()
        }

        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let functions = (0..60)
            .map(|index| format!("pub fn symbol_{index}() {{}}"))
            .collect::<Vec<_>>()
            .join("\n");
        let content = format!("use dependency;\npub fn target() {{ symbol_0(); }}\n{functions}");
        for (source_id, repository_id, acl) in [
            ("repo:src/lib.rs", "repo", "work"),
            ("private:src/lib.rs", "private", "personal"),
        ] {
            store
                .upsert(
                    &Document {
                        source: "code".into(),
                        source_id: source_id.into(),
                        title: "src/lib.rs".into(),
                        content: content.clone(),
                        uri: None,
                        updated_at: Utc::now(),
                        project: "demo".into(),
                        acl: vec![acl.into()],
                        metadata: serde_json::json!({"code": {
                            "repository_id": repository_id,
                            "revision": "abc:main:committed"
                        }}),
                    },
                    &[(content.clone(), vec![1.0; 16])],
                )
                .expect("code document");
        }
        let mut config = Config::default();
        config
            .environment
            .insert("WORK_TOKEN".into(), "work-secret".into());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "work-agent".into(),
            token_env: "WORK_TOKEN".into(),
            scopes: vec![QUERY_SCOPE.into()],
            acl: vec!["work".into()],
        }];
        let principal = AuthPolicy::from_config(&config)
            .expect("policy")
            .authenticate("work-secret")
            .expect("principal");
        let server = BrainServer::new(store.clone(), embedder).with_principal(principal);

        let capped_value: serde_json::Value = serde_json::from_str(
            &server
                .lookup_symbol(Parameters(CodeSymbolToolParams(object(
                    serde_json::json!({
                        "query": "fn",
                        "project": "demo",
                        "repository_id": "repo",
                        "revision": "abc:main:committed",
                        "language": "rust",
                        "file": "repo:src/lib.rs",
                        "limit": 100,
                    }),
                ))))
                .await
                .text(),
        )
        .expect("symbol results");
        assert_eq!(capped_value["contract_version"], API_CONTRACT_VERSION);
        let capped: Vec<crate::code_intelligence::SymbolSearchHit> =
            serde_json::from_value(capped_value["results"].clone()).expect("symbol result rows");
        assert_eq!(capped.len(), retrieval::MAX_RESULT_LIMIT);
        assert!(
            capped
                .iter()
                .all(|hit| hit.symbol.repository_id.as_deref() == Some("repo"))
        );

        let target_value: serde_json::Value = serde_json::from_str(
            &server
                .lookup_symbol(Parameters(CodeSymbolToolParams(object(
                    serde_json::json!({
                        "query": "target",
                        "project": "demo",
                        "repository_id": "repo",
                        "limit": 10,
                    }),
                ))))
                .await
                .text(),
        )
        .expect("target result");
        let target: Vec<crate::code_intelligence::SymbolSearchHit> =
            serde_json::from_value(target_value["results"].clone()).expect("target rows");
        assert_eq!(target.len(), 1, "hidden duplicate must remain ACL-filtered");
        let page_value: serde_json::Value = serde_json::from_str(
            &server
                .code_relations(Parameters(CodeRelationToolParams(object(
                    serde_json::json!({
                        "symbol_id": target[0].symbol.id.clone(),
                        "project": "demo",
                        "limit": 100,
                    }),
                ))))
                .await
                .text(),
        )
        .expect("relation page");
        let page: crate::code_intelligence::RelationPage =
            serde_json::from_value(page_value["page"].clone()).expect("relation rows");
        assert!(!page.relations.is_empty());
        assert!(page.relations.len() <= retrieval::MAX_RESULT_LIMIT);
        let audit = store.audit_events(10).expect("audit");
        assert!(
            audit
                .iter()
                .any(|event| event.action == "mcp.lookup_symbol")
        );
        assert!(
            audit
                .iter()
                .any(|event| event.action == "mcp.code_relations")
        );

        let invalid: serde_json::Value = serde_json::from_str(
            &server
                .lookup_symbol(Parameters(CodeSymbolToolParams(object(
                    serde_json::json!({
                        "query": 42,
                        "unexpected": true,
                    }),
                ))))
                .await
                .text(),
        )
        .expect("structured invalid tool response");
        assert_eq!(invalid["code"], "invalid_request");
        assert!(invalid["correlation_id"].as_str().is_some());
        let oversized_project: serde_json::Value = serde_json::from_str(
            &server
                .code_relations(Parameters(CodeRelationToolParams(object(
                    serde_json::json!({
                        "symbol_id": target[0].symbol.id.clone(),
                        "project": "x".repeat(MAX_SCOPE_BYTES + 1),
                    }),
                ))))
                .await
                .text(),
        )
        .expect("structured oversized project response");
        assert_eq!(oversized_project["code"], "invalid_request");
    }

    #[tokio::test]
    async fn brain_status_reports_configured_sources_without_credentials() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let mut config: Config = toml::from_str(
            r#"
            [[sources]]
            name = "personal-gmail"
            kind = "gmail"
            enabled = false
            project = "personal"
            acl = ["personal"]
            "#,
        )
        .expect("configuration");
        config.data_dir = directory.path().to_path_buf();
        let server =
            BrainServer::new(store, embedder).with_configured_sources(configured_sources(&config));

        let status: serde_json::Value =
            serde_json::from_str(&server.brain_status().await.text()).expect("status JSON");
        assert_eq!(status["configured_sources"][0]["name"], "personal-gmail");
        assert_eq!(status["configured_sources"][0]["enabled"], false);
        assert_eq!(
            status["configured_sources"][0]["authorization"]["method"],
            "google_oauth"
        );
        assert_eq!(
            status["configured_sources"][0]["authorization"]["authorized"],
            false
        );
        assert_eq!(
            status["configured_sources"][0]["authorization"]["setup_required"],
            true
        );
        assert!(status["configured_sources"][0].get("token").is_none());
        assert!(status["configured_sources"][0]["validation"].is_null());
        assert!(status.get("sources").is_some());
    }

    #[tokio::test]
    async fn brain_status_filters_configured_sources_by_principal_acl() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let mut config: Config = toml::from_str(
            r#"
            [[sources]]
            name = "work-drive"
            kind = "google-drive"
            project = "work"
            enabled = true
            acl = ["work"]

            [[sources]]
            name = "personal-notes"
            kind = "apple-notes"
            project = "personal"
            enabled = true
            acl = ["personal"]

            [[sources]]
            name = "public-reference"
            kind = "filesystem"
            project = "reference"
            enabled = true
            "#,
        )
        .expect("configuration");
        config.data_dir = directory.path().to_path_buf();
        config
            .environment
            .insert("WORK_TOKEN".into(), "work-secret".into());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "work-agent".into(),
            token_env: "WORK_TOKEN".into(),
            scopes: vec![STATUS_SCOPE.into()],
            acl: vec!["work".into()],
        }];
        store
            .remember(&MemoryInput {
                kind: "semantic".into(),
                project: "work".into(),
                title: "Work status memory".into(),
                content: "Work status context.".into(),
                source: "agent".into(),
                source_id: "work-status-memory".into(),
                dedupe_key: None,
                confidence: 0.8,
                importance: 0.7,
                acl: vec!["work".into()],
                provenance: serde_json::json!({"test":true}),
                supersedes_id: None,
                valid_until: None,
            })
            .expect("work memory");
        store
            .remember(&MemoryInput {
                kind: "semantic".into(),
                project: "personal".into(),
                title: "Personal status memory".into(),
                content: "Personal status context.".into(),
                source: "agent".into(),
                source_id: "personal-status-memory".into(),
                dedupe_key: None,
                confidence: 0.8,
                importance: 0.7,
                acl: vec!["personal".into()],
                provenance: serde_json::json!({"test":true}),
                supersedes_id: None,
                valid_until: None,
            })
            .expect("personal memory");
        let principal = AuthPolicy::from_config(&config)
            .expect("policy")
            .authenticate("work-secret")
            .expect("principal");
        let server = BrainServer::new(store, embedder)
            .with_principal(principal)
            .with_configured_sources(configured_sources(&config));

        let status: serde_json::Value =
            serde_json::from_str(&server.brain_status().await.text()).expect("status JSON");
        let names = status["configured_sources"]
            .as_array()
            .expect("configured sources")
            .iter()
            .filter_map(|source| source["name"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["work-drive"]);
        assert_eq!(status["memory"]["active"], 1);
        assert_eq!(status["memory"]["total"], 1);
    }

    #[tokio::test]
    async fn admin_brain_status_includes_configured_sources_outside_named_acl() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let mut config: Config = toml::from_str(
            r#"
            [[sources]]
            name = "work-drive"
            kind = "google-drive"
            project = "work"
            enabled = true
            acl = ["work"]

            [[sources]]
            name = "personal-notes"
            kind = "apple-notes"
            project = "personal"
            enabled = true
            acl = ["personal"]
            "#,
        )
        .expect("configuration");
        config.data_dir = directory.path().to_path_buf();
        config
            .environment
            .insert("ADMIN_TOKEN".into(), "admin-secret".into());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "admin-agent".into(),
            token_env: "ADMIN_TOKEN".into(),
            scopes: vec![ADMIN_SCOPE.into(), STATUS_SCOPE.into()],
            acl: vec!["work".into()],
        }];
        let principal = AuthPolicy::from_config(&config)
            .expect("policy")
            .authenticate("admin-secret")
            .expect("principal");
        let server = BrainServer::new(store, embedder)
            .with_principal(principal)
            .with_configured_sources(configured_sources(&config));

        let status: serde_json::Value =
            serde_json::from_str(&server.brain_status().await.text()).expect("status JSON");
        let names = status["configured_sources"]
            .as_array()
            .expect("configured sources")
            .iter()
            .filter_map(|source| source["name"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["work-drive", "personal-notes"]);
    }

    #[tokio::test]
    async fn brain_status_reports_authorization_and_validation_status_for_configured_sources() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let token_path = directory.path().join("google-token.json");
        write_private_fixture(
            &token_path,
            "{\"refresh_token\":\"refresh\",\"client_id\":\"client\"}",
        );
        let toml_path = |path: &std::path::Path| {
            toml::Value::String(path.to_str().expect("UTF-8 fixture path").into())
        };
        let mut config: Config = toml::from_str(&format!(
            r#"
            [ingestion]
            validation_max_age_hours = 24

            [[sources]]
            name = "gmail"
            kind = "google-drive"
            enabled = true
            project = "work"
            token = {token_path_display}
            acl = ["work"]

            [[sources]]
            name = "calendar"
            kind = "google-calendar"
            enabled = true
            project = "work"
            acl = ["work"]

            [[sources]]
            name = "slack"
            kind = "slack"
            enabled = true
            project = "work"
            token_env = "SLACK_TOKEN"
            acl = ["work"]

            [[sources]]
            name = "discord"
            kind = "discord"
            enabled = true
            project = "work"
            token = {discord_token}
            oauth_client = {discord_client}
            acl = ["work"]
            "#,
            token_path_display = toml_path(&token_path),
            discord_token = toml_path(&directory.path().join("discord-rpc-token.json")),
            discord_client = toml_path(&directory.path().join("discord-rpc-client.json")),
        ))
        .expect("configuration");
        config.data_dir = directory.path().to_path_buf();
        config
            .environment
            .insert("SLACK_TOKEN".into(), "present".into());

        let gmail = config
            .sources
            .iter()
            .find(|source| source.name == "gmail")
            .expect("gmail source");
        let slack = config
            .sources
            .iter()
            .find(|source| source.name == "slack")
            .expect("slack source");
        source_validation::record(
            &config.data_dir,
            SourceValidationStatus {
                source: "gmail".into(),
                project: "work".into(),
                kind: "google-drive".into(),
                status: "succeeded".into(),
                validated_at: chrono::Utc::now() - chrono::Duration::hours(1),
                documents: Some(12),
                bytes: Some(2048),
                secret_paths_skipped: None,
                max_documents: 25,
                max_bytes: 4096,
                max_seconds: 60,
                configuration_fingerprint: Some(
                    source_validation::configuration_fingerprint(gmail).expect("fingerprint"),
                ),
                complete: None,
                error: None,
            },
        )
        .expect("gmail validation");
        source_validation::record(
            &config.data_dir,
            SourceValidationStatus {
                source: "slack".into(),
                project: "work".into(),
                kind: "slack".into(),
                status: "failed".into(),
                validated_at: chrono::Utc::now(),
                documents: None,
                bytes: None,
                secret_paths_skipped: None,
                max_documents: 25,
                max_bytes: 4096,
                max_seconds: 60,
                configuration_fingerprint: Some(
                    source_validation::configuration_fingerprint(slack).expect("fingerprint"),
                ),
                complete: None,
                error: Some("connector returned 403 Forbidden with Bearer super-secret".into()),
            },
        )
        .expect("slack validation");

        let server =
            BrainServer::new(store, embedder).with_configured_sources(configured_sources(&config));
        let text = server.brain_status().await.text();
        let status: serde_json::Value = serde_json::from_str(&text).expect("status JSON");
        let configured = status["configured_sources"].as_array().expect("sources");

        let gmail_status = configured
            .iter()
            .find(|source| source["name"] == "gmail")
            .expect("gmail status");
        assert_eq!(gmail_status["authorization"]["method"], "google_oauth");
        assert_eq!(gmail_status["authorization"]["authorized"], true);
        assert_eq!(gmail_status["authorization"]["setup_required"], false);
        assert_eq!(gmail_status["validation"]["status"], "succeeded");
        assert_eq!(gmail_status["validation"]["documents"], 12);
        assert_eq!(gmail_status["validation"]["fresh"], true);
        assert!(gmail_status["validation"]["error"].is_null());

        let calendar_status = configured
            .iter()
            .find(|source| source["name"] == "calendar")
            .expect("calendar status");
        assert_eq!(calendar_status["authorization"]["method"], "google_oauth");
        assert_eq!(calendar_status["authorization"]["authorized"], false);
        assert_eq!(calendar_status["authorization"]["setup_required"], true);
        assert!(calendar_status["validation"].is_null());

        let slack_status = configured
            .iter()
            .find(|source| source["name"] == "slack")
            .expect("slack status");
        assert_eq!(slack_status["authorization"]["method"], "token");
        assert_eq!(slack_status["authorization"]["authorized"], true);
        assert_eq!(slack_status["authorization"]["setup_required"], false);
        assert_eq!(slack_status["validation"]["status"], "failed");
        assert_eq!(
            slack_status["validation"]["error"],
            "source validation failed"
        );
        assert_eq!(
            slack_status["validation"]["error_category"],
            "authorization"
        );

        let discord_status = configured
            .iter()
            .find(|source| source["name"] == "discord")
            .expect("discord status");
        assert_eq!(discord_status["authorization"]["method"], "discord_rpc");
        assert_eq!(discord_status["authorization"]["authorized"], false);
        assert_eq!(discord_status["authorization"]["setup_required"], true);
        assert!(discord_status["validation"].is_null());

        // Secret redaction: no environment variable names, token values,
        // credential paths, or raw connector diagnostics reach the agent.
        assert!(!text.contains("SLACK_TOKEN"));
        assert!(!text.contains("DISCORD_TOKEN"));
        assert!(!text.contains("super-secret"));
        assert!(!text.contains("403 Forbidden"));
        assert!(!text.contains("Bearer"));
        assert!(!text.contains(token_path.to_string_lossy().as_ref()));
    }

    #[tokio::test]
    async fn brain_status_validation_status_respects_freshness_and_configuration_fingerprint() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let mut config: Config = toml::from_str(
            r#"
            [ingestion]
            validation_max_age_hours = 24

            [[sources]]
            name = "drive"
            kind = "google-drive"
            enabled = true
            project = "work"
            acl = ["work"]
            "#,
        )
        .expect("configuration");
        config.data_dir = directory.path().to_path_buf();
        let source = config.sources.first().expect("configured source");
        let fingerprint =
            source_validation::configuration_fingerprint(source).expect("validation fingerprint");
        source_validation::record(
            &config.data_dir,
            SourceValidationStatus {
                source: "drive".into(),
                project: "work".into(),
                kind: "google-drive".into(),
                status: "succeeded".into(),
                validated_at: chrono::Utc::now() - chrono::Duration::hours(200),
                documents: Some(1),
                bytes: Some(1),
                secret_paths_skipped: None,
                max_documents: 25,
                max_bytes: 1024,
                max_seconds: 60,
                configuration_fingerprint: Some(fingerprint.clone()),
                complete: None,
                error: None,
            },
        )
        .expect("stale validation");

        let status: serde_json::Value = serde_json::from_str(
            &BrainServer::new(store.clone(), embedder.clone())
                .with_configured_sources(configured_sources(&config))
                .brain_status()
                .await
                .text(),
        )
        .expect("status JSON");
        let validation = &status["configured_sources"][0]["validation"];
        assert_eq!(validation["status"], "succeeded");
        assert_eq!(validation["fresh"], false);
        assert!(
            validation["age_seconds"]
                .as_u64()
                .is_some_and(|age| age >= 200 * 3_600)
        );

        source_validation::record(
            &config.data_dir,
            SourceValidationStatus {
                source: "drive".into(),
                project: "work".into(),
                kind: "google-drive".into(),
                status: "succeeded".into(),
                validated_at: chrono::Utc::now() - chrono::Duration::hours(1),
                documents: Some(1),
                bytes: Some(1),
                secret_paths_skipped: None,
                max_documents: 25,
                max_bytes: 1024,
                max_seconds: 60,
                configuration_fingerprint: Some(fingerprint.clone()),
                complete: None,
                error: None,
            },
        )
        .expect("fresh validation");
        let status: serde_json::Value = serde_json::from_str(
            &BrainServer::new(store.clone(), embedder.clone())
                .with_configured_sources(configured_sources(&config))
                .brain_status()
                .await
                .text(),
        )
        .expect("status JSON");
        assert_eq!(status["configured_sources"][0]["validation"]["fresh"], true);

        // A long-running server re-reads the validation state on every call
        // instead of reporting what it saw when it started.
        let long_running = BrainServer::new(store.clone(), embedder.clone())
            .with_configured_sources(configured_sources(&config))
            .with_validation_state(
                config.data_dir.clone(),
                config.ingestion.validation_max_age_hours,
                crate::source_status::validation_fingerprints(&config),
            );
        source_validation::record(
            &config.data_dir,
            SourceValidationStatus {
                source: "drive".into(),
                project: "work".into(),
                kind: "google-drive".into(),
                status: "failed".into(),
                validated_at: chrono::Utc::now(),
                documents: None,
                bytes: None,
                secret_paths_skipped: None,
                max_documents: 25,
                max_bytes: 1024,
                max_seconds: 60,
                configuration_fingerprint: Some(fingerprint.clone()),
                complete: None,
                error: Some("authorization expired".into()),
            },
        )
        .expect("newer validation");
        let status: serde_json::Value =
            serde_json::from_str(&long_running.brain_status().await.text()).expect("status JSON");
        assert_eq!(
            status["configured_sources"][0]["validation"]["status"],
            "failed"
        );

        // A configuration change invalidates the persisted fingerprint, so the
        // validation disappears even though the record is fresh.
        config.sources[0].query = Some("from:changed".into());
        let status: serde_json::Value = serde_json::from_str(
            &BrainServer::new(store, embedder)
                .with_configured_sources(configured_sources(&config))
                .brain_status()
                .await
                .text(),
        )
        .expect("status JSON");
        assert!(status["configured_sources"][0]["validation"].is_null());
    }

    #[test]
    fn mcp_scope_filters_are_explicitly_bounded() {
        assert!(validate_scopes(Some("work"), None).is_ok());
        assert!(validate_scopes(Some(""), None).is_err());
        assert!(validate_scopes(None, Some(&"x".repeat(MAX_SCOPE_BYTES + 1))).is_err());
        assert!(validate_scopes(Some("work\u{0000}personal"), None).is_err());
        assert!(
            serde_json::from_str::<SearchParams>(r#"{"query":"work","unexpected":"field"}"#)
                .is_err()
        );
    }

    #[test]
    fn mcp_requests_reject_empty_and_oversized_queries() {
        assert_eq!(
            validate_request(" \n\t", None, None).expect_err("blank query"),
            "query must not be empty"
        );
        assert!(
            validate_request(&"x".repeat(retrieval::MAX_QUERY_BYTES + 1), None, None)
                .expect_err("oversized query")
                .contains("query exceeds")
        );
        assert!(validate_request("work", Some("engineering"), Some("notes")).is_ok());
    }

    #[test]
    fn mcp_code_responses_fail_closed_at_the_aggregate_byte_budget() {
        let oversized = serde_json::json!({
            "results": ["x".repeat(MAX_CODE_RESPONSE_BYTES)],
        });
        assert_eq!(
            bounded_code_json(&oversized).expect_err("oversized response"),
            "code index error: response budget exceeded"
        );
    }

    fn scoped_principal(scopes: &[&str]) -> Principal {
        let mut config = Config::default();
        config
            .environment
            .insert("SCOPED_TOKEN".into(), "scoped-secret".into());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "scoped-agent".into(),
            token_env: "SCOPED_TOKEN".into(),
            scopes: scopes.iter().map(ToString::to_string).collect(),
            acl: vec!["work".into()],
        }];
        AuthPolicy::from_config(&config)
            .expect("policy")
            .authenticate("scoped-secret")
            .expect("principal")
    }

    fn scoped_server(directory: &std::path::Path, scopes: &[&str]) -> BrainServer {
        let store = Store::open(&directory.join("store.sqlite3")).expect("store");
        BrainServer::new(store, Arc::new(DeterministicEmbedder::new(16)))
            .with_principal(scoped_principal(scopes))
    }

    #[test]
    fn the_server_introduces_itself_as_cortana() {
        let directory = tempdir().expect("temporary directory");
        let info = scoped_server(directory.path(), &[QUERY_SCOPE]).get_info();
        assert_eq!(info.server_info.name, "cortana");
        assert_eq!(info.server_info.version, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn code_tool_schemas_require_the_arguments_the_tools_require() {
        for (tool, argument) in [("lookup_symbol", "query"), ("code_relations", "symbol_id")] {
            let schema = BrainServer::tool_router()
                .list_all()
                .into_iter()
                .find(|candidate| candidate.name == tool)
                .map(|tool| serde_json::to_value(&*tool.input_schema).expect("schema"))
                .expect("tool");
            assert_eq!(
                schema["required"],
                serde_json::json!([argument]),
                "{tool} rejects a call without {argument}"
            );
        }
    }

    #[tokio::test]
    async fn rate_limited_code_tools_say_when_to_retry() {
        let directory = tempdir().expect("temporary directory");
        let server = scoped_server(directory.path(), &[QUERY_SCOPE])
            .with_rate_limit(crate::config::AuthRateLimitConfig {
                requests_per_minute: 60,
                burst: 1,
                ..Default::default()
            })
            .expect("rate limiter");
        // The first call spends the only token in the bucket.
        let arguments = |value: serde_json::Value| value.as_object().expect("object").clone();
        server
            .lookup_symbol(Parameters(CodeSymbolToolParams(arguments(
                serde_json::json!({"query": "target"}),
            ))))
            .await
            .expect("first call");
        let lookup = server
            .lookup_symbol(Parameters(CodeSymbolToolParams(arguments(
                serde_json::json!({"query": "target"}),
            ))))
            .await;
        let relations = server
            .code_relations(Parameters(CodeRelationToolParams(arguments(
                serde_json::json!({"symbol_id": "target"}),
            ))))
            .await;
        for limited in [lookup, relations] {
            let error: serde_json::Value =
                serde_json::from_str(&limited.expect_err("rate limited")).expect("JSON error");
            assert_eq!(error["code"], "rate_limited", "{error}");
            assert_eq!(error["retryable"], true);
            assert!(error["retry_after_seconds"].as_u64().is_some());
        }
    }

    #[tokio::test]
    async fn candidate_tools_return_the_newest_rows_up_to_the_requested_limit() {
        let directory = tempdir().expect("temporary directory");
        let server = scoped_server(directory.path(), &[MEMORY_SCOPE]);
        for index in 0..3 {
            server
                .propose_memory_candidate(Parameters(MemoryCandidateParams {
                    observation_kind: "evidence-backed".into(),
                    content_type: "semantic".into(),
                    retention_tier: "working".into(),
                    scope: "workspace".into(),
                    project: "work".into(),
                    title: format!("Candidate {index}"),
                    content: "Review this bounded candidate".into(),
                    source: "mcp-test".into(),
                    source_id: format!("candidate-{index}"),
                    dedupe_key: None,
                    confidence: 0.8,
                    importance: 0.5,
                    sensitivity: "normal".into(),
                    acl: None,
                    provenance: std::collections::BTreeMap::new(),
                    expires_at: (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                }))
                .await
                .expect("proposal");
        }
        let params = |limit| {
            Parameters(MemoryCandidateListParams {
                project: Some("work".into()),
                observation_kind: None,
                scope: None,
                limit,
            })
        };
        let rows = |result: ToolResult| {
            serde_json::from_str::<Vec<serde_json::Value>>(&result.expect("candidates"))
                .expect("JSON array")
                .len()
        };
        assert_eq!(
            rows(server.list_memory_candidates(params(Some(2))).await),
            2
        );
        assert_eq!(
            rows(server.export_memory_candidates(params(Some(2))).await),
            2
        );
        assert_eq!(rows(server.list_memory_candidates(params(None)).await), 3);
        assert_eq!(rows(server.export_memory_candidates(params(None)).await), 3);
    }

    #[tokio::test]
    async fn reflection_reads_evidence_only_with_the_query_scope() {
        let directory = tempdir().expect("temporary directory");
        let request = |include_evidence: bool| {
            Parameters(
                serde_json::from_value(serde_json::json!({
                    "objective": "Review launch risk",
                    "project": "work",
                    "include_evidence": include_evidence,
                }))
                .expect("request"),
            )
        };
        let memory_only = scoped_server(directory.path(), &[MEMORY_SCOPE]);
        assert_eq!(
            memory_only.reflect_memory(request(true)).await,
            Err("authorization error: query scope required to include evidence".to_string())
        );
        memory_only
            .reflect_memory(request(false))
            .await
            .expect("memory-only reflection");
        memory_only
            .with_principal(scoped_principal(&[MEMORY_SCOPE, QUERY_SCOPE]))
            .reflect_memory(request(true))
            .await
            .expect("reflection with evidence");
    }
}

#[cfg(test)]
mod model_reranking_tests {
    use super::*;
    use crate::{
        config::AuthTokenConfig, embed::DeterministicEmbedder, model::Document,
        rerank::LocalReranker,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn every_mcp_retrieval_tool_uses_scoped_authenticated_reranking() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let embedding = embedder
            .embed(&["deployment guidance".into()])
            .await
            .unwrap()
            .remove(0);
        for (id, project, source, content, acl) in [
            (
                "lexical",
                "work",
                "notes",
                "deployment guidance deployment guidance",
                vec![],
            ),
            (
                "semantic",
                "work",
                "notes",
                "Use two service environments for releases.",
                vec![],
            ),
            (
                "other-project",
                "personal",
                "notes",
                "private project two service environments",
                vec![],
            ),
            (
                "other-source",
                "work",
                "messages",
                "private source two service environments",
                vec![],
            ),
            (
                "other-acl",
                "work",
                "notes",
                "private ACL two service environments",
                vec!["private-team".into()],
            ),
        ] {
            store
                .upsert(
                    &Document {
                        source: source.into(),
                        source_id: id.into(),
                        title: content.into(),
                        content: content.into(),
                        uri: Some(format!("https://example.invalid/{id}")),
                        updated_at: chrono::Utc::now(),
                        project: project.into(),
                        acl,
                        metadata: serde_json::json!({}),
                    },
                    &[(content.into(), embedding.clone())],
                )
                .unwrap();
        }
        let mut config = Config::default();
        config.environment.insert(
            "RERANK_TEST_ACCESS".into(),
            "synthetic-rerank-access".into(),
        );
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "rerank-reader".into(),
            token_env: "RERANK_TEST_ACCESS".into(),
            scopes: vec![QUERY_SCOPE.into()],
            acl: vec!["work".into()],
        }];
        let principal = AuthPolicy::from_config(&config)
            .unwrap()
            .authenticate("synthetic-rerank-access")
            .unwrap();
        for fail in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let provider = tokio::spawn(async move {
                for _ in 0..5 {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut bytes = Vec::new();
                    let (body_start, content_length) = loop {
                        let mut chunk = [0; 4096];
                        let n = stream.read(&mut chunk).await.unwrap();
                        assert!(n > 0);
                        bytes.extend_from_slice(&chunk[..n]);
                        assert!(bytes.len() < 1024 * 1024);
                        if let Some(index) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&bytes[..index]).to_lowercase();
                            assert!(
                                headers
                                    .contains(&format!("authorization: bearer {}", "t".repeat(48)))
                            );
                            let length = headers
                                .lines()
                                .find_map(|line| {
                                    line.strip_prefix("content-length:")
                                        .map(|value| value.trim().parse::<usize>().unwrap())
                                })
                                .unwrap();
                            break (index + 4, length);
                        }
                    };
                    while bytes.len() < body_start + content_length {
                        let mut chunk = [0; 4096];
                        let n = stream.read(&mut chunk).await.unwrap();
                        assert!(n > 0);
                        bytes.extend_from_slice(&chunk[..n]);
                    }
                    let body: serde_json::Value =
                        serde_json::from_slice(&bytes[body_start..body_start + content_length])
                            .unwrap();
                    let documents = body["documents"].as_array().unwrap();
                    assert_eq!(documents.len(), 2);
                    assert!(
                        documents
                            .iter()
                            .all(|text| !text.as_str().unwrap().contains("private"))
                    );
                    assert_eq!(body["query"], "deployment guidance");
                    let result = if fail {
                        serde_json::json!({"error":"synthetic private provider diagnostic"})
                    } else {
                        serde_json::json!({"model":"synthetic/reranker","results":documents.iter().enumerate().map(|(index,text)|serde_json::json!({"index":index,"relevance_score":if text.as_str().unwrap().contains("two service environments"){2.0}else{0.0}})).collect::<Vec<_>>()})
                    };
                    let body = serde_json::to_vec(&result).unwrap();
                    let status = if fail {
                        "503 Service Unavailable"
                    } else {
                        "200 OK"
                    };
                    stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).as_bytes()).await.unwrap();
                    stream.write_all(&body).await.unwrap();
                }
            });
            let reranker = Arc::new(
                LocalReranker::new(
                    &format!("http://{address}/v1/rerank"),
                    "synthetic/reranker",
                    &"1".repeat(40),
                    "t".repeat(48),
                    Duration::from_secs(2),
                )
                .unwrap(),
            );
            let server = BrainServer::new(store.clone(), embedder.clone())
                .with_principal(principal.clone())
                .with_source_groups(vec!["notes".into()], vec!["notes".into()])
                .with_reranker(Some(reranker));
            for tool in ["search", "context", "code", "messages", "people"] {
                let domain = || {
                    Parameters(DomainSearchParams {
                        query: "deployment guidance".into(),
                        project: Some("work".into()),
                        limit: Some(1),
                    })
                };
                let output = match tool {
                    "search" => {
                        server
                            .search(Parameters(SearchParams {
                                query: "deployment guidance".into(),
                                project: Some("work".into()),
                                source: Some("notes".into()),
                                limit: Some(1),
                            }))
                            .await
                    }
                    "context" => {
                        server
                            .context(Parameters(ContextParams {
                                query: "deployment guidance".into(),
                                project: Some("work".into()),
                                source: Some("notes".into()),
                                limit: Some(1),
                                max_tokens: Some(2000),
                            }))
                            .await
                    }
                    "code" => {
                        server
                            .search_code(Parameters(CodeSearchParams {
                                query: "deployment guidance".into(),
                                project: Some("work".into()),
                                limit: Some(1),
                                branch: None,
                            }))
                            .await
                    }
                    "messages" => server.search_messages(domain()).await,
                    _ => server.who_knows(domain()).await,
                }
                .unwrap();
                assert!(!output.contains("synthetic private provider diagnostic"));
                let value: serde_json::Value = serde_json::from_str(&output).unwrap();
                let evidence = if tool == "context" {
                    assert_eq!(
                        value["retrieval_mode"],
                        if fail { "rerank-fallback" } else { "hybrid" }
                    );
                    &value["evidence"]
                } else {
                    &value
                };
                assert_eq!(evidence.as_array().unwrap().len(), 1);
                assert_eq!(
                    evidence[0]["source_id"],
                    if fail { "lexical" } else { "semantic" }
                );
            }
            tokio::time::timeout(Duration::from_secs(3), provider)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                server.retrieval_fallbacks.load(Ordering::Relaxed),
                if fail { 5 } else { 0 }
            );
        }
    }
    #[test]
    fn tool_cap_counts_the_encoded_result_and_preserves_small_responses() {
        let short = CallToolResult::success(vec![ContentBlock::text("small")]);
        let short = cap_tool_result(short);
        assert_eq!(short.content[0].as_text().unwrap().text, "small");
        let escaped = CallToolResult::success(vec![ContentBlock::text(
            "\u{0000}".repeat(MAX_TOOL_RESULT_BYTES / 3),
        )]);
        let bounded = cap_tool_result(escaped);
        assert_eq!(bounded.is_error, Some(true));
        let marker: serde_json::Value =
            serde_json::from_str(&bounded.content[0].as_text().unwrap().text).unwrap();
        assert_eq!(marker["truncated"], true);
        assert_eq!(marker["max_response_bytes"], MAX_TOOL_RESULT_BYTES);
        assert!(serde_json::to_vec(&bounded).unwrap().len() <= MAX_TOOL_RESULT_BYTES);
    }
}
