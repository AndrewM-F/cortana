use super::*;
use clap::builder::{PathBufValueParser, TypedValueParser};

#[derive(Debug, Parser)]
#[command(name = "cortana", version, about = "Your own knowledge stack, managed")]
pub(crate) struct Cli {
    // Made absolute once: a bare `config.toml` has no parent directory, and the
    // environment file and lock beside it are found through the parent.
    #[arg(
        long,
        global = true,
        env = "CORTANA_CONFIG",
        value_parser = PathBufValueParser::new().try_map(std::path::absolute)
    )]
    pub(crate) config: Option<PathBuf>,
    #[arg(long, global = true, help = "Use deterministic local test embeddings")]
    pub(crate) offline: bool,
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Create a safe local configuration and data directory.
    Init {
        #[arg(long)]
        connector_command: Option<PathBuf>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Securely migrate reusable sources and credentials from a Hermes installation.
    MigrateHermes {
        #[arg(long)]
        hermes_home: Option<PathBuf>,
        #[arg(long)]
        developer_root: Option<PathBuf>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        connector_command: Option<PathBuf>,
        #[arg(long = "google-account")]
        google_accounts: Vec<String>,
        #[arg(long = "slack-channel")]
        slack_channels: Vec<String>,
        #[arg(
            long,
            help = "Replace an existing Cortana configuration and migrated files"
        )]
        force: bool,
    },
    /// Inspect hardware without loading configuration or starting services.
    Hardware {
        #[arg(long)]
        json: bool,
        /// Directory whose volume capacity should be reported.
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Plan and manage the pinned standalone Python bootstrap.
    Runtime {
        #[command(subcommand)]
        action: RuntimeAction,
    },
    /// Issue, list, rotate or revoke managed agent credentials on the running local API.
    Principal {
        #[arg(long, default_value = "127.0.0.1:7331")]
        address: std::net::SocketAddr,
        #[command(subcommand)]
        action: super::principals::PrincipalAction,
    },
    /// Print the registered HTTP routes as JSON without starting a server.
    HttpReference,
    /// Configure Claude Code, Codex or Adea with a scoped Cortana connection.
    Connect(super::connect::ConnectArgs),
    /// Inspect a release-signed model catalog without starting services.
    Models {
        #[command(flatten)]
        catalog: ModelCatalogSource,
        #[command(subcommand)]
        action: ModelAction,
    },
    /// Validate configuration, storage, and the embedding provider.
    Doctor {
        #[arg(
            long,
            help = "Report structured, bounded diagnostics without ordinary startup"
        )]
        json: bool,
    },
    /// Remove configured sources; indexed evidence is retained unless --purge is set.
    Source {
        #[command(subcommand)]
        action: SourceAction,
    },
    /// Adopt a reviewed embedding generation without rebuilding indexed documents.
    MigrateEmbedding {
        #[arg(long, value_name = "FINGERPRINT")]
        from: String,
        #[arg(long, help = "Confirm the metadata and derived-cache migration")]
        force: bool,
    },
    /// Re-embed every indexed chunk and atomically adopt a new generation.
    RebuildEmbeddings {
        #[arg(long, value_name = "FINGERPRINT")]
        from: String,
        #[arg(
            long,
            help = "Confirm a full-corpus re-embedding and recovery snapshot"
        )]
        force: bool,
    },
    /// Run deterministic retrieval and answer quality gates in an isolated temporary index.
    Eval {
        #[arg(long, help = "Use a custom synthetic evaluation fixture")]
        fixture: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with_all = ["fixture", "model", "memory", "memory_private_evidence"],
            help = "Evaluate large-corpus knowledge navigation and released graph edges"
        )]
        knowledge: bool,
        #[arg(
            long,
            conflicts_with = "knowledge",
            help = "Evaluate planner+synthesis against the configured query model"
        )]
        model: bool,
        #[arg(
            long,
            conflicts_with = "model",
            help = "Evaluate native memory-intelligence quality and safety gates"
        )]
        memory: bool,
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with_all = ["model", "memory", "fixture"],
            help = "Verify an externally approved private-memory evidence record"
        )]
        memory_private_evidence: Option<PathBuf>,
    },
    /// Check production dependencies without starting or scheduling ingestion.
    Readiness {
        #[arg(long, default_value = "http://127.0.0.1:7331")]
        api_url: String,
        #[arg(long, default_value_t = 48)]
        max_backup_age_hours: u64,
        #[arg(
            long,
            default_value_t = cortana::readiness::READINESS_STORAGE_TIMEOUT_DEFAULT_SECONDS,
            value_parser = clap::value_parser!(u64).range(1..=300),
            help = "Bound SQLite integrity and backup verification probes in seconds; timeout fails readiness closed"
        )]
        storage_timeout_seconds: u64,
        #[arg(
            long,
            help = "Acknowledge an explicitly installed recurring sync service"
        )]
        allow_sync_service: bool,
    },
    /// Inspect or migrate legacy public document ACLs.
    Acl {
        #[command(subcommand)]
        action: AclAction,
    },
    /// Export the retained metadata-only audit trail for incident review.
    Audit {
        #[command(subcommand)]
        action: AuditAction,
    },
    /// Manage cryptographic device identity for future synchronized modes.
    Identity {
        #[command(subcommand)]
        action: IdentityAction,
    },
    /// Export and apply revisioned encrypted sync bundles between devices.
    SyncBundle {
        #[command(subcommand)]
        action: SyncBundleAction,
    },
    /// Experimental, parked: issue and verify connector fleet task grants (CLI only).
    Fleet {
        #[command(subcommand)]
        action: FleetAction,
    },
    /// Experimental, parked: manage the tenant control plane (CLI only).
    Tenant {
        #[command(subcommand)]
        action: TenantAction,
    },
    /// Experimental, parked: manage team workspaces, membership, and deletion (CLI only).
    Team {
        #[command(subcommand)]
        action: TeamAction,
    },
    /// Copy the store's chunk vectors to the configured `query.vector_backend`
    /// (Cloudflare Vectorize or pgvector), uploading new or changed vectors
    /// and deleting copies of removed chunks. Also migrates SQLite vectors to
    /// a new backend.
    PushVectors,
    /// Manage the schema migration ledger and maintenance gate.
    Migrations {
        #[command(subcommand)]
        action: MigrationsAction,
    },
    /// Run the local-only sync relay for this deployment's devices.
    Relay {
        /// Bind address; loopback by default, remote binds require a token.
        #[arg(long, default_value = "127.0.0.1:7442")]
        bind: String,
        /// Directory for the relay's own bounded bundle store.
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long, value_name = "VAR", default_value = "CORTANA_RELAY_TOKEN")]
        token_env: String,
    },
    /// Export authorized canonical documents as a derived Obsidian Markdown vault.
    ExportVault {
        #[arg(value_name = "DIRECTORY")]
        output: PathBuf,
        #[arg(
            long = "workspace",
            value_name = "NAME",
            required = true,
            help = "Explicit workspace to export; repeat to select more than one"
        )]
        workspaces: Vec<String>,
        #[arg(long, help = "Report the export plan without writing files")]
        dry_run: bool,
    },
    /// Create and verify an online SQLite snapshot.
    Backup {
        output: Option<PathBuf>,
        #[arg(long, default_value_t = 14)]
        keep: usize,
    },
    /// Run SQLite's full integrity check against the active index or a backup.
    Verify { input: Option<PathBuf> },
    /// Restore a verified snapshot, retaining a recovery copy of the current index.
    Restore {
        input: PathBuf,
        #[arg(long, help = "Confirm replacement of the current index")]
        force: bool,
    },
    /// Ingest normalized Document records from a JSON Lines file or stdin.
    /// The input is bounded to the normal 2,000-document/128 MiB/15-minute
    /// ingestion safety limits; split larger imports into reviewed batches.
    Ingest {
        #[arg(default_value = "-")]
        input: String,
    },
    /// Import trusted, pre-embedded Document records without calling an embedding provider.
    ImportEmbeddings {
        #[arg(default_value = "-")]
        input: String,
        #[arg(
            long,
            help = "Keep imported records absent from the completed input snapshot"
        )]
        no_reconcile: bool,
    },
    /// Incrementally ingest a code, notes, transcript, or document tree.
    SyncFiles {
        root: PathBuf,
        #[arg(long, default_value = "files")]
        source: String,
        #[arg(long, default_value = "default")]
        project: String,
        #[arg(
            long,
            help = "Inspect filesystem scope and budgets without writing data"
        )]
        plan: bool,
        #[arg(long, help = "Override the document budget for this run")]
        max_documents: Option<usize>,
        #[arg(long, help = "Override the content-byte budget for this run")]
        max_bytes: Option<u64>,
        #[arg(long, help = "Override the wall-clock budget for this run")]
        max_seconds: Option<u64>,
        #[arg(long, help = "Relative path to exclude; may be repeated")]
        exclude: Vec<String>,
    },
    /// Synchronize enabled sources declared in the configuration.
    Sync {
        #[arg(long)]
        source: Option<String>,
        #[arg(long, help = "Keep records missing from a completed source snapshot")]
        no_reconcile: bool,
        #[arg(
            long,
            requires = "source",
            conflicts_with_all = ["no_reconcile", "plan"],
            help = "Remove the indexed documents of --source if this sync still finds none; without it they are kept in case the drive or site is only unavailable"
        )]
        remove_emptied: bool,
        #[arg(
            long,
            help = "Inspect source scope and budgets without fetching or writing data"
        )]
        plan: bool,
        #[arg(long, help = "Override the per-source document budget for this run")]
        max_documents: Option<usize>,
        #[arg(
            long,
            help = "Override the per-source content-byte budget for this run"
        )]
        max_bytes: Option<u64>,
        #[arg(long, help = "Override the per-source wall-clock budget for this run")]
        max_seconds: Option<u64>,
        #[arg(
            long,
            help = "Require a current successful validation at equal or larger limits for the selected source, or for every enabled source when --source is omitted"
        )]
        require_validation: bool,
    },
    /// Fetch and validate one configured source without embedding or indexing it.
    /// Omitting overrides uses the safe 25-document, 5 MiB, 60-second preflight bounds.
    ValidateSource {
        source: String,
        #[arg(
            long,
            help = "Override the document budget for this validation (default: 25)"
        )]
        max_documents: Option<usize>,
        #[arg(
            long,
            help = "Override the content-byte budget for this validation (default: 5242880)"
        )]
        max_bytes: Option<u64>,
        #[arg(
            long,
            help = "Override the wall-clock budget for this validation (default: 60 seconds)"
        )]
        max_seconds: Option<u64>,
        #[arg(
            long,
            help = "Filesystem only: validate at most the requested budgets and record a bounded sample when the source is larger; a sampled validation never authorizes a full-corpus sync"
        )]
        sample: bool,
    },
    /// Check one configured source's path or credentials without indexing it or recording validation coverage.
    CheckSource { source: String },
    /// Authorize a configured Google source in the system browser without reading source data.
    AuthorizeGoogle { source: String },
    /// Authorize a configured GitHub source through the device flow without reading repository content.
    AuthorizeGithub { source: String },
    /// Authorize a configured Discord source through the running Discord Desktop client without reading server or channel data.
    AuthorizeDiscord { source: String },
    /// Authorize a configured Slack source in the system browser without reading workspace or message data.
    AuthorizeSlack { source: String },
    /// List bounded GitHub repositories visible to a configured source for selection.
    GithubRepositories { source: String },
    /// List bounded Discord guilds and channels visible to a configured source for selection.
    DiscordChannels { source: String },
    /// List the models advertised by the configured OpenAI-compatible provider for selection.
    ProviderModels {
        #[arg(long, value_enum)]
        kind: ProviderModelsKind,
    },
    /// List bounded Discord servers (guilds) visible to the authorized Discord Desktop client for per-workspace assignment.
    DiscordServers { source: String },
    /// List the bounded Slack workspace (team) a configured source's authorized user token is scoped to for per-workspace assignment.
    SlackWorkspaces { source: String },
    /// List the bounded Buzz communities recorded in a configured source's read-only agents/teams.json identity file for per-workspace assignment.
    BuzzCommunities { source: String },
    /// Search indexed evidence with semantic and lexical rank fusion.
    Search {
        query: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
    },
    /// Build a token-bounded, citation-ready context bundle for agents.
    Context {
        query: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(
            long,
            default_value_t = DEFAULT_CONTEXT_LIMIT,
            value_parser = clap::builder::RangedU64ValueParser::<usize>::new()
                .range(1u64..=retrieval::MAX_RESULT_LIMIT as u64)
        )]
        limit: usize,
        #[arg(
            long,
            value_parser = clap::builder::RangedU64ValueParser::<usize>::new()
                .range(context::MIN_CONTEXT_TOKENS as u64..=context::MAX_CONTEXT_TOKENS as u64)
        )]
        max_tokens: Option<usize>,
    },
    /// Create, recall, or redact explicit memories in Cortana's native store.
    Memory {
        #[command(subcommand)]
        action: MemoryAction,
    },
    /// Serve the HTTP query API.
    Serve {
        #[arg(long, default_value = "127.0.0.1:7331")]
        address: String,
        #[arg(
            long,
            value_name = "DIR",
            help = "Workspace build to serve [default: apps/web/dist, or the one installed with this binary]"
        )]
        web_dir: Option<PathBuf>,
        #[arg(long, help = "Serve only the JSON API")]
        no_web: bool,
        #[arg(
            long,
            help = "Require remote authentication and Host checks behind a loopback HTTPS proxy"
        )]
        allow_remote: bool,
        #[arg(
            long,
            requires = "allow_remote",
            help = "Allow unencrypted HTTP on a non-loopback address"
        )]
        allow_plaintext_remote: bool,
        #[arg(
            long,
            help = "Run as the App Library add-on installed under this data root (loopback lane)"
        )]
        addon_root: Option<PathBuf>,
    },
    /// Serve retrieval tools over MCP stdio.
    Mcp {
        /// Print the tool schemas and response limits without starting a server.
        #[arg(long, conflicts_with = "token_env")]
        reference_json: bool,
        #[arg(
            long,
            help = "Environment variable containing a configured scoped agent token"
        )]
        token_env: Option<String>,
    },
    /// Supervise the configured local OpenAI-compatible embedding process.
    EmbeddingService,
    /// Install, inspect, or remove the per-user background services.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum MemoryAction {
    /// Write one durable, provenance-bearing memory. Reusing --dedupe-key is idempotent.
    Remember {
        #[arg(long)]
        kind: String,
        #[arg(long, help = "Independent semantic type; defaults from --kind")]
        content_type: Option<String>,
        #[arg(long, help = "Independent working or durable retention tier")]
        retention_tier: Option<String>,
        #[arg(
            long,
            help = "Independent session, principal, workspace, or owner-global scope"
        )]
        scope: Option<String>,
        #[arg(long)]
        project: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        content: String,
        #[arg(long, default_value = "agent")]
        source: String,
        #[arg(long, default_value = "")]
        source_id: String,
        #[arg(long)]
        dedupe_key: Option<String>,
        #[arg(long)]
        confidence: Option<f32>,
        #[arg(long)]
        importance: Option<f32>,
        #[arg(long = "acl")]
        acl: Vec<String>,
        #[arg(long, help = "JSON provenance object (never store secrets here)")]
        provenance: Option<String>,
        #[arg(long)]
        supersedes_id: Option<String>,
        #[arg(long, help = "Optional RFC3339 expiry for short-lived working context")]
        valid_until: Option<String>,
    },
    /// Recall active memories with bounded lexical retrieval and ACL filtering.
    Recall {
        query: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        content_type: Option<String>,
        #[arg(long)]
        retention_tier: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(short = 'n', long, default_value_t = 10)]
        limit: usize,
    },
    /// Export bounded native memories as JSON, including redacted tombstones.
    Export {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        content_type: Option<String>,
        #[arg(long)]
        retention_tier: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(short = 'n', long, default_value_t = 10_000)]
        limit: usize,
    },
    /// Redact a memory while retaining its audit tombstone.
    Forget { id: String },
    /// Reflect over authorized active memory without mutating canonical records.
    Reflect {
        objective: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        content_type: Option<String>,
        #[arg(long)]
        retention_tier: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(short = 'n', long, default_value_t = 32)]
        limit: usize,
        #[arg(long, default_value_t = 2_048)]
        token_budget: usize,
        #[arg(long, default_value_t = 5_000)]
        deadline_ms: u64,
    },
    /// Propose, list, cancel, or redact bounded observations before promotion.
    Candidate {
        #[command(subcommand)]
        action: MemoryCandidateAction,
    },
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub(crate) enum MemoryCandidateAction {
    /// Submit a bounded observation proposal; this never writes canonical memory.
    Propose {
        #[arg(long)]
        observation_kind: String,
        #[arg(long)]
        content_type: String,
        #[arg(long)]
        retention_tier: String,
        #[arg(long)]
        scope: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        content: String,
        #[arg(long)]
        source: String,
        #[arg(long)]
        source_id: String,
        #[arg(long)]
        dedupe_key: Option<String>,
        #[arg(long)]
        confidence: f32,
        #[arg(long)]
        importance: f32,
        #[arg(long, default_value = "normal")]
        sensitivity: String,
        #[arg(long = "acl")]
        acl: Vec<String>,
        #[arg(long, help = "JSON provenance object")]
        provenance: String,
        #[arg(long)]
        expires_at: String,
    },
    /// List candidates visible to the local owner.
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        observation_kind: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        /// Print only this many of the newest candidates (at most 100).
        #[arg(short = 'n', long)]
        limit: Option<usize>,
    },
    /// Export bounded candidates, including lifecycle tombstones, for audit or backup.
    Export {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        observation_kind: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        /// Export only this many of the newest candidates (at most 10000).
        #[arg(short = 'n', long)]
        limit: Option<usize>,
    },
    /// Cancel a pending candidate.
    Cancel { id: String },
    /// Redact a pending candidate while retaining its tombstone.
    Redact { id: String },
    /// Classify a pending candidate against visible canonical memory without mutating it.
    Classify { id: String },
    /// Apply the versioned consolidation policy and print its explainable outcome.
    Consolidate {
        id: String,
        #[arg(
            long,
            help = "Enable policy-controlled automatic retention for this request"
        )]
        enabled: bool,
        #[arg(long, help = "Record explicit approval for review-required retention")]
        approve: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum ProviderModelsKind {
    Embedding,
    Query,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ServiceAction {
    /// Install and immediately bootstrap per-user macOS launchd, Linux systemd, or Windows Task Scheduler jobs.
    Install {
        #[arg(
            long,
            value_name = "DIR",
            help = "Workspace build to serve [default: apps/web/dist, or the one installed with this binary]"
        )]
        web_dir: Option<PathBuf>,
        #[arg(
            long,
            help = "Install the API service without serving the workspace assets"
        )]
        no_web: bool,
        #[arg(long)]
        working_directory: Option<PathBuf>,
        #[arg(long, default_value_t = 900)]
        sync_seconds: u64,
        #[arg(long, default_value_t = 86_400)]
        backup_seconds: u64,
        #[arg(long)]
        no_embedding_service: bool,
        #[arg(
            long,
            help = "Install the recurring sync job (disabled by default for safe query-only operation)"
        )]
        enable_sync_service: bool,
        #[arg(
            long,
            requires_all = ["vault_output", "vault_workspaces"],
            help = "Install an explicitly approved recurring derived-vault export"
        )]
        enable_vault_service: bool,
        #[arg(long, value_name = "DIR", requires = "enable_vault_service")]
        vault_output: Option<PathBuf>,
        #[arg(
            long = "vault-workspace",
            value_name = "ID",
            requires = "enable_vault_service"
        )]
        vault_workspaces: Vec<String>,
        #[arg(
            long,
            default_value_t = 86_400,
            value_parser = clap::value_parser!(u64).range(60..),
            requires = "enable_vault_service",
            help = "Interval for an explicitly approved recurring vault export"
        )]
        vault_seconds: u64,
    },
    /// Bring installed service definitions up to date after an update.
    ///
    /// Installs, enables and starts nothing, and restarts only a running service
    /// whose definition changed.
    Refresh {
        #[arg(long, help = "New sync interval; the installed one is kept otherwise")]
        sync_seconds: Option<u64>,
        #[arg(
            long,
            help = "New backup interval; the installed one is kept otherwise"
        )]
        backup_seconds: Option<u64>,
        #[arg(long, help = "Print a machine-readable report")]
        json: bool,
    },
    /// Print current background service states.
    Status {
        #[arg(long, help = "Print a machine-readable service report")]
        json: bool,
    },
    /// Start one installed background service.
    Start { service: ServiceName },
    /// Stop one background service without removing its configuration.
    Stop { service: ServiceName },
    /// Restart one installed background service.
    Restart { service: ServiceName },
    /// Stop and remove Cortana's per-user background services.
    Uninstall,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum ServiceName {
    Embedding,
    Server,
    Sync,
    Backup,
    Vault,
}

impl ServiceName {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Embedding => "embedding",
            Self::Server => "server",
            Self::Sync => "sync",
            Self::Backup => "backup",
            Self::Vault => "vault",
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum AclAction {
    /// Report public rows and preview explicit project-to-label mappings.
    Plan {
        #[arg(long = "project", value_name = "PROJECT=LABEL[,LABEL]")]
        projects: Vec<String>,
        #[arg(
            long,
            help = "Include every unmapped public project in the quarantine plan"
        )]
        quarantine_unmapped: bool,
    },
    /// Apply explicit project ACLs after source defaults agree.
    Apply {
        #[arg(long = "project", value_name = "PROJECT=LABEL[,LABEL]")]
        projects: Vec<String>,
        #[arg(
            long,
            help = "Assign unmapped public projects to the reserved quarantine ACL"
        )]
        quarantine_unmapped: bool,
        #[arg(long, help = "Confirm mutation of legacy public ACL rows")]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum AuditAction {
    /// Write retained audit metadata as JSON or newline-delimited JSON.
    Export {
        /// Destination path; omit to write the export to stdout.
        output: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = AuditExportFormat::Jsonl)]
        format: AuditExportFormat,
        #[arg(long, value_name = "COUNT")]
        limit: Option<usize>,
        #[arg(long, help = "Replace an existing destination file")]
        force: bool,
    },
}

pub(crate) const DEFAULT_RECOVERY_KEY_ENV: &str = "CORTANA_IDENTITY_RECOVERY_KEY";

#[derive(Clone, Debug, Subcommand)]
pub(crate) enum TenantAction {
    /// Provision a tenant data plane and register it.
    Provision {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long)]
        residency: String,
        #[arg(long, default_value = "cloud")]
        source_of_truth: String,
        #[arg(long)]
        store_path: PathBuf,
        #[arg(long, default_value_t = 1_000_000)]
        max_documents: u64,
        #[arg(long, default_value_t = 10 * 1024 * 1024 * 1024)]
        storage_quota_bytes: u64,
        #[arg(long, default_value_t = 90)]
        retention_days: u32,
    },
    /// List tenant records, including purge receipts.
    List {
        #[arg(long)]
        registry: PathBuf,
    },
    /// Suspend a tenant; the data plane will not open until reinstated.
    Suspend {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        tenant_id: String,
    },
    /// Reinstate a suspended tenant.
    Activate {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        tenant_id: String,
    },
    /// Record purge intent for a tenant.
    RequestPurge {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        tenant_id: String,
    },
    /// Destroy a tenant data plane and retain the purge receipt.
    Purge {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        tenant_id: String,
        /// Retype the tenant ID to confirm the irreversible purge.
        #[arg(long, value_name = "TENANT_ID")]
        confirm: String,
    },
    /// Control-plane lifecycle counts; no tenant content is shown.
    Status {
        #[arg(long)]
        registry: PathBuf,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub(crate) enum TeamAction {
    /// Create a workspace with the creator as owner; residency is pinned.
    CreateWorkspace {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long)]
        residency: String,
        #[arg(long)]
        store_path: PathBuf,
        #[arg(long)]
        owner_member_id: String,
    },
    /// List workspace records, including deletion receipts.
    List {
        #[arg(long)]
        registry: PathBuf,
    },
    /// Invite one member id at one role; admin or above.
    Invite {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        workspace_id: String,
        #[arg(long)]
        actor: String,
        #[arg(long)]
        invitee: String,
        #[arg(long, value_enum, default_value_t = TeamRoleArg::Contributor)]
        role: TeamRoleArg,
        #[arg(long, default_value_t = 3600)]
        ttl_seconds: i64,
    },
    /// Revoke a pending invitation; admin or above.
    RevokeInvitation {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        invitation_id: String,
        #[arg(long)]
        actor: String,
    },
    /// Accept an invitation as the invitee.
    AcceptInvitation {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        invitation_id: String,
        #[arg(long)]
        acceptor: String,
    },
    /// Remove a member; admin or above, owners only via deletion.
    RemoveMember {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        workspace_id: String,
        #[arg(long)]
        actor: String,
        #[arg(long)]
        member_id: String,
    },
    /// Leave a workspace as a non-owner member.
    Leave {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        workspace_id: String,
        #[arg(long)]
        member_id: String,
    },
    /// Print the effective role and allowed operations for a member.
    Access {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        workspace_id: String,
        #[arg(long)]
        member_id: String,
    },
    /// Record deletion intent; owner only.
    RequestDelete {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        workspace_id: String,
        #[arg(long)]
        actor: String,
    },
    /// Destroy the workspace data plane and retain the deletion receipt.
    Delete {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        workspace_id: String,
        #[arg(long)]
        actor: String,
        /// Retype the workspace ID to confirm the irreversible deletion.
        #[arg(long, value_name = "WORKSPACE_ID")]
        confirm: String,
    },
    /// Workspace lifecycle counts; no content is shown.
    Status {
        #[arg(long)]
        registry: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum TeamRoleArg {
    Reader,
    Contributor,
    Admin,
}

impl From<TeamRoleArg> for cortana::team::MemberRole {
    fn from(value: TeamRoleArg) -> Self {
        match value {
            TeamRoleArg::Reader => cortana::team::MemberRole::Reader,
            TeamRoleArg::Contributor => cortana::team::MemberRole::Contributor,
            TeamRoleArg::Admin => cortana::team::MemberRole::Admin,
        }
    }
}

#[derive(Clone, Debug, Subcommand)]
pub(crate) enum MigrationsAction {
    /// List recorded migrations newest-first.
    List,
    /// Record an applied migration; idempotent per id.
    Record {
        #[arg(long)]
        id: String,
        #[arg(long, help = "The migration ran inside a held maintenance window")]
        maintenance_gated: bool,
        #[arg(long, help = "The migration's contract promises reversibility")]
        reversible: bool,
    },
    /// Hold the maintenance gate for gated migrations.
    AcquireGate {
        #[arg(long)]
        reason: String,
    },
    /// Release the maintenance gate.
    ReleaseGate,
}

#[derive(Clone, Debug, Subcommand)]
pub(crate) enum FleetAction {
    /// Issue a signed, expiring task grant for one worker device.
    Issue {
        #[arg(long)]
        audience: String,
        #[arg(long)]
        job_id: String,
        #[arg(long)]
        capability: String,
        #[arg(long)]
        workspace: String,
        #[arg(long, value_delimiter = ',')]
        source_scope: Vec<String>,
        #[arg(long)]
        credential_reference: Option<String>,
        #[arg(long, default_value_t = 3600)]
        ttl_seconds: i64,
        #[arg(long, default_value_t = 1000)]
        max_documents: u32,
        #[arg(long, default_value_t = 64 * 1024 * 1024)]
        max_bytes: u64,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
    },
    /// Verify a task grant on a worker device and print its claims.
    Verify {
        /// Path to the grant JSON file.
        #[arg(long)]
        token_file: PathBuf,
    },
}
pub(crate) const DEFAULT_NEW_RECOVERY_KEY_ENV: &str = "CORTANA_IDENTITY_RECOVERY_NEW_KEY";

#[derive(Clone, Debug, Subcommand)]
pub(crate) enum IdentityAction {
    /// Create the account root and local device identity. The recovery key is
    /// printed exactly once and never stored.
    Init {
        /// Display name for this device.
        #[arg(long, default_value = "local")]
        name: String,
    },
    /// Print the public trust view; secrets are never printed.
    Show,
    /// Enroll a new device with freshly generated keypairs.
    Enroll {
        #[arg(long)]
        name: String,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
    },
    /// Replace a device's keypairs and advance its key version.
    Rotate {
        #[arg(long)]
        device_id: String,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
    },
    /// Revoke a device: it can never derive post-revocation purpose keys.
    Revoke {
        #[arg(long)]
        device_id: String,
    },
    /// Destroy a device's retained secret material in this store.
    Wipe {
        #[arg(long)]
        device_id: String,
    },
    /// Re-seal all identity material under a new recovery key.
    Recover {
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_NEW_RECOVERY_KEY_ENV)]
        new_recovery_key_env: String,
    },
    /// Rotate the account root secret and advance the key generation.
    RotateRoot {
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
    },
    /// Export a device's sealed credential plus the account trust view for
    /// pairing a new device. The file stays sealed; the recovery key travels
    /// with the owner, never inside the export. Set the recovery key when the
    /// export is for a device that is already paired.
    Export {
        #[arg(long)]
        device_id: String,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
    },
    /// Adopt an exported device credential into this store. Repeat with a new
    /// export, made with the recovery key set, to pick up rotated, added or
    /// revoked devices.
    Adopt {
        /// Path to the exported credential file.
        #[arg(long)]
        from: PathBuf,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub(crate) enum SyncBundleAction {
    /// Export pending encrypted changes for a peer device as a bundle file.
    Export {
        #[arg(long)]
        device_id: String,
        /// Destination bundle path; refuses to overwrite without --force.
        #[arg(long)]
        output: PathBuf,
        #[arg(long, help = "Replace an existing bundle file")]
        force: bool,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
        #[arg(long, default_value_t = 500)]
        limit: usize,
    },
    /// Import and atomically apply an encrypted bundle from a peer device.
    Import {
        /// Path to the bundle file.
        #[arg(long)]
        input: PathBuf,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
    },
    /// Print journal, watermark, freshness, and conflict status.
    Status,
    /// List sync conflicts, including the deterministic resolution taken.
    Conflicts {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// List bundles kept in quarantine because they contradict what the
    /// sender already delivered; nothing in them was applied.
    Quarantine {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Drop superseded journal entries every peer has acknowledged.
    Compact,
    /// Resolve a conflict by accepting the preserved remote payload.
    Resolve {
        #[arg(long)]
        conflict_id: i64,
        #[arg(
            long,
            help = "Keep the local version instead of applying the remote payload"
        )]
        keep_local: bool,
    },
    /// Seal and upload pending changes to a relay for one recipient device.
    Push {
        #[arg(long)]
        relay_url: String,
        #[arg(long)]
        device_id: String,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
        #[arg(long, value_name = "VAR", default_value = "CORTANA_RELAY_TOKEN")]
        token_env: String,
        #[arg(long, default_value_t = 500)]
        limit: usize,
    },
    /// Fetch, apply, and acknowledge bundles waiting for this device.
    Pull {
        #[arg(long)]
        relay_url: String,
        #[arg(long, value_name = "VAR", default_value = DEFAULT_RECOVERY_KEY_ENV)]
        recovery_key_env: String,
        #[arg(long, value_name = "VAR", default_value = "CORTANA_RELAY_TOKEN")]
        token_env: String,
    },
}

pub(crate) fn recovery_key_from_env(variable: &str) -> Result<String> {
    std::env::var(variable)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .with_context(|| {
            format!("set {variable} to the base64 recovery key printed at identity initialization")
        })
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum AuditExportFormat {
    Json,
    Jsonl,
}

pub(crate) const MAX_AUDIT_EXPORT_EVENTS: usize = 100_000;

#[derive(Debug, Subcommand)]
pub(crate) enum SourceAction {
    /// Remove configuration only; --purge also deletes the source's indexed evidence.
    Remove {
        name: String,
        /// Delete documents, chunks, vectors, code indexes and links in the source workspace.
        #[arg(long)]
        purge: bool,
        /// Preview the evidence counts without removing configuration or data.
        #[arg(long, requires = "purge")]
        plan: bool,
        /// Refuse deletion if configuration or store location changed after preview.
        #[arg(long, requires = "purge")]
        expected_fingerprint: Option<String>,
    },
}

#[derive(Debug, clap::Args)]
#[group(skip)]
#[command(group(clap::ArgGroup::new("catalog_source").required(true).multiple(false).args(["path", "release_catalog", "cached_catalog"])))]
pub(crate) struct ModelCatalogSource {
    #[arg(
        long = "catalog",
        value_name = "SIGNED_CATALOG",
        help = "Path to a release-signed model catalog"
    )]
    pub(crate) path: Option<PathBuf>,
    /// Fetch and verify the catalog published for this Cortana release.
    #[arg(long)]
    pub(crate) release_catalog: bool,
    /// Reverify a previously approved catalog without network access.
    #[arg(long, value_name = "SHA256", requires = "model_data_dir")]
    pub(crate) cached_catalog: Option<String>,
    /// Existing Cortana data directory holding the approved catalog cache.
    #[arg(long, value_name = "DIR", requires = "cached_catalog", conflicts_with_all = ["path", "release_catalog"])]
    pub(crate) model_data_dir: Option<PathBuf>,
    /// Require the signed catalog digest shown by the setup preview.
    #[arg(long, value_name = "SHA256")]
    pub(crate) expected_catalog_digest: Option<String>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ModelAction {
    /// List model identities, variants, checksums and license requirements as JSON.
    List,
    /// Recommend embedding and reranker pairs that fit this machine, as JSON.
    Recommend {
        #[arg(
            long,
            help = "Existing directory on the destination disk; no files are created"
        )]
        data_dir: Option<PathBuf>,
    },
    /// Inspect hardware, verified model metadata and recommendations for setup.
    SetupPlan {
        #[arg(long, help = "Destination directory; no files are created")]
        data_dir: PathBuf,
    },
    /// Verify an installed pair for guided activation without changing settings.
    ActivationPlan {
        #[command(flatten)]
        selection: ModelActivationArgs,
    },
    /// Record explicit acceptance of the named model's signed license identity.
    AcceptLicense {
        model: String,
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(
            long,
            required = true,
            help = "Accept the license shown by models list"
        )]
        accept: bool,
    },
    /// Download or resume a signed variant; Ctrl-C retains resumable partial files.
    Download {
        #[command(flatten)]
        selection: ModelSelection,
    },
    /// Inspect receipts and acceptance; this does not verify current file hashes.
    Status {
        model: String,
        #[arg(long)]
        data_dir: PathBuf,
    },
    /// Verify every installed file's current size and SHA-256 before use.
    Verify {
        #[command(flatten)]
        selection: ModelSelection,
    },
}

#[derive(Debug, clap::Args)]
pub(crate) struct ModelActivationArgs {
    #[arg(long)]
    pub(crate) data_dir: PathBuf,
    #[arg(long)]
    pub(crate) resources: PathBuf,
    #[arg(long)]
    pub(crate) embedding_model: String,
    #[arg(long)]
    pub(crate) embedding_quantization: String,
    #[arg(long, value_enum)]
    pub(crate) embedding_backend: NativeRuntimeBackend,
    #[arg(long)]
    pub(crate) reranker_model: String,
    #[arg(long)]
    pub(crate) reranker_quantization: String,
}

#[derive(Debug, clap::Args)]
pub(crate) struct ModelSelection {
    pub(crate) model: String,
    #[arg(long)]
    pub(crate) quantization: String,
    #[arg(long, help = "Existing Cortana data directory")]
    pub(crate) data_dir: PathBuf,
}

#[derive(Debug, Subcommand)]
pub(crate) enum RuntimeAction {
    /// Preview a pinned native runtime operation and its approval digest.
    NativePlan {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long, value_enum, default_value = "cpu")]
        backend: NativeInstallBackend,
        #[arg(long, value_enum, default_value = "install")]
        operation: RuntimeOperation,
    },
    /// Inspect the receipt and executable for one pinned native runtime.
    NativeStatus {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long, value_enum, default_value = "cpu")]
        backend: NativeInstallBackend,
    },
    /// Install a pinned native runtime from the archives in an approved plan.
    NativeInstall {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long, value_enum, default_value = "cpu")]
        backend: NativeInstallBackend,
        #[arg(long, required = true)]
        archive: Vec<PathBuf>,
        #[arg(long)]
        accept_plan: String,
        #[arg(long, hide = true)]
        cancel_file: Option<PathBuf>,
    },
    /// Remove the owned native runtime identified by an approved removal plan.
    NativeUninstall {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long, value_enum, default_value = "cpu")]
        backend: NativeInstallBackend,
        #[arg(long)]
        accept_plan: String,
    },
    /// List owned model environments without starting Python or checking model health.
    #[command(name = "environment-list")]
    EnvironmentList {
        #[arg(long)]
        data_dir: PathBuf,
    },
    /// Preview removal of one owned model environment and its eligible caches.
    #[command(name = "environment-uninstall-plan")]
    EnvironmentUninstallPlan {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        environment: String,
    },
    /// Remove the model environment identified by a fresh removal approval.
    #[command(name = "environment-uninstall")]
    EnvironmentUninstall {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        environment: String,
        #[arg(long)]
        accept_plan: String,
    },
    /// Install or reuse the exact managed model environment approved by its current plan.
    #[command(name = "environment-install")]
    EnvironmentInstall {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        resources: PathBuf,
        #[arg(long, value_enum, default_value = "cpu")]
        backend: RuntimeEnvironmentBackend,
        #[arg(long)]
        accept_plan: String,
        #[arg(long, hide = true)]
        cancel_file: Option<PathBuf>,
    },
    /// Preview a destination-bound model environment without installing it.
    #[command(name = "environment-plan")]
    EnvironmentPlan {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        resources: PathBuf,
        #[arg(long, value_enum, default_value = "cpu")]
        backend: RuntimeEnvironmentBackend,
    },
    /// Inspect an owned bootstrap installation without changing files.
    #[command(name = "bootstrap-status")]
    Status {
        #[arg(long)]
        data_dir: PathBuf,
    },
    /// Inspect the interpreter archive and exact installation approval digest.
    #[command(name = "bootstrap-plan")]
    Plan {
        #[arg(
            long,
            help = "Cortana data directory; it must exist before installation"
        )]
        data_dir: PathBuf,
        #[arg(long, value_enum, default_value = "install")]
        operation: RuntimeOperation,
    },
    /// Verify and install a downloaded interpreter archive using its approved plan.
    #[command(name = "bootstrap-install")]
    Install {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        archive: PathBuf,
        #[arg(long, hide = true)]
        cancel_file: Option<PathBuf>,
        #[arg(long)]
        accept_plan: String,
    },
    /// Remove only the bootstrap installation identified by an approved plan.
    #[command(name = "bootstrap-uninstall")]
    Uninstall {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        accept_plan: String,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum RuntimeOperation {
    Install,
    Uninstall,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum NativeRuntimeBackend {
    Cpu,
    Metal,
}

/// Backends with a pinned native bundle that `runtime native-*` can plan.
/// Accelerated bundles resolve only when the hardware probe verifies them.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum NativeInstallBackend {
    Cpu,
    Metal,
    Vulkan,
    Rocm,
    Openvino,
}

impl From<NativeRuntimeBackend> for NativeInstallBackend {
    fn from(backend: NativeRuntimeBackend) -> Self {
        match backend {
            NativeRuntimeBackend::Cpu => Self::Cpu,
            NativeRuntimeBackend::Metal => Self::Metal,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RuntimeEnvironmentBackend {
    Cpu,
    Cuda,
    Rocm,
}

impl RuntimeEnvironmentBackend {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
            Self::Rocm => "rocm",
        }
    }
}
