use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::knowledge_graph::EdgeKind;

const MAX_CONFIGURED_SOURCES: usize = 128;
// Buzz community assignment keeps bounded counts and lengths: the identity
// file may hold more communities than any single workspace should index, and
// ids/names are printable strings with a bounded length.
const MAX_BUZZ_COMMUNITIES: usize = 100;
const MAX_BUZZ_COMMUNITY_ID_CHARS: usize = 128;
const MAX_BUZZ_COMMUNITY_NAME_CHARS: usize = 128;
const MAX_APPLE_NOTES_FOLDERS: usize = 100;
const MAX_APPLE_NOTES_FOLDER_NAME_CHARS: usize = 128;
// `chrono::Duration::hours` accepts a signed hour count. Reject values that
// cannot be represented before the freshness bound is converted at runtime.
const MAX_VALIDATION_MAX_AGE_HOURS: u64 = (i64::MAX as u64) / 3_600;
const MAX_SYNC_FRESHNESS_HOURS: u64 = 8_760;
const MAX_VECTOR_CACHE_IDLE_SECONDS: u64 = 86_400;
const SUPPORTED_SOURCE_KINDS: &[&str] = &[
    "filesystem",
    "apple-notes",
    "buzz",
    "google-drive",
    "gmail",
    "google-calendar",
    "github",
    "gitlab",
    "gitlab-activity",
    "slack",
    "discord",
    "website",
    "external",
];

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Config {
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default)]
    pub embedding: EmbeddingConfig,
    #[serde(default)]
    pub ingestion: IngestionConfig,
    #[serde(default)]
    pub query: QueryConfig,
    #[serde(default)]
    pub memory: MemoryConfig,
    #[serde(default)]
    pub knowledge_graph: KnowledgeGraphConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub desktop: DesktopConfig,
    #[serde(default)]
    pub connectors: ConnectorConfig,
    #[serde(default)]
    pub runtime: RuntimeConfig,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceConfig>,
    #[serde(default, deserialize_with = "deserialize_sources")]
    pub sources: Vec<SourceConfig>,
    /// Explicit upstream permission bindings keyed by configured source name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gitlab_projects: BTreeMap<String, GitLabProjectBinding>,
    #[serde(skip)]
    pub environment: HashMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct RuntimeConfig {
    #[serde(default)]
    pub env_file: Option<PathBuf>,
    #[serde(default)]
    pub supervision: RuntimeSupervisionConfig,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, schemars::JsonSchema)]
pub struct RuntimeSupervisionConfig {
    #[serde(default)]
    pub reranker: RerankerServiceConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct RerankerServiceConfig {
    /// Optional fixed executable and arguments for a local reranker runtime.
    /// Without a managed selection, an empty command leaves supervision disabled.
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<ManagedRuntimeConfig>,
    /// Optional local health endpoint. If omitted, process liveness is used.
    #[serde(default)]
    pub health_url: Option<String>,
    #[serde(default = "default_reranker_startup_timeout")]
    pub startup_timeout_seconds: u64,
    #[serde(default = "default_reranker_memory_limit")]
    pub memory_limit_mb: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct WorkspaceConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub account_label: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct EmbeddingConfig {
    #[serde(default = "default_embedding_url")]
    pub base_url: String,
    #[serde(default = "default_embedding_model")]
    pub model: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default = "default_dimension")]
    pub dimension: usize,
    #[serde(default = "default_embedding_cache_entries")]
    pub cache_max_entries: usize,
    #[serde(default = "default_embedding_request_timeout")]
    pub request_timeout_seconds: u64,
    #[serde(default = "default_embedding_request_concurrency")]
    pub request_concurrency: usize,
    #[serde(default)]
    pub service: EmbeddingServiceConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct EmbeddingServiceConfig {
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<ManagedRuntimeConfig>,
    #[serde(default = "default_embedding_startup_timeout")]
    pub startup_timeout_seconds: u64,
    #[serde(default = "default_embedding_memory_limit")]
    pub memory_limit_mb: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedRuntimeConfig {
    pub selection: crate::model_runtime::ManagedModelSelection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_sha256: Option<String>,
    #[serde(default)]
    pub device_index: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<ManagedNativeRuntime>,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedNativeRuntime {
    pub package_id: String,
    pub version: String,
}

impl ManagedRuntimeConfig {
    pub fn validate(&self) -> Result<()> {
        let is_digest = |digest: &str| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        anyhow::ensure!(
            is_digest(&self.selection.catalog_digest),
            "managed runtime digest is invalid"
        );
        match (self.selection.runtime.as_str(), &self.native) {
            ("llama-cpp", Some(native)) => {
                let is_identifier = |value: &str, limit: usize| {
                    !value.is_empty()
                        && value.len() <= limit
                        && value.as_bytes()[0].is_ascii_alphanumeric()
                        && value.bytes().all(|b| {
                            b.is_ascii_lowercase()
                                || b.is_ascii_digit()
                                || matches!(b, b'-' | b'_' | b'.')
                        })
                        && !value.contains("..")
                };
                anyhow::ensure!(
                    self.environment.is_none()
                        && self.adapter_sha256.is_none()
                        && self.device_index.is_none()
                        && is_identifier(&native.package_id, 128)
                        && is_identifier(&native.version, 32),
                    "managed native runtime descriptor is invalid"
                );
            }
            ("sentence-transformers" | "mlx", None) => {
                anyhow::ensure!(
                    self.environment.as_deref().is_some_and(is_digest)
                        && self.adapter_sha256.as_deref().is_some_and(is_digest),
                    "managed runtime digest is invalid"
                );
            }
            _ => anyhow::bail!("managed runtime engine descriptor is invalid"),
        }
        anyhow::ensure!(
            (1..=crate::model_runtime::MAX_MANAGED_CONTEXT_TOKENS)
                .contains(&self.selection.context_tokens),
            "managed runtime context limit is invalid"
        );
        anyhow::ensure!(
            self.device_index.is_none_or(|value| value < 64)
                && (self.device_index.is_none()
                    || matches!(
                        self.selection.backend,
                        crate::model_catalog::ModelBackend::Cuda
                            | crate::model_catalog::ModelBackend::Rocm
                    )),
            "managed runtime device index is invalid"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct IngestionConfig {
    #[serde(default = "default_ingestion_max_documents")]
    pub max_documents_per_source: usize,
    #[serde(default = "default_ingestion_max_bytes")]
    pub max_bytes_per_source: u64,
    #[serde(default = "default_ingestion_max_duration")]
    pub max_duration_seconds: u64,
    #[serde(default = "default_ingestion_document_batch_size")]
    pub document_batch_size: usize,
    #[serde(default = "default_ingestion_request_concurrency")]
    pub request_concurrency: usize,
    #[serde(default = "default_validation_max_age_hours")]
    pub validation_max_age_hours: u64,
    /// Maximum age of a successful sync before operational status reports it
    /// as stale. A value of zero disables this health bound.
    #[serde(default = "default_sync_freshness_hours")]
    pub sync_freshness_hours: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalRerankerConfig {
    pub endpoint: String,
    pub model: String,
    pub revision: String,
    pub api_key_env: String,
    #[serde(default = "default_local_reranker_timeout")]
    pub request_timeout_seconds: u64,
}

fn default_local_reranker_timeout() -> u64 {
    2
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct QueryConfig {
    #[serde(default)]
    pub synthesis_enabled: bool,
    #[serde(default = "default_query_model_url")]
    pub base_url: String,
    #[serde(default = "default_query_model")]
    pub model: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_reranker: Option<LocalRerankerConfig>,
    /// Keep a copy of the chunk vectors in a remote index and search it for
    /// candidates; documents, ACLs and exact scoring stay in the local store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_backend: Option<VectorBackendConfig>,
    #[serde(default = "default_query_max_planned_queries")]
    pub max_planned_queries: usize,
    #[serde(default = "default_query_retrieval_limit")]
    pub retrieval_limit: usize,
    #[serde(default = "default_query_result_limit")]
    pub result_limit: usize,
    /// Candidate depth multiplier for semantic and lexical retrieval. The
    /// runtime clamps this to a bounded 1–32 range.
    #[serde(default = "default_query_candidate_multiplier")]
    pub candidate_multiplier: usize,
    #[serde(default = "default_query_semantic_weight")]
    pub semantic_weight: f32,
    #[serde(default = "default_query_lexical_weight")]
    pub lexical_weight: f32,
    #[serde(default = "default_query_idf_weight")]
    pub idf_weight: f32,
    #[serde(default = "default_query_recency_weight")]
    pub recency_weight: f32,
    /// Enables Cortana's bounded deterministic local reranker. It never calls
    /// a provider and remains disabled by default until approved-corpus
    /// evaluation demonstrates a quality win within the latency budget.
    #[serde(default)]
    pub reranker_enabled: bool,
    /// Minimum fused retrieval score for evidence in agent context bundles.
    /// Omit this setting to keep all retrieved evidence eligible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_fused_score: Option<f32>,
    #[serde(default = "default_query_context_tokens")]
    pub context_tokens: usize,
    #[serde(default = "default_query_output_tokens")]
    pub output_tokens: usize,
    #[serde(default = "default_query_timeout")]
    pub request_timeout_seconds: u64,
    #[serde(default = "default_answer_timeout")]
    pub answer_timeout_seconds: u64,
    #[serde(default = "default_query_concurrency")]
    pub request_concurrency: usize,
    #[serde(default = "default_query_cache_entries")]
    pub cache_max_entries: usize,
    #[serde(default = "default_query_cache_ttl")]
    pub cache_ttl_seconds: u64,
    /// Keep the vector scan's inputs in memory after the first search
    /// instead of reading them through SQLite on every search.
    #[serde(default)]
    pub vector_cache: bool,
    /// Release the vector cache after this many seconds without a search.
    #[serde(default = "default_query_vector_cache_idle")]
    pub vector_cache_idle_seconds: u64,
    /// With the vector cache on, partition caches of at least 50,000
    /// vectors into an approximate nearest-neighbour index and score only
    /// the partitions nearest each query before the exact rescoring.
    #[serde(default)]
    pub vector_ann: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct MemoryConfig {
    #[serde(default = "default_memory_max_active")]
    pub max_active: usize,
    #[serde(default = "default_memory_confidence")]
    pub default_confidence: f32,
    #[serde(default = "default_memory_importance")]
    pub default_importance: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct KnowledgeGraphConfig {
    /// Released edge derivations. Omitting one disables only that projection;
    /// canonical documents, memories, and stored provenance remain unchanged.
    #[serde(default = "default_graph_edge_kinds")]
    pub enabled_edge_kinds: Vec<EdgeKind>,
}

impl Default for KnowledgeGraphConfig {
    fn default() -> Self {
        Self {
            enabled_edge_kinds: default_graph_edge_kinds(),
        }
    }
}

fn default_graph_edge_kinds() -> Vec<EdgeKind> {
    vec![
        EdgeKind::Contains,
        EdgeKind::References,
        EdgeKind::Backlink,
        EdgeKind::Nearby,
        EdgeKind::SameThread,
        EdgeKind::AuthoredBy,
        EdgeKind::Mentions,
        EdgeKind::Temporal,
        EdgeKind::Supports,
        EdgeKind::Contradicts,
        EdgeKind::Derives,
    ]
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            max_active: default_memory_max_active(),
            default_confidence: default_memory_confidence(),
            default_importance: default_memory_importance(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AuthConfig {
    #[serde(default = "default_audit_max_events")]
    pub audit_max_events: usize,
    #[serde(default)]
    pub tokens: Vec<AuthTokenConfig>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub managed_principals: std::collections::BTreeMap<String, ManagedAuthPrincipal>,
    /// Principal names disabled at the next policy load/reload. Disabled
    /// entries do not require their former token environment value.
    #[serde(default)]
    pub disabled_principals: Vec<String>,
    /// Optional RFC3339 expiry keyed by principal name.
    #[serde(default)]
    pub principal_expiry: HashMap<String, String>,
    /// Host names accepted by non-loopback HTTP listeners. Loopback listeners
    /// also accept localhost, 127.0.0.1, and [::1]. Ports are ignored.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Unsafe compatibility escape hatch for unauthenticated loopback HTTP.
    /// Remote listeners always require bearer authentication.
    #[serde(default)]
    pub allow_unauthenticated_loopback: bool,
    /// Read the owner credential from the Desktop keychain, regardless of
    /// the storage policy for connector and provider credentials.
    #[serde(default)]
    pub owner_token_native: bool,
    /// Opaque per-install account suffix for the Desktop owner credential.
    #[serde(default)]
    pub owner_keychain_id: Option<String>,
    /// Set only when Cortana generated the owner credential. Desktop uses
    /// this marker to migrate that one token without moving other secrets.
    #[serde(default)]
    pub owner_token_managed: bool,
    #[serde(default)]
    pub rate_limit: AuthRateLimitConfig,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct AuthRateLimitConfig {
    #[serde(default = "default_auth_rate_limit_per_minute")]
    pub requests_per_minute: u32,
    #[serde(default = "default_auth_rate_limit_burst")]
    pub burst: u32,
    #[serde(default = "default_auth_owner_unlimited")]
    pub owner_unlimited: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct DesktopConfig {
    /// Desktop-managed credentials use the OS keychain only when this is
    /// `native`; headless CLI installs keep using their private env file.
    #[serde(default = "default_secret_storage_backend")]
    pub secret_storage: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct AuthTokenConfig {
    pub principal: String,
    pub token_env: String,
    #[serde(default = "default_auth_scopes")]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub acl: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedAuthPrincipal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gitlab_user: Option<GitLabUserIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub scopes: Vec<String>,
    pub acl: Vec<String>,
}

/// Loopback endpoint of the Cortana-managed reranker runtime. It sits next to
/// the managed embedding runtime on 6999.
pub const MANAGED_RERANKER_ENDPOINT: &str = "http://127.0.0.1:6998/v1/rerank";
/// Endpoint written by earlier activations. Port 7000 is taken by the
/// macOS AirPlay Receiver (ControlCenter), so the managed reranker could not
/// bind there on a default Mac.
pub const LEGACY_MANAGED_RERANKER_ENDPOINT: &str = "http://127.0.0.1:7000/v1/rerank";

/// The upstream identity supported by the built-in GitLab connector.
pub const GITLAB_ISSUER: &str = "https://gitlab.com";
pub const GITLAB_ACL_PREFIX: &str = "gitlab-project:";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitLabUserIdentity {
    pub issuer: String,
    pub user_id: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitLabProjectBinding {
    pub issuer: String,
    pub project_id: i64,
}

impl GitLabProjectBinding {
    pub fn acl(&self) -> String {
        format!("{GITLAB_ACL_PREFIX}{}:{}", self.issuer, self.project_id)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ConnectorConfig {
    #[serde(default = "default_connector_command")]
    pub command: Vec<String>,
    #[serde(default = "default_connector_timeout")]
    pub timeout_seconds: u64,
}

#[derive(
    Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SecretPolicy {
    #[default]
    Redact,
    Skip,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct SourceConfig {
    pub name: String,
    pub kind: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_project")]
    pub project: String,
    #[serde(default)]
    pub root: Option<PathBuf>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub channels: Vec<String>,
    /// Exact Apple Notes folder names included by this source. An empty list
    /// means all folders unless `exclude_folders` removes specific names.
    #[serde(default)]
    pub folders: Vec<String>,
    /// Exact Apple Notes folder names excluded from this source after the
    /// include list is applied.
    #[serde(default)]
    pub exclude_folders: Vec<String>,
    /// Explicit Discord server (guild) allowlist assigned to this source's
    /// workspace. Channels selected for indexing remain in `channels`; the
    /// server list records which servers browser authorization assigned to
    /// this workspace so the Desktop chooser can scope channel selection.
    #[serde(default)]
    pub servers: Vec<String>,
    /// Explicit Slack team (workspace) allowlist assigned to this source's
    /// workspace through browser authorization. A Slack user token is scoped
    /// to exactly one workspace, so `teams` holds at most one team id; the
    /// parallel `team_names` records the display names the chooser persisted
    /// so assigned workspaces stay identifiable without re-discovery.
    #[serde(default)]
    pub teams: Vec<String>,
    /// Display names of the Slack teams in `teams`, kept index-aligned.
    #[serde(default)]
    pub team_names: Vec<String>,
    /// Buzz community (team) ids assigned to this source's workspace from the
    /// read-only `agents/teams.json` identity file. This is the generic Buzz
    /// community representation and is separate from Slack's `teams` fields.
    #[serde(default)]
    pub communities: Vec<String>,
    /// Display names of the Buzz communities in `communities`, kept
    /// index-aligned so assigned communities stay identifiable without
    /// re-reading the identity file.
    #[serde(default)]
    pub community_names: Vec<String>,
    /// Explicit repository allowlist. GitHub uses owner/repository and GitLab
    /// uses namespace/project, with optional @branch selectors.
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default)]
    pub token: Option<PathBuf>,
    #[serde(default)]
    pub oauth_client: Option<PathBuf>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub max_content_chars: Option<usize>,
    /// Google Drive only: each document's ACL is the file's Drive sharing
    /// (`google-drive:user:<email>`, `google-drive:group:<email>`,
    /// `google-drive:domain:<domain>`, `google-drive:anyone`), and a file
    /// whose sharing cannot be read is `google-drive:restricted`, so a shared
    /// store shows each file only to principals granted one of its labels.
    #[serde(default)]
    pub permission_acl: bool,
    /// Website only: sitemap (`.xml`, `.xml.gz`) or page URLs to crawl.
    #[serde(default)]
    pub urls: Vec<String>,
    /// Website only: hosts the crawl may fetch; `.example.com` also allows
    /// subdomains. Defaults to the hosts of `urls`.
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub max_documents: Option<usize>,
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub max_duration_seconds: Option<u64>,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Skip `.env*`, `*.pem`, `*.key`, `*.p12`, `id_rsa*`, `id_ed25519*`,
    /// `*credentials*`, `*secret*`, `.npmrc`, `.netrc`, and `.aws`, `.ssh`,
    /// `.gnupg` paths for filesystem sources. Defaults to `true`; set `false`
    /// only when this source is intentionally meant to include those paths.
    #[serde(default = "default_sensitive_file_exclusion")]
    pub exclude_sensitive_files: bool,
    /// Redact detected secret values before indexing, or skip the affected
    /// document entirely. The default is `redact`.
    #[serde(default)]
    pub secret_policy: SecretPolicy,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub acl: Vec<String>,
}

impl Default for SourceConfig {
    /// The values an omitted key takes in the TOML file, with an empty name and
    /// kind for the caller to fill in.
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: String::new(),
            enabled: default_enabled(),
            project: default_project(),
            root: None,
            source: None,
            channels: Vec::new(),
            folders: Vec::new(),
            exclude_folders: Vec::new(),
            servers: Vec::new(),
            teams: Vec::new(),
            team_names: Vec::new(),
            communities: Vec::new(),
            community_names: Vec::new(),
            repositories: Vec::new(),
            token_env: None,
            token: None,
            oauth_client: None,
            query: None,
            labels: Vec::new(),
            max_content_chars: None,
            permission_acl: false,
            urls: Vec::new(),
            allowed_domains: Vec::new(),
            max_documents: None,
            max_bytes: None,
            max_duration_seconds: None,
            exclude: Vec::new(),
            exclude_sensitive_files: default_sensitive_file_exclusion(),
            secret_policy: SecretPolicy::default(),
            command: Vec::new(),
            acl: Vec::new(),
        }
    }
}

impl SourceConfig {
    /// Return the ACL that should be applied to records emitted by this
    /// source. An omitted ACL is intentionally workspace-private rather than
    /// public; explicit labels can still opt a source into a shared boundary.
    pub fn effective_acl(&self) -> Vec<String> {
        if self.acl.is_empty() {
            return vec![self.project.clone()];
        }
        let mut acl = self.acl.clone();
        let mut seen = HashSet::new();
        acl.retain(|label| seen.insert(label.clone()));
        acl
    }
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            base_url: default_embedding_url(),
            model: default_embedding_model(),
            api_key_env: None,
            dimension: default_dimension(),
            cache_max_entries: default_embedding_cache_entries(),
            request_timeout_seconds: default_embedding_request_timeout(),
            request_concurrency: default_embedding_request_concurrency(),
            service: EmbeddingServiceConfig::default(),
        }
    }
}

impl Default for EmbeddingServiceConfig {
    fn default() -> Self {
        Self {
            command: Vec::new(),
            managed: None,
            startup_timeout_seconds: default_embedding_startup_timeout(),
            memory_limit_mb: default_embedding_memory_limit(),
        }
    }
}

impl Default for RerankerServiceConfig {
    fn default() -> Self {
        Self {
            command: Vec::new(),
            managed: None,
            health_url: None,
            startup_timeout_seconds: default_reranker_startup_timeout(),
            memory_limit_mb: default_reranker_memory_limit(),
        }
    }
}

impl Default for IngestionConfig {
    fn default() -> Self {
        Self {
            max_documents_per_source: default_ingestion_max_documents(),
            max_bytes_per_source: default_ingestion_max_bytes(),
            max_duration_seconds: default_ingestion_max_duration(),
            document_batch_size: default_ingestion_document_batch_size(),
            request_concurrency: default_ingestion_request_concurrency(),
            validation_max_age_hours: default_validation_max_age_hours(),
            sync_freshness_hours: default_sync_freshness_hours(),
        }
    }
}

/// A remote vector index. Secrets are read from the named environment
/// variables, never from the configuration file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum VectorBackendConfig {
    /// A Cloudflare Vectorize index created with the embedding dimension and
    /// the cosine metric. One namespace per project.
    Vectorize {
        account_id: String,
        index: String,
        #[serde(default = "default_vectorize_token_env")]
        api_token_env: String,
        /// The Cloudflare API base, for tests and private gateways.
        #[serde(default = "default_vectorize_api_base")]
        api_base: String,
        #[serde(default = "default_vector_backend_timeout")]
        timeout_seconds: u64,
    },
    /// A PostgreSQL table with the pgvector extension. Connections to hosts
    /// other than this machine use TLS with certificate verification.
    Pgvector {
        #[serde(default = "default_pgvector_url_env")]
        url_env: String,
        #[serde(default = "default_pgvector_table")]
        table: String,
        #[serde(default = "default_vector_backend_timeout")]
        timeout_seconds: u64,
    },
}

fn default_vectorize_token_env() -> String {
    "CLOUDFLARE_API_TOKEN".into()
}

fn default_vectorize_api_base() -> String {
    "https://api.cloudflare.com/client/v4".into()
}

fn default_pgvector_url_env() -> String {
    "CORTANA_PGVECTOR_URL".into()
}

fn default_pgvector_table() -> String {
    "cortana_vectors".into()
}

const fn default_vector_backend_timeout() -> u64 {
    10
}

impl VectorBackendConfig {
    pub fn validate(&self) -> Result<()> {
        let identifier = |value: &str| {
            !value.is_empty()
                && value.len() <= 63
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        };
        let env_name = |value: &str| {
            !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        match self {
            Self::Vectorize {
                account_id,
                index,
                api_token_env,
                api_base,
                timeout_seconds,
            } => {
                anyhow::ensure!(
                    identifier(account_id) && identifier(index),
                    "vector_backend account_id and index must be short identifiers"
                );
                anyhow::ensure!(
                    env_name(api_token_env),
                    "vector_backend api_token_env must be an environment variable name"
                );
                let base = reqwest::Url::parse(api_base)
                    .context("vector_backend api_base is not a URL")?;
                let loopback = matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
                anyhow::ensure!(
                    base.scheme() == "https" || (base.scheme() == "http" && loopback),
                    "vector_backend api_base must use https"
                );
                anyhow::ensure!(
                    (1..=120).contains(timeout_seconds),
                    "vector_backend timeout_seconds must be between 1 and 120"
                );
            }
            Self::Pgvector {
                url_env,
                table,
                timeout_seconds,
            } => {
                anyhow::ensure!(
                    env_name(url_env),
                    "vector_backend url_env must be an environment variable name"
                );
                anyhow::ensure!(
                    identifier(table)
                        && !table.contains('-')
                        && table.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'),
                    "vector_backend table must be a plain SQL identifier"
                );
                anyhow::ensure!(
                    (1..=120).contains(timeout_seconds),
                    "vector_backend timeout_seconds must be between 1 and 120"
                );
            }
        }
        Ok(())
    }
}

impl Default for QueryConfig {
    fn default() -> Self {
        Self {
            synthesis_enabled: false,
            base_url: default_query_model_url(),
            model: default_query_model(),
            api_key_env: None,
            local_reranker: None,
            vector_backend: None,
            max_planned_queries: default_query_max_planned_queries(),
            retrieval_limit: default_query_retrieval_limit(),
            result_limit: default_query_result_limit(),
            candidate_multiplier: default_query_candidate_multiplier(),
            semantic_weight: default_query_semantic_weight(),
            lexical_weight: default_query_lexical_weight(),
            idf_weight: default_query_idf_weight(),
            recency_weight: default_query_recency_weight(),
            reranker_enabled: false,
            minimum_fused_score: None,
            context_tokens: default_query_context_tokens(),
            output_tokens: default_query_output_tokens(),
            request_timeout_seconds: default_query_timeout(),
            answer_timeout_seconds: default_answer_timeout(),
            request_concurrency: default_query_concurrency(),
            cache_max_entries: default_query_cache_entries(),
            cache_ttl_seconds: default_query_cache_ttl(),
            vector_cache: false,
            vector_cache_idle_seconds: default_query_vector_cache_idle(),
            vector_ann: false,
        }
    }
}

/// The bounded retrieval policy derived from `QueryConfig`. It lives in
/// `config` rather than `retrieval` so configuration can produce the type
/// without an upward dependency into the retrieval engine.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct RetrievalTuning {
    pub candidate_multiplier: usize,
    pub semantic_weight: f32,
    pub lexical_weight: f32,
    pub idf_weight: f32,
    pub recency_weight: f32,
    /// Apply the bounded, deterministic local reranker after hybrid fusion.
    /// It never calls a provider and remains disabled by default.
    pub reranker_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum_fused_score: Option<f32>,
}

impl Default for RetrievalTuning {
    fn default() -> Self {
        Self {
            candidate_multiplier: 8,
            semantic_weight: 1.0,
            lexical_weight: 1.2,
            idf_weight: 0.08,
            recency_weight: 0.1,
            reranker_enabled: false,
            minimum_fused_score: None,
        }
    }
}

impl RetrievalTuning {
    pub fn bounded(self) -> Self {
        Self {
            candidate_multiplier: self.candidate_multiplier.clamp(1, 32),
            semantic_weight: bounded_weight(self.semantic_weight, 1.0, 4.0),
            lexical_weight: bounded_weight(self.lexical_weight, 1.2, 4.0),
            idf_weight: bounded_weight(self.idf_weight, 0.08, 1.0),
            recency_weight: bounded_weight(self.recency_weight, 0.1, 1.0),
            reranker_enabled: self.reranker_enabled,
            minimum_fused_score: self.minimum_fused_score.filter(|score| score.is_finite()),
        }
    }
}

fn bounded_weight(value: f32, fallback: f32, maximum: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, maximum)
    } else {
        fallback
    }
}

impl QueryConfig {
    /// Return the bounded retrieval policy shared by HTTP, MCP, CLI, and
    /// provider-backed answer paths.
    pub fn retrieval_tuning(&self) -> RetrievalTuning {
        RetrievalTuning {
            candidate_multiplier: self.candidate_multiplier,
            semantic_weight: self.semantic_weight,
            lexical_weight: self.lexical_weight,
            idf_weight: self.idf_weight,
            recency_weight: self.recency_weight,
            reranker_enabled: self.reranker_enabled,
            minimum_fused_score: self.minimum_fused_score,
        }
        .bounded()
    }
}

impl Default for ConnectorConfig {
    fn default() -> Self {
        Self {
            command: default_connector_command(),
            timeout_seconds: default_connector_timeout(),
        }
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            audit_max_events: default_audit_max_events(),
            tokens: Vec::new(),
            managed_principals: Default::default(),
            disabled_principals: Vec::new(),
            principal_expiry: HashMap::new(),
            allowed_hosts: Vec::new(),
            allow_unauthenticated_loopback: false,
            owner_token_native: false,
            owner_keychain_id: None,
            owner_token_managed: false,
            rate_limit: AuthRateLimitConfig::default(),
        }
    }
}

impl Default for AuthRateLimitConfig {
    fn default() -> Self {
        Self {
            requests_per_minute: default_auth_rate_limit_per_minute(),
            burst: default_auth_rate_limit_burst(),
            owner_unlimited: default_auth_owner_unlimited(),
        }
    }
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            secret_storage: default_secret_storage_backend(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            embedding: EmbeddingConfig::default(),
            ingestion: IngestionConfig::default(),
            query: QueryConfig::default(),
            memory: MemoryConfig::default(),
            knowledge_graph: KnowledgeGraphConfig::default(),
            auth: AuthConfig::default(),
            desktop: DesktopConfig::default(),
            connectors: ConnectorConfig::default(),
            runtime: RuntimeConfig::default(),
            workspaces: Vec::new(),
            sources: Vec::new(),
            gitlab_projects: BTreeMap::new(),
            environment: HashMap::new(),
        }
    }
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let path = path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_config_path);
        if !path.exists() {
            return Ok(Self::default());
        }
        let body = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        Self::from_toml(&body, &path)
    }

    /// Parse configuration using its source path to resolve relative file references.
    pub fn from_toml(body: &str, path: &Path) -> Result<Self> {
        let mut config: Self =
            toml::from_str(body).with_context(|| format!("invalid config {}", path.display()))?;
        if let Some(env_file) = config.runtime.env_file.as_mut()
            && !env_file.is_absolute()
        {
            let config_dir = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .context("configuration path has no parent directory")?;
            let config_dir = if config_dir.is_absolute() {
                config_dir
            } else {
                std::env::current_dir()?.join(config_dir)
            };
            *env_file = config_dir.join(&*env_file);
        }
        config.migrate_managed_reranker_endpoint();
        validate_source_definitions(&config)?;
        config.validate_gitlab_projects()?;
        if let Some(backend) = &config.query.vector_backend {
            backend.validate()?;
        }
        Ok(config)
    }

    /// Move a Cortana-managed reranker off the legacy port 7000. Only the
    /// exact endpoint that activation wrote is changed, and only while the
    /// runtime is managed, so a reranker the user runs on 7000 is left alone.
    fn migrate_managed_reranker_endpoint(&mut self) {
        if self.runtime.supervision.reranker.managed.is_none() {
            return;
        }
        if let Some(profile) = self.query.local_reranker.as_mut()
            && profile.endpoint == LEGACY_MANAGED_RERANKER_ENDPOINT
        {
            profile.endpoint = MANAGED_RERANKER_ENDPOINT.into();
        }
    }

    pub fn validate_gitlab_projects(&self) -> Result<()> {
        anyhow::ensure!(
            self.sources.iter().all(|source| source
                .acl
                .iter()
                .all(|label| !label.starts_with(GITLAB_ACL_PREFIX))),
            "GitLab project ACLs are reserved for verified membership"
        );
        if !self.gitlab_projects.is_empty() {
            anyhow::ensure!(
                !self.auth.allow_unauthenticated_loopback,
                "GitLab permission deployments require authenticated HTTP"
            );
            anyhow::ensure!(
                self.sources.iter().all(|source| !source.enabled
                    || !matches!(source.kind.as_str(), "gitlab" | "gitlab-activity")
                    || self.gitlab_projects.contains_key(&source.name)),
                "every enabled GitLab source in a team deployment requires a permission binding"
            );
        }
        anyhow::ensure!(
            self.gitlab_projects.len() <= 128,
            "too many GitLab permission bindings"
        );
        let mut indexed = HashSet::new();
        for (name, binding) in &self.gitlab_projects {
            let source = self
                .sources
                .iter()
                .find(|source| &source.name == name)
                .with_context(|| format!("unknown source in GitLab permission binding: {name}"))?;
            anyhow::ensure!(
                binding.issuer == GITLAB_ISSUER
                    && binding.project_id > 0
                    && matches!(source.kind.as_str(), "gitlab" | "gitlab-activity"),
                "invalid GitLab permission binding for source {name}"
            );
            let repositories = source
                .repositories
                .iter()
                .map(|entry| {
                    entry
                        .split_once('@')
                        .map_or(entry.as_str(), |(path, _)| path)
                })
                .collect::<HashSet<_>>();
            anyhow::ensure!(
                repositories.len() == 1 && source.acl.is_empty(),
                "GitLab permission source {name} must select one project and delegate its ACL to GitLab"
            );
            anyhow::ensure!(
                indexed.insert((&source.kind, binding.project_id)),
                "a team may index each GitLab project once per source kind"
            );
        }
        Ok(())
    }

    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("cortana.sqlite3")
    }

    pub fn load_environment(&mut self) -> Result<()> {
        self.load_environment_bounded(u64::MAX)
    }

    pub fn load_environment_bounded(&mut self, maximum_bytes: u64) -> Result<()> {
        use std::io::Read;

        let Some(path) = &self.runtime.env_file else {
            return Ok(());
        };
        let file = open_secret_file(path)?;
        let mut body = String::new();
        file.take(maximum_bytes.saturating_add(1))
            .read_to_string(&mut body)?;
        anyhow::ensure!(
            body.len() as u64 <= maximum_bytes,
            "environment file exceeds its byte limit"
        );
        let mut names = HashSet::new();
        for (line_number, raw) in body.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (name, value) = line.split_once('=').with_context(|| {
                format!(
                    "invalid environment entry at {}:{}",
                    path.display(),
                    line_number + 1
                )
            })?;
            let name = name.trim();
            anyhow::ensure!(
                !name.is_empty()
                    && name
                        .chars()
                        .all(|character| character == '_' || character.is_ascii_alphanumeric()),
                "invalid environment variable name at {}:{}",
                path.display(),
                line_number + 1
            );
            anyhow::ensure!(
                names.insert(name),
                "duplicate environment variable at {}:{}",
                path.display(),
                line_number + 1
            );
            let value = unquote_environment_value(value.trim()).to_string();
            anyhow::ensure!(
                !value.contains('\0'),
                "environment variable value contains NUL at {}:{}",
                path.display(),
                line_number + 1
            );
            self.environment.entry(name.to_string()).or_insert(value);
        }
        Ok(())
    }

    pub fn environment_value(&self, name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .or_else(|| self.environment.get(name).cloned())
    }
}

fn validate_source_definitions(config: &Config) -> Result<()> {
    for (managed, command, task) in [
        (
            config.embedding.service.managed.as_ref(),
            &config.embedding.service.command,
            crate::model_catalog::ModelTask::Embed,
        ),
        (
            config.runtime.supervision.reranker.managed.as_ref(),
            &config.runtime.supervision.reranker.command,
            crate::model_catalog::ModelTask::Rerank,
        ),
    ] {
        if let Some(managed) = managed {
            anyhow::ensure!(
                command.is_empty(),
                "managed runtime cannot also use an arbitrary command"
            );
            managed.validate()?;
            anyhow::ensure!(
                managed.selection.task == task,
                "managed runtime task does not match its service"
            );
        }
    }
    let enabled_graph_edges = config
        .knowledge_graph
        .enabled_edge_kinds
        .iter()
        .copied()
        .collect::<HashSet<_>>();
    anyhow::ensure!(
        enabled_graph_edges.len() == config.knowledge_graph.enabled_edge_kinds.len(),
        "knowledge graph enabled edge kinds must be unique"
    );
    anyhow::ensure!(
        !enabled_graph_edges.contains(&EdgeKind::SemanticallyRelated),
        "semantic graph neighbors are not released; remove semantically-related"
    );
    let released_graph_edges = default_graph_edge_kinds()
        .into_iter()
        .collect::<HashSet<_>>();
    anyhow::ensure!(
        enabled_graph_edges.is_subset(&released_graph_edges),
        "knowledge graph enabled edge kinds must be a subset of released derivations"
    );
    anyhow::ensure!(
        (1..=MAX_VECTOR_CACHE_IDLE_SECONDS).contains(&config.query.vector_cache_idle_seconds),
        "query vector_cache_idle_seconds must be between 1 and {MAX_VECTOR_CACHE_IDLE_SECONDS}"
    );
    anyhow::ensure!(
        (1..=1_000_000).contains(&config.memory.max_active),
        "memory max_active must be between 1 and 1000000"
    );
    anyhow::ensure!(
        config.memory.default_confidence.is_finite()
            && (0.0..=1.0).contains(&config.memory.default_confidence),
        "memory default_confidence must be a finite number between 0 and 1"
    );
    anyhow::ensure!(
        config.memory.default_importance.is_finite()
            && (0.0..=1.0).contains(&config.memory.default_importance),
        "memory default_importance must be a finite number between 0 and 1"
    );
    anyhow::ensure!(
        config.ingestion.validation_max_age_hours <= MAX_VALIDATION_MAX_AGE_HOURS,
        "ingestion validation_max_age_hours exceeds the supported maximum"
    );
    anyhow::ensure!(
        config.ingestion.sync_freshness_hours <= MAX_SYNC_FRESHNESS_HOURS,
        "ingestion sync_freshness_hours exceeds the supported maximum"
    );
    anyhow::ensure!(
        config.sources.len() <= MAX_CONFIGURED_SOURCES,
        "configured sources exceed the {MAX_CONFIGURED_SOURCES} source safety limit"
    );
    let mut workspace_ids = HashSet::new();
    for workspace in &config.workspaces {
        anyhow::ensure!(
            !workspace.id.trim().is_empty(),
            "workspace ids must not be empty"
        );
        anyhow::ensure!(
            workspace_ids.insert(workspace.id.as_str()),
            "workspace id `{}` is duplicated",
            workspace.id
        );
    }
    let mut source_names = HashSet::new();
    let mut source_scopes = HashSet::new();
    for source in &config.sources {
        anyhow::ensure!(
            !source.name.is_empty()
                && source.name.len() <= 64
                && source.name.chars().all(|character| {
                    character.is_ascii_lowercase()
                        || character.is_ascii_digit()
                        || matches!(character, '-' | '_')
                })
                && source.name.chars().next().is_some_and(|character| {
                    character.is_ascii_lowercase() || character.is_ascii_digit()
                }),
            "source names must be 1-64 lowercase letters, numbers, dashes, or underscores: {}",
            source.name
        );
        anyhow::ensure!(
            source_names.insert(source.name.as_str()),
            "source name `{}` is duplicated",
            source.name
        );
        let canonical_source = source.source.as_deref().unwrap_or(&source.name);
        anyhow::ensure!(
            !canonical_source.is_empty()
                && canonical_source == canonical_source.trim()
                && !canonical_source.trim().is_empty()
                && canonical_source.len() <= 128
                && !canonical_source.chars().any(char::is_control),
            "source `{}` has an invalid canonical identifier",
            source.name
        );
        anyhow::ensure!(
            source_scopes.insert((source.project.as_str(), canonical_source)),
            "source identifier `{canonical_source}` is duplicated in project `{}`",
            source.project
        );
        anyhow::ensure!(
            SUPPORTED_SOURCE_KINDS.contains(&source.kind.as_str()),
            "source `{}` has unsupported kind `{}`",
            source.name,
            source.kind
        );
        if !source.folders.is_empty() || !source.exclude_folders.is_empty() {
            anyhow::ensure!(
                source.kind == "apple-notes",
                "source `{}` may configure folders only for Apple Notes sources",
                source.name
            );
        }
        for (label, folders) in [
            ("Apple Notes folder", &source.folders),
            ("Apple Notes excluded folder", &source.exclude_folders),
        ] {
            anyhow::ensure!(
                folders.len() <= MAX_APPLE_NOTES_FOLDERS,
                "source `{}` configures more than {MAX_APPLE_NOTES_FOLDERS} {label}s",
                source.name
            );
            let mut names = HashSet::new();
            for folder in folders {
                anyhow::ensure!(
                    !folder.trim().is_empty()
                        && folder == folder.trim()
                        && folder.len() <= MAX_APPLE_NOTES_FOLDER_NAME_CHARS
                        && !folder.chars().any(char::is_control)
                        && names.insert(folder.as_str()),
                    "source `{}` has an invalid or duplicate {label} name",
                    source.name
                );
            }
        }
        anyhow::ensure!(
            !source.project.trim().is_empty(),
            "source `{}` requires a non-empty project",
            source.name
        );
        if source.kind == "website" {
            anyhow::ensure!(
                !source.enabled || !source.urls.is_empty(),
                "source `{}` requires at least one sitemap or page URL",
                source.name
            );
            anyhow::ensure!(
                source.urls.len() <= 64 && source.allowed_domains.len() <= 64,
                "source `{}` configures too many URLs or allowed domains",
                source.name
            );
            for url in &source.urls {
                anyhow::ensure!(
                    reqwest::Url::parse(url).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                    }),
                    "source `{}` has an invalid website URL `{url}`; use an absolute http(s) URL",
                    source.name
                );
            }
            for domain in &source.allowed_domains {
                let host = domain.strip_prefix('.').unwrap_or(domain);
                anyhow::ensure!(
                    !host.is_empty()
                        && host.len() <= 253
                        && host
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.')),
                    "source `{}` has an invalid allowed domain `{domain}`",
                    source.name
                );
            }
        } else {
            anyhow::ensure!(
                source.urls.is_empty() && source.allowed_domains.is_empty(),
                "source `{}` may configure urls and allowed_domains only for website sources",
                source.name
            );
        }
        if source.kind == "github" {
            if source.enabled {
                anyhow::ensure!(
                    !source.repositories.is_empty(),
                    "source `{}` requires at least one GitHub repository",
                    source.name
                );
                anyhow::ensure!(
                    source
                        .token_env
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
                        || source.token.is_some(),
                    "source `{}` requires a GitHub token file or token environment variable",
                    source.name
                );
            }
            for repository in &source.repositories {
                anyhow::ensure!(
                    valid_github_repository(repository),
                    "source `{}` has an invalid GitHub repository `{}`; use owner/name",
                    source.name,
                    repository
                );
            }
        }
        if matches!(source.kind.as_str(), "gitlab" | "gitlab-activity") && source.enabled {
            anyhow::ensure!(
                !source.repositories.is_empty(),
                "source `{}` requires at least one GitLab project",
                source.name
            );
            anyhow::ensure!(
                source.token.is_some()
                    || source
                        .token_env
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty()),
                "source `{}` requires a GitLab token file or token environment variable",
                source.name
            );
        }
        if source.kind == "discord" && source.enabled {
            anyhow::ensure!(
                source.token.is_some() && source.oauth_client.is_some(),
                "source `{}` requires a Discord RPC token file and OAuth client path",
                source.name
            );
            anyhow::ensure!(
                source.token_env.is_none(),
                "source `{}` cannot use token_env; Discord requires Desktop RPC paths",
                source.name
            );
        }
        if !workspace_ids.is_empty() {
            anyhow::ensure!(
                workspace_ids.contains(source.project.as_str()),
                "source `{}` uses unknown workspace `{}`",
                source.name,
                source.project
            );
        }
        if !source.communities.is_empty() || !source.community_names.is_empty() {
            anyhow::ensure!(
                source.kind == "buzz",
                "source `{}` may assign communities only for kind `buzz`; Slack teams use the `teams` fields",
                source.name
            );
        }
        anyhow::ensure!(
            source.communities.len() <= MAX_BUZZ_COMMUNITIES,
            "source `{}` assigns more than {MAX_BUZZ_COMMUNITIES} Buzz communities",
            source.name
        );
        anyhow::ensure!(
            source.community_names.len() == source.communities.len(),
            "source `{}` must keep Buzz community ids and names index-aligned",
            source.name
        );
        let mut community_ids = HashSet::new();
        for (index, community) in source.communities.iter().enumerate() {
            anyhow::ensure!(
                !community.is_empty()
                    && community.len() <= MAX_BUZZ_COMMUNITY_ID_CHARS
                    && community == community.trim()
                    && !community.chars().any(char::is_control),
                "source `{}` has an invalid Buzz community id at index {index}",
                source.name
            );
            anyhow::ensure!(
                community_ids.insert(community.as_str()),
                "source `{}` assigns Buzz community `{}` more than once",
                source.name,
                community
            );
            let name = &source.community_names[index];
            anyhow::ensure!(
                !name.trim().is_empty()
                    && name.len() <= MAX_BUZZ_COMMUNITY_NAME_CHARS
                    && !name.chars().any(char::is_control),
                "source `{}` has an invalid Buzz community name at index {index}",
                source.name
            );
        }
    }
    Ok(())
}

/// Strip exactly one matching pair of surrounding quotes (`"…"` or `'…'`).
/// Unpaired or mismatched quotes are part of the value: trimming every
/// leading and trailing quote independently turned `"abc'` into `abc` and
/// ate quotes that belong to the secret.
fn unquote_environment_value(value: &str) -> &str {
    for quote in ['"', '\''] {
        if value.len() >= 2
            && let Some(inner) = value
                .strip_prefix(quote)
                .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

fn valid_github_repository(value: &str) -> bool {
    let mut parts = value.trim().split('/');
    let owner = parts.next().unwrap_or_default();
    let repository = parts.next().unwrap_or_default();
    parts.next().is_none()
        && !owner.is_empty()
        && !repository.is_empty()
        && !matches!(owner, "." | "..")
        && !matches!(repository, "." | "..")
        && owner.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        && repository.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

// `host_str` brackets IPv6 literals (`[::1]`), so compare the parsed address
// instead of the raw string.
fn is_loopback_host(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}

/// An HTTP client builder for a provider at `base_url`. A server on this
/// computer is contacted directly: a proxy cannot reach its loopback address.
/// Other providers keep the configured proxy.
pub fn provider_client_builder(base_url: &str) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    if reqwest::Url::parse(base_url).is_ok_and(|url| is_loopback_host(&url)) {
        builder.no_proxy()
    } else {
        builder
    }
}

/// Validate a provider base URL before a client can send credentials or
/// document-derived content. Local HTTP is limited to loopback; remote
/// providers must use HTTPS and may not hide credentials in URL components.
pub fn validate_provider_base_url(name: &str, value: &str) -> Result<()> {
    let url =
        reqwest::Url::parse(value).with_context(|| format!("{name} provider URL is invalid"))?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https"),
        "{name} provider URL must use HTTP or HTTPS"
    );
    anyhow::ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "{name} provider URL must not include credentials, query parameters, or a fragment"
    );
    let loopback = is_loopback_host(&url);
    anyhow::ensure!(
        url.scheme() != "http" || loopback,
        "{name} remote provider URL must use HTTPS"
    );
    Ok(())
}

fn open_secret_file(path: &Path) -> Result<std::fs::File> {
    anyhow::ensure!(
        !std::fs::symlink_metadata(path)?.file_type().is_symlink(),
        "environment file must not be a symlink: {}",
        path.display()
    );
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).with_context(|| {
        format!(
            "environment file is missing or inaccessible: {}",
            path.display()
        )
    })?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        !metadata.file_type().is_symlink(),
        "environment file must not be a symlink: {}",
        path.display()
    );
    anyhow::ensure!(
        metadata.file_type().is_file(),
        "environment file is not a regular file: {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = metadata.permissions().mode();
        anyhow::ensure!(
            mode & 0o077 == 0,
            "environment file must not be accessible by group or others: {}",
            path.display()
        );
    }
    Ok(file)
}

/// The XDG specification treats an empty value as unset and tells programs to
/// ignore a relative one. Honouring either would put the configuration and the
/// index in whatever directory the command was started from.
fn xdg_directory(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

pub fn default_config_path() -> PathBuf {
    xdg_directory(std::env::var_os("XDG_CONFIG_HOME"))
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("cortana/config.toml")
}

fn default_data_dir() -> PathBuf {
    xdg_directory(std::env::var_os("XDG_DATA_HOME"))
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"))
        .join("cortana")
}

fn default_embedding_url() -> String {
    "http://127.0.0.1:6999/v1".into()
}

fn default_embedding_model() -> String {
    "Qwen/Qwen3-Embedding-0.6B".into()
}

fn default_query_model_url() -> String {
    "http://127.0.0.1:8008/v1".into()
}

fn default_query_model() -> String {
    "auto-efficient".into()
}

const fn default_query_max_planned_queries() -> usize {
    4
}

const fn default_query_retrieval_limit() -> usize {
    10
}

const fn default_query_result_limit() -> usize {
    20
}

const fn default_query_candidate_multiplier() -> usize {
    8
}

const fn default_query_semantic_weight() -> f32 {
    1.0
}

const fn default_query_lexical_weight() -> f32 {
    1.2
}

const fn default_query_idf_weight() -> f32 {
    0.08
}

const fn default_query_recency_weight() -> f32 {
    0.1
}

const fn default_query_context_tokens() -> usize {
    8_000
}

const fn default_query_output_tokens() -> usize {
    1_200
}

const fn default_query_timeout() -> u64 {
    45
}

const fn default_answer_timeout() -> u64 {
    55
}

const fn default_query_concurrency() -> usize {
    4
}

const fn default_query_cache_entries() -> usize {
    10_000
}

const fn default_query_cache_ttl() -> u64 {
    3_600
}

const fn default_query_vector_cache_idle() -> u64 {
    600
}

const fn default_memory_max_active() -> usize {
    crate::memory::DEFAULT_MEMORY_MAX_ACTIVE
}

const fn default_memory_confidence() -> f32 {
    0.7
}

const fn default_memory_importance() -> f32 {
    0.5
}

const fn default_audit_max_events() -> usize {
    10_000
}

const fn default_auth_rate_limit_per_minute() -> u32 {
    120
}

const fn default_auth_rate_limit_burst() -> u32 {
    30
}

const fn default_auth_owner_unlimited() -> bool {
    true
}

fn default_secret_storage_backend() -> String {
    "file".into()
}

fn default_auth_scopes() -> Vec<String> {
    vec!["query".into(), "status".into()]
}

fn default_dimension() -> usize {
    1024
}

fn default_embedding_cache_entries() -> usize {
    250_000
}

fn default_embedding_request_timeout() -> u64 {
    180
}

fn default_embedding_request_concurrency() -> usize {
    4
}

fn default_embedding_startup_timeout() -> u64 {
    // The first Qwen/Metal load can take several minutes on a cold cache.
    300
}

fn default_embedding_memory_limit() -> u64 {
    4_096
}

fn default_reranker_startup_timeout() -> u64 {
    120
}

fn default_reranker_memory_limit() -> u64 {
    2_048
}

fn default_ingestion_max_documents() -> usize {
    2_000
}

fn default_ingestion_max_bytes() -> u64 {
    128 * 1024 * 1024
}

fn default_ingestion_max_duration() -> u64 {
    15 * 60
}

/// A successful source validation stays current for this long. The install
/// gate for recurring sync, `sync --require-validation`, and the readiness
/// `source-validation` check all refuse a validation older than the bound so a
/// revoked credential or changed scope cannot keep a stale record blessing the
/// schedule. `0` disables the freshness bound for read-only/manual checks;
/// recurring sync rejects it before installation or reconciliation.
fn default_validation_max_age_hours() -> u64 {
    168
}

fn default_sync_freshness_hours() -> u64 {
    48
}

fn default_ingestion_document_batch_size() -> usize {
    16
}

fn default_ingestion_request_concurrency() -> usize {
    1
}

fn default_connector_command() -> Vec<String> {
    // The `ingestion` extra installs pypdf; without it Drive PDFs fail full runs.
    vec![
        "uv".into(),
        "run".into(),
        "--extra".into(),
        "ingestion".into(),
        "python".into(),
        "-m".into(),
        "cortana.connectors".into(),
    ]
}

fn default_connector_timeout() -> u64 {
    6 * 60 * 60
}

fn default_enabled() -> bool {
    true
}

fn default_sensitive_file_exclusion() -> bool {
    true
}

fn deserialize_sources<'de, D>(deserializer: D) -> Result<Vec<SourceConfig>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;

    let values = Vec::<serde_json::Value>::deserialize(deserializer)?;
    values
        .into_iter()
        .map(|value| {
            let explicitly_enabled = value.get("enabled").is_some();
            let optional_chat = value
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|kind| matches!(kind, "slack" | "discord"));
            let mut source: SourceConfig =
                serde_json::from_value(value).map_err(D::Error::custom)?;
            if optional_chat && !explicitly_enabled {
                source.enabled = false;
            }
            Ok(source)
        })
        .collect()
}

fn default_project() -> String {
    "default".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_relative_xdg_directories_are_ignored() {
        assert_eq!(xdg_directory(None), None);
        assert_eq!(xdg_directory(Some("".into())), None);
        assert_eq!(xdg_directory(Some("relative/config".into())), None);
        let absolute = std::env::temp_dir();
        assert_eq!(
            xdg_directory(Some(absolute.clone().into_os_string())),
            Some(absolute)
        );
    }

    #[test]
    fn default_source_matches_a_source_with_only_required_keys() {
        let parsed: SourceConfig =
            serde_json::from_value(serde_json::json!({ "name": "", "kind": "" })).unwrap();
        assert_eq!(
            serde_json::to_value(SourceConfig::default()).unwrap(),
            serde_json::to_value(parsed).unwrap()
        );
    }

    fn reranker_config(endpoint: &str, managed: bool) -> String {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value["query"]["local_reranker"] = serde_json::json!({"endpoint":endpoint,"model":"cortana-managed/synthetic","revision":"r1","api_key_env":"CORTANA_MANAGED_RERANKER_TOKEN"});
        if managed {
            value["runtime"]["supervision"]["reranker"]["managed"] = serde_json::json!({"selection":{"catalog_digest":"a".repeat(64),"model_id":"synthetic/reranker","quantization":"fp32","runtime":"sentence-transformers","backend":"cpu","task":"rerank","context_tokens":512},"environment":"b".repeat(64),"adapter_sha256":"c".repeat(64)});
        }
        let config: Config = serde_json::from_value(value).unwrap();
        toml::to_string(&config).unwrap()
    }

    #[test]
    fn managed_reranker_moves_off_the_airplay_port() {
        let path = Path::new("/synthetic/cortana/config.toml");
        let migrated = Config::from_toml(
            &reranker_config(LEGACY_MANAGED_RERANKER_ENDPOINT, true),
            path,
        )
        .unwrap();
        assert_eq!(
            migrated.query.local_reranker.unwrap().endpoint,
            MANAGED_RERANKER_ENDPOINT
        );
        assert!(!MANAGED_RERANKER_ENDPOINT.contains(":7000/"));

        // A reranker the user runs on 7000 themselves is not rewritten.
        let unmanaged = Config::from_toml(
            &reranker_config(LEGACY_MANAGED_RERANKER_ENDPOINT, false),
            path,
        )
        .unwrap();
        assert_eq!(
            unmanaged.query.local_reranker.unwrap().endpoint,
            LEGACY_MANAGED_RERANKER_ENDPOINT
        );
        let custom = Config::from_toml(
            &reranker_config("http://127.0.0.1:7001/v1/rerank", true),
            path,
        )
        .unwrap();
        assert_eq!(
            custom.query.local_reranker.unwrap().endpoint,
            "http://127.0.0.1:7001/v1/rerank"
        );
    }

    #[test]
    fn managed_runtime_selection_round_trips_without_replacing_legacy_commands() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value["embedding"]["service"]["managed"] = serde_json::json!({"selection":{"catalog_digest":"a".repeat(64),"model_id":"synthetic/model","quantization":"fp32","runtime":"sentence-transformers","backend":"cpu","task":"embed","context_tokens":2048},"environment":"b".repeat(64),"adapter_sha256":"c".repeat(64)});
        let config: Config = serde_json::from_value(value).unwrap();
        assert_eq!(
            config
                .embedding
                .service
                .managed
                .as_ref()
                .unwrap()
                .selection
                .context_tokens,
            2048
        );
        assert!(config.embedding.service.command.is_empty());
        let encoded = toml::to_string(&config).unwrap();
        let reloaded: Config = toml::from_str(&encoded).unwrap();
        assert_eq!(
            reloaded
                .embedding
                .service
                .managed
                .as_ref()
                .unwrap()
                .environment,
            Some("b".repeat(64))
        );
        assert!(Config::default().embedding.service.managed.is_none());
        assert!(
            Config::default()
                .runtime
                .supervision
                .reranker
                .managed
                .is_none()
        );
    }

    #[test]
    fn website_sources_validate_urls_and_allowlist() {
        let parse = |source: &str| -> Result<()> {
            let config: Config = toml::from_str(&format!("[[sources]]\n{source}"))?;
            validate_source_definitions(&config)
        };
        parse(
            "name = \"docs\"\nkind = \"website\"\nurls = [\"https://docs.example.test/sitemap.xml\"]\nallowed_domains = [\".example.test\"]",
        )
        .expect("valid website source");
        let invalid = [
            "name = \"docs\"\nkind = \"website\"",
            "name = \"docs\"\nkind = \"website\"\nurls = [\"file:///etc/hosts\"]",
            "name = \"docs\"\nkind = \"website\"\nurls = [\"https://user:secret@docs.example.test/\"]",
            "name = \"docs\"\nkind = \"website\"\nurls = [\"https://docs.example.test/\"]\nallowed_domains = [\"bad domain\"]",
            "name = \"notes\"\nkind = \"filesystem\"\nroot = \"/tmp\"\nurls = [\"https://docs.example.test/\"]",
        ];
        for source in invalid {
            assert!(parse(source).is_err(), "{source}");
        }
        // Disabled sources may be saved before they are configured.
        parse("name = \"docs\"\nkind = \"website\"\nenabled = false").expect("disabled draft");
    }

    #[test]
    fn managed_worker_uses_exactly_one_runtime_descriptor() {
        let mut config = serde_json::json!({
            "selection": {
                "catalog_digest": "a".repeat(64), "model_id": "synthetic/embedding",
                "quantization": "q8_0", "runtime": "llama-cpp", "backend": "metal",
                "task": "embed", "context_tokens": 512
            },
            "native": {"package_id": "llama.cpp-macos-aarch64-metal", "version": "b12374"}
        });
        let validate = |value: &serde_json::Value| {
            serde_json::from_value::<ManagedRuntimeConfig>(value.clone())
                .map_err(anyhow::Error::from)
                .and_then(|parsed| parsed.validate())
        };
        validate(&config).unwrap();
        config["native"]["package_id"] = serde_json::json!("llama.cpp-linux-x86_64-cpu");
        config["selection"]["backend"] = serde_json::json!("cpu");
        validate(&config).unwrap();
        config["adapter_sha256"] = serde_json::json!("b".repeat(64));
        assert!(validate(&config).is_err());
        config.as_object_mut().unwrap().remove("adapter_sha256");
        config["native"]["package_id"] = serde_json::json!("../llama-server");
        assert!(validate(&config).is_err());
    }

    #[test]
    fn runtime_supervision_config_is_additive_and_reranker_is_opt_in() {
        let old_config: Config = toml::from_str("data_dir = \"/tmp/cortana\"").expect("old config");
        assert!(old_config.runtime.supervision.reranker.command.is_empty());
        assert_eq!(
            old_config
                .runtime
                .supervision
                .reranker
                .startup_timeout_seconds,
            120
        );

        let configured: Config = toml::from_str(
            r#"
            [runtime.supervision.reranker]
            command = ["rerankd", "--port", "7410"]
            health_url = "http://127.0.0.1:7410/health"
            startup_timeout_seconds = 90
            memory_limit_mb = 1536
            "#,
        )
        .expect("reranker config");
        assert_eq!(
            configured.runtime.supervision.reranker.command,
            ["rerankd", "--port", "7410"]
        );
        assert_eq!(
            configured
                .runtime
                .supervision
                .reranker
                .health_url
                .as_deref(),
            Some("http://127.0.0.1:7410/health")
        );
        assert_eq!(
            configured.runtime.supervision.reranker.memory_limit_mb,
            1536
        );
    }

    #[test]
    fn graph_edge_derivations_can_be_disabled_without_changing_storage_config() {
        let config: Config = toml::from_str(
            r#"
            [knowledge_graph]
            enabled_edge_kinds = ["contains", "references"]
            "#,
        )
        .expect("knowledge graph config");
        validate_source_definitions(&config).expect("released edge policy");
        assert_eq!(
            config.knowledge_graph.enabled_edge_kinds,
            vec![EdgeKind::Contains, EdgeKind::References]
        );
    }

    #[test]
    fn graph_edge_policy_rejects_duplicates_and_unreleased_inference() {
        for enabled_edge_kinds in [
            vec![EdgeKind::Contains, EdgeKind::Contains],
            vec![EdgeKind::Contains, EdgeKind::SemanticallyRelated],
            vec![EdgeKind::Contains, EdgeKind::Imports],
        ] {
            let config = Config {
                knowledge_graph: KnowledgeGraphConfig { enabled_edge_kinds },
                ..Config::default()
            };
            assert!(validate_source_definitions(&config).is_err());
        }
    }

    #[test]
    fn optional_chat_sources_require_explicit_enablement() {
        let config: Config = toml::from_str(
            r#"
            [[sources]]
            name = "team-slack"
            kind = "slack"

            [[sources]]
            name = "community-discord"
            kind = "discord"

            [[sources]]
            name = "notes"
            kind = "filesystem"

            [[sources]]
            name = "approved-slack"
            kind = "slack"
            enabled = true
            "#,
        )
        .expect("source defaults");
        assert!(!config.sources[0].enabled);
        assert!(!config.sources[1].enabled);
        assert!(config.sources[2].enabled);
        assert!(config.sources[3].enabled);
    }

    #[test]
    fn parses_configurable_sources() {
        let config: Config = toml::from_str(
            r#"
            [[sources]]
            name = "notes"
            kind = "apple-notes"
            project = "personal"
            max_content_chars = 12345
            max_documents = 100
            max_bytes = 2048
            max_duration_seconds = 30

            [[sources]]
            name = "code"
            kind = "filesystem"
            root = "/tmp/project"
            source = "code"
            exclude_sensitive_files = false
            secret_policy = "skip"

            [[sources]]
            name = "github-code"
            kind = "github"
            project = "work"
            repositories = ["Acme/Project"]
            token_env = "GITHUB_TOKEN"

            [[sources]]
            name = "community"
            kind = "discord"
            project = "community"
            channels = ["175928847299117064"]
            servers = ["175928847299117063"]
            token = "/tmp/cortana/discord-rpc-token.json"
            oauth_client = "/tmp/cortana/discord-rpc-client.json"

            [[sources]]
            name = "team-slack"
            kind = "slack"
            project = "work"
            channels = ["C0123456789"]
            teams = ["T0123456789"]
            team_names = ["Acme Engineering"]
            token_env = "SLACK_BOT_TOKEN"

            [[sources]]
            name = "agent-buzz"
            kind = "buzz"
            project = "agents"
            root = "/Users/example/Library/Application Support/xyz.block.buzz.app"
            communities = ["builtin-team:welcome", "team:research"]
            community_names = ["Welcome Team", "Research"]
            "#,
        )
        .expect("valid source config");

        assert_eq!(config.sources.len(), 6);
        assert!(config.sources[0].enabled);
        assert_eq!(config.sources[0].max_content_chars, Some(12_345));
        assert_eq!(config.sources[0].max_documents, Some(100));
        assert_eq!(config.sources[0].max_bytes, Some(2_048));
        assert_eq!(config.sources[0].max_duration_seconds, Some(30));
        assert_eq!(config.sources[1].source.as_deref(), Some("code"));
        assert!(!config.sources[1].exclude_sensitive_files);
        assert!(config.sources[2].exclude_sensitive_files);
        assert_eq!(config.sources[0].secret_policy, SecretPolicy::Redact);
        assert_eq!(config.sources[1].secret_policy, SecretPolicy::Skip);
        assert_eq!(config.sources[2].repositories, ["Acme/Project"]);
        assert_eq!(
            config.sources[3].servers,
            ["175928847299117063"],
            "per-workspace Discord server assignment must round-trip"
        );
        assert_eq!(config.sources[3].channels, ["175928847299117064"]);
        assert_eq!(
            config.sources[4].teams,
            ["T0123456789"],
            "per-workspace Slack team assignment must round-trip"
        );
        assert_eq!(
            config.sources[4].team_names,
            ["Acme Engineering"],
            "persisted Slack team names must round-trip"
        );
        assert_eq!(config.sources[4].channels, ["C0123456789"]);
        assert_eq!(
            config.sources[5].communities,
            ["builtin-team:welcome", "team:research"],
            "per-workspace Buzz community assignment must round-trip"
        );
        assert_eq!(
            config.sources[5].community_names,
            ["Welcome Team", "Research"],
            "persisted Buzz community names must round-trip"
        );
        assert_eq!(config.ingestion.max_documents_per_source, 2_000);
        assert_eq!(config.ingestion.max_bytes_per_source, 128 * 1024 * 1024);
        assert_eq!(config.ingestion.request_concurrency, 1);
        assert_eq!(config.ingestion.validation_max_age_hours, 168);
        assert_eq!(config.ingestion.sync_freshness_hours, 48);
        validate_source_definitions(&config).expect("source definitions are safe");
    }

    #[test]
    fn enabled_github_sources_require_a_safe_allowlist_and_token_name() {
        let mut config = Config::default();
        config.sources.push(SourceConfig {
            name: "github-code".into(),
            kind: "github".into(),
            project: "work".into(),
            repositories: vec!["acme/project".into()],
            token_env: Some("GITHUB_TOKEN".into()),
            ..SourceConfig::default()
        });
        validate_source_definitions(&config).expect("valid GitHub source");

        config.sources[0].repositories = vec!["https://github.com/acme/project".into()];
        assert!(validate_source_definitions(&config).is_err());
        config.sources[0].repositories = vec!["acme/project".into()];
        config.sources[0].token_env = None;
        assert!(validate_source_definitions(&config).is_err());
        config.sources[0].token = Some(PathBuf::from(
            "/Users/example/.config/cortana/github-token.json",
        ));
        validate_source_definitions(&config)
            .expect("GitHub token file is an accepted credential path");
    }

    #[test]
    fn enabled_discord_sources_require_desktop_rpc_paths_without_token_env() {
        let mut config = Config::default();
        config.sources.push(SourceConfig {
            name: "community".into(),
            kind: "discord".into(),
            project: "community".into(),
            channels: vec!["123456789".into()],
            token_env: Some("DISCORD_TOKEN_ENV_SHOULD_FAIL".into()),
            token: Some(PathBuf::from(
                "/Users/example/.config/cortana/discord-token.json",
            )),
            oauth_client: Some(PathBuf::from(
                "/Users/example/.config/cortana/discord-client.json",
            )),
            ..SourceConfig::default()
        });
        assert!(
            validate_source_definitions(&config)
                .expect_err("Discord token environment configuration must be rejected")
                .to_string()
                .contains("cannot use token_env")
        );
        config.sources[0].token_env = None;
        validate_source_definitions(&config).expect("Desktop RPC paths are valid");
    }

    #[test]
    fn rejects_ambiguous_or_unsafe_source_definitions() {
        for source_block in [
            r#"
            [[sources]]
            name = "../escape"
            kind = "filesystem"
            project = "work"
            "#,
            r#"
            [[sources]]
            name = "notes"
            kind = "filesystem"
            project = "work"

            [[sources]]
            name = "notes"
            kind = "filesystem"
            project = "personal"
            "#,
            r#"
            [[sources]]
            name = "drive"
            kind = "filesystem"
            project = "work"
            source = "shared"

            [[sources]]
            name = "code"
            kind = "filesystem"
            project = "work"
            source = "shared"
            "#,
            r#"
            [[sources]]
            name = "notes"
            kind = "future-connector"
            project = "work"
            "#,
            r#"
            [[sources]]
            name = "notes"
            kind = "filesystem"
            project = "work"
            source = " notes "
            "#,
            r#"
            [[sources]]
            name = "notes"
            kind = "filesystem"
            project = "work"
            source = "   "
            "#,
            r#"
            [[sources]]
            name = "notes"
            kind = "filesystem"
            project = "work"
            source = "line\nbreak"
            "#,
            r#"
            [[sources]]
            name = "agent-buzz"
            kind = "buzz"
            project = "agents"
            communities = ["team:research"]
            "#,
            r#"
            [[sources]]
            name = "agent-buzz"
            kind = "buzz"
            project = "agents"
            communities = ["team:research"]
            community_names = []
            "#,
            r#"
            [[sources]]
            name = "agent-buzz"
            kind = "buzz"
            project = "agents"
            communities = ["team:research", "team:research"]
            community_names = ["Research", "Research Again"]
            "#,
            r#"
            [[sources]]
            name = "agent-buzz"
            kind = "buzz"
            project = "agents"
            communities = ["team:research"]
            community_names = [""]
            "#,
            r#"
            [[sources]]
            name = "team-slack"
            kind = "slack"
            project = "work"
            communities = ["team:research"]
            community_names = ["Research"]
            "#,
        ] {
            let config: Config = toml::from_str(source_block).expect("fixture config");
            assert!(validate_source_definitions(&config).is_err());
        }
    }

    #[test]
    fn rejects_unrepresentable_validation_freshness_bounds() {
        let mut config = Config::default();
        config.ingestion.validation_max_age_hours = MAX_VALIDATION_MAX_AGE_HOURS + 1;
        let error = validate_source_definitions(&config).expect_err("bound must fit chrono");
        assert!(error.to_string().contains("validation_max_age_hours"));
    }

    #[test]
    fn rejects_unrepresentable_sync_freshness_bounds() {
        let mut config = Config::default();
        config.ingestion.sync_freshness_hours = MAX_SYNC_FRESHNESS_HOURS + 1;
        let error = validate_source_definitions(&config).expect_err("bound must fit chrono");
        assert!(error.to_string().contains("sync_freshness_hours"));
    }

    #[test]
    fn reserves_enough_memory_for_the_default_local_embedding_model() {
        assert_eq!(Config::default().embedding.service.memory_limit_mb, 4_096);
    }

    #[test]
    fn allows_time_for_the_default_local_embedding_model_to_start() {
        assert_eq!(
            Config::default().embedding.service.startup_timeout_seconds,
            300
        );
    }

    #[test]
    fn github_repositories_reject_dot_segments() {
        assert!(valid_github_repository("owner/repo.name"));
        for invalid in [
            "./repo", "../repo", "owner/.", "owner/..", "owner/", "/repo", "a/b/c",
        ] {
            assert!(!valid_github_repository(invalid), "{invalid}");
        }
    }

    #[test]
    fn environment_values_strip_only_one_matching_quote_pair() {
        assert_eq!(unquote_environment_value("\"abc\""), "abc");
        assert_eq!(unquote_environment_value("'abc'"), "abc");
        assert_eq!(unquote_environment_value("\"abc'"), "\"abc'");
        assert_eq!(unquote_environment_value("'abc"), "'abc");
        assert_eq!(unquote_environment_value("\"\"abc\"\""), "\"abc\"");
        assert_eq!(unquote_environment_value("abc'"), "abc'");
        assert_eq!(unquote_environment_value("\""), "\"");
        assert_eq!(unquote_environment_value("''"), "");
    }

    #[tokio::test]
    async fn only_remote_providers_are_contacted_through_the_configured_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn answering(body: &'static str) -> std::net::SocketAddr {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let _ = stream.read(&mut [0_u8; 1024]).await.unwrap();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(reply.as_bytes()).await.unwrap();
                }
            });
            address
        }

        if std::env::var_os("CORTANA_TEST_PROVIDER_PROXY").is_none() {
            // The proxy variables are process-wide: check them in a child.
            let proxy = format!("http://{}", answering("proxy").await);
            let output = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "config::tests::only_remote_providers_are_contacted_through_the_configured_proxy",
                ])
                .env("CORTANA_TEST_PROVIDER_PROXY", "1")
                .env("HTTP_PROXY", &proxy)
                .env("http_proxy", &proxy)
                .env("NO_PROXY", "")
                .env("no_proxy", "")
                .output()
                .await
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        let local = format!("http://{}/v1", answering("local").await);
        for (url, expected) in [
            (local.as_str(), "local"),
            ("http://provider.example.test/v1", "proxy"),
        ] {
            let client = provider_client_builder(url).build().unwrap();
            let response = client.get(url).send().await.unwrap();
            assert_eq!(response.text().await.unwrap(), expected, "{url}");
        }
    }

    #[test]
    fn provider_urls_allow_loopback_http_and_require_secure_remote_transport() {
        assert!(validate_provider_base_url("embedding", "http://127.0.0.1:6999/v1").is_ok());
        assert!(validate_provider_base_url("embedding", "http://[::1]:6999/v1").is_ok());
        assert!(validate_provider_base_url("embedding", "http://localhost:6999/v1").is_ok());
        assert!(validate_provider_base_url("embedding", "http://[::2]:6999/v1").is_err());
        assert!(validate_provider_base_url("embedding", "http://10.0.0.1:6999/v1").is_err());
        assert!(validate_provider_base_url("query", "https://api.example.test/v1").is_ok());
        for value in [
            "http://api.example.test/v1",
            "https://user:secret@api.example.test/v1",
            "https://api.example.test/v1?token=secret",
            "https://api.example.test/v1#fragment",
        ] {
            assert!(
                validate_provider_base_url("provider", value).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn parses_workspace_metadata_without_changing_source_scopes() {
        let config: Config = toml::from_str(
            r##"
            [[workspaces]]
            id = "personal"
            name = "Personal"
            account_label = "me@example.com"
            color = "#E8A83B"

            [[sources]]
            name = "mail"
            kind = "gmail"
            project = "personal"
            "##,
        )
        .expect("valid workspace configuration");

        assert_eq!(config.workspaces.len(), 1);
        assert_eq!(config.workspaces[0].id, "personal");
        assert_eq!(
            config.workspaces[0].account_label.as_deref(),
            Some("me@example.com")
        );
        assert_eq!(config.sources[0].project, "personal");
    }

    #[test]
    fn buzz_community_assignment_is_bounded_and_aligned() {
        let mut config = Config::default();
        config.sources.push(SourceConfig {
            name: "agent-buzz".into(),
            kind: "buzz".into(),
            project: "agents".into(),
            root: Some(PathBuf::from(
                "/Users/example/Library/Application Support/xyz.block.buzz.app",
            )),
            communities: vec!["builtin-team:welcome".into(), "team:research".into()],
            community_names: vec!["Welcome Team".into(), "Research".into()],
            ..SourceConfig::default()
        });
        validate_source_definitions(&config).expect("aligned Buzz assignment is valid");

        config.sources[0].communities.push("x".repeat(129));
        config.sources[0].community_names.push("Oversized".into());
        let error = validate_source_definitions(&config).expect_err("oversized id must fail");
        assert!(error.to_string().contains("invalid Buzz community id"));
        config.sources[0].communities.pop();
        config.sources[0].community_names.pop();

        config.sources[0].community_names = Vec::new();
        let error = validate_source_definitions(&config).expect_err("misaligned names must fail");
        assert!(error.to_string().contains("index-aligned"));
        config.sources[0].community_names = vec!["Welcome Team".into(), "Research".into()];

        config.sources[0].communities[0] = "team:research".into();
        let error = validate_source_definitions(&config).expect_err("duplicate id must fail");
        assert!(error.to_string().contains("more than once"));
        config.sources[0].communities[0] = "builtin-team:welcome".into();

        config.sources[0].kind = "slack".into();
        let error = validate_source_definitions(&config).expect_err("non-buzz kind must fail");
        assert!(error.to_string().contains("only for kind `buzz`"));

        config.sources[0].kind = "buzz".into();
        config.sources[0].communities = (0..=MAX_BUZZ_COMMUNITIES)
            .map(|index| format!("team-{index:03}"))
            .collect();
        config.sources[0].community_names = config.sources[0]
            .communities
            .iter()
            .map(|id| format!("Team {id}"))
            .collect();
        let error = validate_source_definitions(&config).expect_err("count bound must fail");
        assert!(error.to_string().contains("more than 100 Buzz communities"));
    }

    #[test]
    fn source_acl_defaults_to_its_workspace_and_preserves_explicit_labels() {
        let mut source = SourceConfig {
            name: "notes".into(),
            kind: "apple-notes".into(),
            project: "personal".into(),
            ..SourceConfig::default()
        };
        assert_eq!(source.effective_acl(), vec!["personal"]);

        source.acl = vec!["shared".into(), "personal".into(), "shared".into()];
        assert_eq!(source.effective_acl(), vec!["shared", "personal"]);
    }

    #[test]
    fn apple_notes_folder_filters_are_exact_and_kind_scoped() {
        let mut config = Config::default();
        let mut source = SourceConfig {
            name: "personal-notes".into(),
            kind: "apple-notes".into(),
            project: "personal".into(),
            folders: vec!["Nifty League".into()],
            exclude_folders: vec!["The Pink Binder".into()],
            ..SourceConfig::default()
        };
        config.sources.push(source.clone());
        validate_source_definitions(&config).expect("Apple Notes folder filters are valid");

        source.kind = "filesystem".into();
        config.sources[0] = source;
        let error = validate_source_definitions(&config).expect_err("folders are Apple Notes-only");
        assert!(error.to_string().contains("only for Apple Notes"));
    }

    #[cfg(unix)]
    #[test]
    fn resolves_relative_environment_files_against_the_config_directory() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary directory");
        let config_path = directory.path().join("config.toml");
        let secret_path = directory.path().join("secrets.env");
        std::fs::write(&secret_path, "CORTANA_RELATIVE_SECRET=loaded\n").expect("write secrets");
        std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600))
            .expect("secure secrets");
        std::fs::write(&config_path, "[runtime]\nenv_file = \"secrets.env\"\n")
            .expect("write config");

        let mut config = Config::load(Some(&config_path)).expect("load config");
        config.load_environment().expect("load relative secrets");
        assert_eq!(
            config.runtime.env_file.as_deref(),
            Some(secret_path.as_path())
        );
        assert_eq!(
            config.environment.get("CORTANA_RELATIVE_SECRET"),
            Some(&"loaded".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_environment_files_with_broad_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("secrets.env");
        std::fs::write(&path, "CORTANA_TEST_VALUE=secret\n").expect("write secrets");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("set permissions");
        let mut config = Config {
            runtime: RuntimeConfig {
                env_file: Some(path),
                ..RuntimeConfig::default()
            },
            ..Config::default()
        };
        assert!(config.load_environment().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn bounded_environment_loading_rejects_oversized_files_before_applying_values() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runtime.env");
        std::fs::write(&path, "SYNTHETIC_BOUNDED_VALUE=example\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut config = Config::default();
        config.runtime.env_file = Some(path);
        assert!(config.load_environment_bounded(8).is_err());
        assert!(config.environment.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn loads_private_environment_file_without_mutating_process_environment() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("secrets.env");
        std::fs::write(&path, "CORTANA_TEST_PRIVATE=loaded\n").expect("write secrets");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("set permissions");
        let mut config = Config {
            runtime: RuntimeConfig {
                env_file: Some(path),
                ..RuntimeConfig::default()
            },
            ..Config::default()
        };
        config.load_environment().expect("load environment");
        assert_eq!(
            config.environment.get("CORTANA_TEST_PRIVATE"),
            Some(&"loaded".into())
        );
        assert!(std::env::var_os("CORTANA_TEST_PRIVATE").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_ambiguous_or_untransportable_environment_entries() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("secrets.env");
        std::fs::write(
            &path,
            b"CORTANA_DUPLICATE=first\nCORTANA_DUPLICATE=second\n",
        )
        .expect("write duplicate secrets");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("secure duplicate fixture");
        let mut config = Config {
            runtime: RuntimeConfig {
                env_file: Some(path.clone()),
                ..RuntimeConfig::default()
            },
            ..Config::default()
        };
        let duplicate = config
            .load_environment()
            .expect_err("duplicate environment names must fail closed");
        assert!(
            duplicate
                .to_string()
                .contains("duplicate environment variable")
        );

        std::fs::write(&path, b"CORTANA_NUL=bad\0value\n").expect("write NUL secret");
        let nul = config
            .load_environment()
            .expect_err("NUL environment values cannot cross a process boundary");
        assert!(nul.to_string().contains("contains NUL"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_environment_files() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let directory = tempfile::tempdir().expect("temporary directory");
        let target = directory.path().join("real-secrets.env");
        std::fs::write(&target, "CORTANA_TEST_LINKED=secret\n").expect("write secrets");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
            .expect("set permissions");
        let linked = directory.path().join("secrets.env");
        symlink(&target, &linked).expect("symlink secrets");
        let mut config = Config {
            runtime: RuntimeConfig {
                env_file: Some(linked),
                ..RuntimeConfig::default()
            },
            ..Config::default()
        };

        let error = config
            .load_environment()
            .expect_err("symlinked environment files must fail");
        assert!(error.to_string().contains("must not be a symlink"));
    }
    #[test]
    fn workspace_configuration_has_no_count_cap() {
        // Issue #2097: the three-workspace UX cap was removed after the
        // 25-workspace scale/isolation proof. The configuration layer must
        // accept any bounded workspace count without dropping entries.
        let mut config = Config::default();
        for index in 0..12 {
            config.workspaces.push(crate::config::WorkspaceConfig {
                id: format!("workspace-{index}"),
                name: format!("Workspace {index}"),
                account_label: None,
                color: None,
            });
        }
        let document = toml::to_string(&config).expect("serialize configuration");
        let parsed: Config = toml::from_str(&document).expect("parse configuration");
        assert_eq!(parsed.workspaces.len(), 12);
        for index in 0..12 {
            assert!(
                parsed
                    .workspaces
                    .iter()
                    .any(|workspace| workspace.id == format!("workspace-{index}")),
                "workspace-{index} was dropped"
            );
        }
    }
}
