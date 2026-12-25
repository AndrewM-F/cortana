use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toml::{Table, Value};
use zeroize::Zeroizing;

use crate::secure_storage;

/// A resource guard, not a product-sized workspace cap. The Desktop UI and
/// configuration must comfortably support the M10 25-workspace fixture while
/// malformed imports remain bounded.
const MAX_WORKSPACES: usize = 128;
const MAX_SOURCES: usize = 128;
const MAX_AUTH_PRINCIPALS: usize = 64;
const MAX_SECRET_BYTES: usize = 16 * 1024;
const MAX_AUDIT_READ_BYTES: u64 = 2 * 1024 * 1024;
const INITIAL_AUDIT_READ_BYTES: u64 = 64 * 1024;
const DEFAULT_AUDIT_MAX_EVENTS: usize = 10_000;
const MAX_DESKTOP_AUDIT_EVENTS: usize = 1_000_000;
const MAX_PORTABLE_SETTINGS_BYTES: u64 = 2 * 1024 * 1024;
const PORTABLE_SETTINGS_VERSION: u32 = 1;
const OWNER_PRINCIPAL: &str = "owner";
const OWNER_TOKEN_ENV: &str = "CORTANA_OWNER_TOKEN";
const MANAGED_EMBEDDING_ENV_PREFIX: &str = "CORTANA_MANAGED_EMBEDDING_";
const MANAGED_RERANKER_ENV_PREFIX: &str = "CORTANA_MANAGED_RERANKER_";
const MANAGED_ENV_SUFFIX_LEN: usize = 24;
const SOURCE_KINDS: &[&str] = &[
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

static DESKTOP_AUDIT_COUNTS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSettings {
    pub id: String,
    pub name: String,
    pub account_label: Option<String>,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingSettings {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub api_key_env: Option<String>,
    pub dimension: usize,
    pub cache_max_entries: usize,
    pub request_timeout_seconds: u64,
    pub request_concurrency: usize,
    pub startup_timeout_seconds: u64,
    pub memory_limit_mb: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct QuerySettings {
    pub synthesis_enabled: bool,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub api_key_env: Option<String>,
    pub max_planned_queries: usize,
    pub retrieval_limit: usize,
    pub result_limit: usize,
    pub context_tokens: usize,
    pub output_tokens: usize,
    pub request_timeout_seconds: u64,
    pub answer_timeout_seconds: u64,
    pub request_concurrency: usize,
    pub cache_max_entries: usize,
    pub cache_ttl_seconds: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemorySettings {
    pub max_active: usize,
    pub default_confidence: f64,
    pub default_importance: f64,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            max_active: 100_000,
            default_confidence: 0.7,
            default_importance: 0.5,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IngestionSettings {
    pub max_documents_per_source: usize,
    pub max_bytes_per_source: u64,
    pub max_duration_seconds: u64,
    pub document_batch_size: usize,
    pub request_concurrency: usize,
    pub sync_freshness_hours: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSettings {
    pub data_dir: String,
    pub connector_timeout_seconds: u64,
    pub audit_max_events: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSettings {
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub project: String,
    pub root: Option<String>,
    pub source: Option<String>,
    pub channels: Vec<String>,
    /// Exact Apple Notes folder names included by this source.
    #[serde(default)]
    pub folders: Vec<String>,
    /// Exact Apple Notes folder names excluded by this source.
    #[serde(default)]
    pub exclude_folders: Vec<String>,
    #[serde(default)]
    pub repositories: Vec<String>,
    /// Discord servers (guilds) assigned to this source's workspace through
    /// browser authorization. Channel selection stays in `channels`.
    #[serde(default)]
    pub servers: Vec<String>,
    /// Slack team (workspace) ids assigned to this source's workspace through
    /// browser authorization, at most one per source because a Slack user
    /// token is scoped to exactly one workspace.
    #[serde(default)]
    pub teams: Vec<String>,
    /// Slack team display names kept index-aligned with `teams` so assigned
    /// workspaces stay identifiable without re-discovery.
    #[serde(default)]
    pub team_names: Vec<String>,
    /// Buzz community ids assigned to this source's workspace from the
    /// read-only `agents/teams.json` identity file. This is the generic Buzz
    /// community representation and is separate from Slack's `teams` fields.
    #[serde(default)]
    pub communities: Vec<String>,
    /// Buzz community display names kept index-aligned with `communities` so
    /// assigned communities stay identifiable without re-reading the
    /// identity file.
    #[serde(default)]
    pub community_names: Vec<String>,
    pub token_env: Option<String>,
    pub token_path: Option<String>,
    pub oauth_client_path: Option<String>,
    pub query: Option<String>,
    pub labels: Vec<String>,
    pub max_content_chars: Option<usize>,
    /// Google Drive only: each document's ACL is the file's Drive sharing, and
    /// a file whose sharing cannot be read is `google-drive:restricted`.
    #[serde(default)]
    pub permission_acl: bool,
    /// Website only: sitemap (`.xml`, `.xml.gz`) or page URLs to crawl.
    #[serde(default)]
    pub urls: Vec<String>,
    /// Website only: hosts the crawl may fetch; `.example.com` also allows
    /// subdomains. Empty means the hosts of `urls`.
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    pub max_documents: Option<usize>,
    pub max_bytes: Option<u64>,
    pub max_duration_seconds: Option<u64>,
    pub exclude: Vec<String>,
    pub acl: Vec<String>,
    pub editable: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthPrincipalSettings {
    pub principal: String,
    pub token_env: String,
    pub scopes: Vec<String>,
    pub acl: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretUpdate {
    pub name: String,
    pub value: Option<String>,
    #[serde(default)]
    pub clear: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsUpdate {
    pub workspaces: Vec<WorkspaceSettings>,
    pub sources: Vec<SourceSettings>,
    pub auth_principals: Vec<AuthPrincipalSettings>,
    pub embedding: EmbeddingSettings,
    pub query: QuerySettings,
    pub memory: MemorySettings,
    pub ingestion: IngestionSettings,
    pub runtime: RuntimeSettings,
    #[serde(default)]
    pub secrets: Vec<SecretUpdate>,
    /// `SettingsSnapshot::revision` of the settings this update was made from.
    /// The save is refused when they have changed since. Older clients omit it.
    #[serde(default)]
    pub revision: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SecretState {
    pub name: String,
    pub configured: bool,
    pub source: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct SettingsSnapshot {
    pub config_path: String,
    pub secret_file_path: String,
    pub secret_file_managed: bool,
    pub embedding_service_program: Option<String>,
    /// The catalog name of the activated local embedding model, whose
    /// `embedding.model` is an opaque `cortana-managed/<digest>` alias.
    pub managed_embedding_model: Option<String>,
    pub needs_setup: bool,
    pub restart_required: bool,
    pub workspaces: Vec<WorkspaceSettings>,
    pub sources: Vec<SourceSettings>,
    pub auth_principals: Vec<AuthPrincipalSettings>,
    pub embedding: EmbeddingSettings,
    pub query: QuerySettings,
    pub memory: MemorySettings,
    pub ingestion: IngestionSettings,
    pub runtime: RuntimeSettings,
    pub secrets: Vec<SecretState>,
    /// Identifies the values a settings update replaces, as they were read.
    pub revision: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SecretStorageMigration {
    pub backend: &'static str,
    pub migrated: usize,
    pub file_values_removed: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortableSettings {
    pub workspaces: Vec<WorkspaceSettings>,
    pub sources: Vec<SourceSettings>,
    pub auth_principals: Vec<AuthPrincipalSettings>,
    pub embedding: EmbeddingSettings,
    pub query: QuerySettings,
    #[serde(default)]
    pub memory: MemorySettings,
    pub ingestion: IngestionSettings,
    pub runtime: RuntimeSettings,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PortableSettingsFile {
    format_version: u32,
    secrets_included: bool,
    settings: PortableSettings,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortableExport {
    pub path: String,
    pub format_version: u32,
    pub secrets_included: bool,
    pub omitted_external_sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortableImport {
    pub path: String,
    pub format_version: u32,
    pub secrets_included: bool,
    pub preserved_external_sources: Vec<String>,
    pub settings: PortableSettings,
}

/// Load the settings snapshot from an explicit config file. Shells that are
/// handed a config location (and tests) use this instead of the environment.
pub fn load_at(config_path: &Path) -> Result<SettingsSnapshot, String> {
    SettingsStore {
        config_path: config_path.to_path_buf(),
    }
    .load()
}

/// The settings snapshot at `config_path` without secret states: `secrets`
/// is empty, so neither the secret file nor the OS credential store is read.
/// For internal callers that need configuration values only; a native-backend
/// snapshot otherwise costs one credential-store lookup per referenced secret.
pub fn load_without_secret_states_at(config_path: &Path) -> Result<SettingsSnapshot, String> {
    let existed = config_path.exists();
    let root = read_config(config_path)?;
    let secret_path = secret_path(&root, config_path)?;
    let needs_setup = !existed || configured_sources(&root).is_empty();
    Ok(snapshot(
        &root,
        config_path,
        &secret_path,
        &BTreeMap::new(),
        needs_setup,
        false,
    ))
}

/// Validate and persist a settings update to an explicit config file.
pub fn save_at(config_path: &Path, update: SettingsUpdate) -> Result<SettingsSnapshot, String> {
    SettingsStore {
        config_path: config_path.to_path_buf(),
    }
    .save(update)
}

pub(crate) fn model_activation_revision(config: &Path) -> Result<String, String> {
    let current = read_settings_file(config, "Cortana settings")?.unwrap_or_default();
    let mut hash = Sha256::new();
    hash.update(config.as_os_str().as_encoded_bytes());
    hash.update(b"\0");
    hash.update(current.as_bytes());
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn apply_model_activation(
    config: &Path,
    revision: &str,
    plan: crate::model_activation::Plan,
) -> Result<(), String> {
    let _config_lock = lock_config_file(config)?;
    if model_activation_revision(config)? != revision {
        return Err("Settings changed while preparing activation. Review a fresh plan.".into());
    }
    let data = crate::model_setup::data_directory(config)?;
    let mut secret_scope = Sha256::new();
    secret_scope.update(config.as_os_str().as_encoded_bytes());
    secret_scope.update(b"\0");
    secret_scope.update(data.as_os_str().as_encoded_bytes());
    let key = format!("{:x}", secret_scope.finalize());
    let scope = &key[..MANAGED_ENV_SUFFIX_LEN];
    let embed_key = format!("{MANAGED_EMBEDDING_ENV_PREFIX}{scope}");
    let rerank_key = format!("{MANAGED_RERANKER_ENV_PREFIX}{scope}");
    let names = [&embed_key, &rerank_key];
    let mut root = read_config(config)?;
    validate_mutable_sections(&root)?;
    root.insert(
        "data_dir".into(),
        Value::String(data.to_str().ok_or("Invalid model data directory.")?.into()),
    );

    let mut embedding = activation_table(plan.embedding)?;
    let configured_embedding = mutable_table(&mut root, "embedding");
    for name in ["base_url", "model", "dimension", "service"] {
        configured_embedding.insert(
            name.into(),
            embedding
                .remove(name)
                .ok_or("Invalid embedding activation settings.")?,
        );
    }
    configured_embedding.insert("api_key_env".into(), Value::String(embed_key.clone()));
    let mut local_reranker = activation_table(plan.local_reranker)?;
    local_reranker.insert("api_key_env".into(), Value::String(rerank_key.clone()));
    mutable_table(&mut root, "query").insert("local_reranker".into(), Value::Table(local_reranker));
    let runtime = mutable_table(&mut root, "runtime");
    if runtime
        .get("supervision")
        .is_some_and(|section| !section.is_table())
    {
        return Err("Runtime supervision settings must be a TOML table.".into());
    }
    mutable_table(runtime, "supervision").insert(
        "reranker".into(),
        Value::Table(activation_table(plan.reranker_service)?),
    );

    if secret_storage_backend(&root) == "native" {
        let body = toml::to_string_pretty(&root)
            .map_err(|_| "Cannot serialize activated model settings.")?;
        let updates = names
            .into_iter()
            .filter_map(|name| match secure_storage::get(name) {
                Ok(Some(value)) if managed_runtime_secret_valid(&value) => None,
                Ok(Some(_)) => Some(Err(
                    "A managed model credential has an invalid value.".into()
                )),
                Ok(None) => Some(managed_runtime_secret().map(|value| SecretUpdate {
                    name: name.clone(),
                    value: Some(value),
                    clear: false,
                })),
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<Vec<_>, String>>()?;
        let previous = apply_native_secret_updates(&updates, &[])?;
        if let Err(error) = atomic_write(config, body.as_bytes()) {
            if read_settings_file(config, "Cortana settings")
                .ok()
                .flatten()
                .as_deref()
                != Some(&body)
            {
                let _ = restore_native_values(&previous);
            }
            return Err(error);
        }
        return Ok(());
    }

    let secret_path = secret_path(&root, config)?;
    ensure_managed_secret_path(&secret_path, config)?;
    mutable_table(&mut root, "runtime")
        .entry("env_file")
        .or_insert_with(|| Value::String("secrets.env".into()));
    let body =
        toml::to_string_pretty(&root).map_err(|_| "Cannot serialize activated model settings.")?;
    let previous = read_settings_file(&secret_path, "Cortana secrets")?;
    let mut secrets = previous
        .as_deref()
        .map(parse_secret_map)
        .transpose()?
        .unwrap_or_default();
    let mut modified = false;
    for name in names {
        match secrets.get(name) {
            Some(value) if managed_runtime_secret_valid(value) => {}
            Some(_) => return Err("A managed model credential has an invalid value.".into()),
            None => {
                secrets.insert(name.clone(), managed_runtime_secret()?);
                modified = true;
            }
        }
    }
    if modified {
        atomic_write(&secret_path, render_secrets(&secrets).as_bytes())?;
    }
    if let Err(error) = atomic_write(config, body.as_bytes()) {
        if modified
            && read_settings_file(config, "Cortana settings")
                .ok()
                .flatten()
                .as_deref()
                != Some(&body)
        {
            if let Some(previous) = previous {
                let _ = atomic_write(&secret_path, previous.as_bytes());
            } else {
                let _ = fs::remove_file(&secret_path);
            }
        }
        return Err(error);
    }
    Ok(())
}

fn activation_table(mut value: serde_json::Value) -> Result<Table, String> {
    fn remove_missing_fields(value: &mut serde_json::Value) {
        if let serde_json::Value::Object(fields) = value {
            fields.retain(|_, value| !value.is_null());
            for value in fields.values_mut() {
                remove_missing_fields(value);
            }
        }
    }
    remove_missing_fields(&mut value);
    Value::try_from(value)
        .ok()
        .and_then(|value| match value {
            Value::Table(table) => Some(table),
            _ => None,
        })
        .ok_or_else(|| "Invalid model activation settings.".into())
}

fn managed_runtime_secret() -> Result<String, String> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    getrandom::fill(&mut *bytes).map_err(|_| "Cannot generate a local model credential.")?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn managed_runtime_secret_valid(value: &str) -> bool {
    (43..=256).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

/// Record the installed connector environment's entry point.
pub fn configure_connector_command_at(config_path: &Path, path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path.parent().is_none()
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err("connector command must be an absolute, normalized path".into());
    }
    let expected_name = if cfg!(windows) {
        "cortana-connectors.exe"
    } else {
        "cortana-connectors"
    };
    if path.file_name().and_then(|name| name.to_str()) != Some(expected_name) {
        return Err("connector command must use the bundled cortana-connectors executable".into());
    }
    reject_symlink(config_path)?;
    // Same lock as settings saves, so this read-modify-write cannot interleave
    // with (and silently undo) a concurrent settings or schedule update.
    let _config_lock = lock_config_file(config_path)?;
    let mut root = read_config(config_path)?;
    let connectors = root
        .entry("connectors")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| "connectors settings must be a TOML table".to_string())?;
    if let Some(existing) = connectors.get("command") {
        match existing {
            Value::Array(values) if !values.is_empty() => {
                if values.iter().any(|value| !value.is_str()) {
                    return Err("existing connector command must contain only strings".into());
                }
                note_missing_audit(append_audit_event(
                    config_path,
                    &serde_json::json!({
                        "at_unix_seconds": crate::unix_now(),
                        "event": "connectors.command_preserved",
                        "command_configured": false,
                        "secret_values_recorded": false,
                    }),
                ));
                return Ok(());
            }
            Value::Array(_) => {}
            _ => return Err("existing connector command must be a TOML array".into()),
        }
    }
    connectors.insert(
        "command".into(),
        Value::Array(vec![Value::String(path.display().to_string())]),
    );
    let rendered = toml::to_string_pretty(&root)
        .map_err(|error| format!("serialize connector settings: {error}"))?;
    if config_path.exists() {
        let backup = config_path.with_extension("toml.backup");
        reject_symlink(&backup)?;
        fs::copy(config_path, &backup)
            .map_err(|error| format!("back up Cortana settings: {error}"))?;
        set_owner_only(&backup)?;
    }
    atomic_write(config_path, rendered.as_bytes())?;
    note_missing_audit(append_audit_event(
        config_path,
        &serde_json::json!({
            "at_unix_seconds": crate::unix_now(),
            "event": "connectors.command_configured",
            "command_configured": true,
            "secret_values_recorded": false,
        }),
    ));
    Ok(())
}

/// Returns whether a connector command was previously configured, which
/// records an earlier explicit install. The native setup hook uses this to
/// distinguish upgrades (safe to reconcile automatically) from a true first
/// run (requires explicit approval from System readiness). Read-only: never
/// writes to or audits the settings file.
pub fn connector_command_configured_at(config_path: &Path) -> bool {
    let root = match read_config(config_path) {
        Ok(root) => root,
        Err(_) => return false,
    };
    match root.get("connectors") {
        Some(Value::Table(connectors)) => match connectors.get("command") {
            Some(Value::Array(values)) => values.iter().any(|value| value.is_str()),
            _ => false,
        },
        _ => false,
    }
}

/// Whether Cortana runs the embedding model with its own managed runtime,
/// which model activation records in the config.
pub(crate) fn embedding_runtime_managed_at(config_path: &Path) -> bool {
    read_config(config_path).is_ok_and(|root| {
        nested_table(&root, "embedding", "service")
            .and_then(|service| service.get("managed"))
            .is_some()
    })
}

/// Move managed secret values into the OS credential store. The renderer
/// must pass the user's explicit approval.
pub fn migrate_secrets_to_secure_storage(
    config_path: &Path,
    approved: bool,
) -> Result<SecretStorageMigration, String> {
    if !approved {
        return Err("secure-storage migration requires explicit approval".into());
    }
    SettingsStore {
        config_path: config_path.to_path_buf(),
    }
    .migrate_secrets_to_secure_storage()
}

/// The source named `name` in the config at `config_path`.
pub fn configured_source(config_path: &Path, name: &str) -> Result<SourceSettings, String> {
    validate_source_name(name)?;
    configured_sources(&read_config(config_path)?)
        .into_iter()
        .find(|source| source.name == name)
        .ok_or_else(|| format!("configured source `{name}` was not found"))
}

/// The bearer the desktop sends to a runtime route that needs `scope`. A
/// principal holding both `admin` and `scope` is preferred (the desktop is the
/// owner-local control plane, so a narrow agent's ACL must not stand in for
/// the whole corpus), then any principal holding `scope`. Each candidate's
/// value comes from its selected native keychain entry, or from the secret
/// file/process environment when file storage is selected. Native entries are
/// keychain-only and never fall back to plaintext values. `None` when no auth
/// principal is configured.
pub fn desktop_bearer_at(config_path: &Path, scope: &str) -> Result<Option<String>, String> {
    if !matches!(scope, "query" | "status" | "admin" | "memory") {
        return Err("unsupported desktop bearer scope".into());
    }
    let inputs = bearer_inputs(config_path)?;
    desktop_bearer_from_inputs(inputs.as_ref(), scope, secure_storage::get_cached)
}

fn desktop_bearer_from_inputs(
    inputs: &BearerInputs,
    scope: &str,
    mut get_native: impl FnMut(&str) -> Result<Option<String>, String>,
) -> Result<Option<String>, String> {
    let BearerInputs {
        principals,
        native,
        owner_native,
        owner_keychain_name,
        secrets,
        ..
    } = inputs;
    if principals.is_empty() {
        return Ok(None);
    }
    let has = |principal: &AuthPrincipalSettings, wanted: &str| {
        principal.scopes.iter().any(|value| value == wanted)
    };
    let owners = principals
        .iter()
        .filter(|principal| scope != "admin" && has(principal, "admin") && has(principal, scope));
    let holders = principals.iter().filter(|principal| has(principal, scope));
    let mut storage_error = None;
    let mut tried = BTreeSet::new();
    for principal in owners.chain(holders) {
        let name = principal.token_env.as_str();
        if !tried.insert(name) || validate_env_name(name).is_err() {
            continue;
        }
        let native_only = *native || (*owner_native && principal.principal == OWNER_PRINCIPAL);
        if native_only {
            let keychain_name = if *owner_native && principal.principal == OWNER_PRINCIPAL {
                owner_keychain_name.as_deref().unwrap_or(name)
            } else {
                name
            };
            match get_native(keychain_name) {
                Ok(Some(value)) => return Ok(Some(value)),
                Ok(None) => {}
                Err(error) => {
                    storage_error.get_or_insert(error);
                }
            }
            continue;
        }
        if let Some(value) = env_or_file_value(secrets, name) {
            return Ok(Some(value));
        }
    }
    Err(storage_error.unwrap_or_else(|| {
        format!("no configured desktop auth principal provides the `{scope}` scope")
    }))
}

/// The parsed config and secret-file inputs of [`desktop_bearer_at`]. Every
/// `brain_*` request needs a bearer, so they are cached per config path and
/// reused while neither file has changed (same inode, size and mtime). The
/// process environment is still read per call, and the OS credential store
/// through `secure_storage::get_cached`.
struct BearerInputs {
    config_stamp: Option<FileStamp>,
    secret_path: PathBuf,
    secret_stamp: Option<FileStamp>,
    principals: Vec<AuthPrincipalSettings>,
    native: bool,
    owner_native: bool,
    owner_keychain_name: Option<String>,
    secrets: BTreeMap<String, String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    inode: (u64, u64),
}

/// The file's identity for cache validation, or `None` when it is absent.
fn file_stamp(path: &Path) -> Result<Option<FileStamp>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(FileStamp {
            modified: metadata.modified().ok(),
            len: metadata.len(),
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("inspect {}: {error}", path.display())),
    }
}

static BEARER_INPUTS: OnceLock<Mutex<HashMap<PathBuf, std::sync::Arc<BearerInputs>>>> =
    OnceLock::new();

fn bearer_inputs(config_path: &Path) -> Result<std::sync::Arc<BearerInputs>, String> {
    let cache = BEARER_INPUTS.get_or_init(Mutex::default);
    let config_stamp = file_stamp(config_path)?;
    let cached = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(config_path)
        .cloned();
    if let Some(cached) = cached
        && cached.config_stamp == config_stamp
        && cached.secret_stamp == file_stamp(&cached.secret_path)?
    {
        return Ok(cached);
    }
    let root = read_config(config_path)?;
    let secret_path = secret_path(&root, config_path)?;
    let secret_stamp = file_stamp(&secret_path)?;
    let inputs = std::sync::Arc::new(BearerInputs {
        // Stamped before the reads, so a write racing them only causes one
        // extra reload on the next call.
        config_stamp,
        secrets: read_secret_map(&secret_path)?,
        secret_path,
        secret_stamp,
        principals: configured_auth_principals(&root),
        native: secret_storage_backend(&root) == "native",
        owner_native: auth_flag(&root, "owner_token_native"),
        owner_keychain_name: owner_keychain_entry_name(&root)?,
    });
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(config_path.to_path_buf(), std::sync::Arc::clone(&inputs));
    Ok(inputs)
}

/// The value stored for environment variable `name` by the config at
/// `config_path`: native secure storage when selected, otherwise the process
/// environment followed by its secrets file. A missing native value never
/// falls back to plaintext storage.
pub fn secret_value_for_env(config_path: &Path, name: &str) -> Result<Option<String>, String> {
    validate_env_name(name)?;
    let root = read_config(config_path)?;
    if secret_storage_backend(&root) == "native" {
        return secure_storage::get(name);
    }
    let path = secret_path(&root, config_path)?;
    let secrets = read_secret_map(&path)?;
    Ok(env_or_file_value(&secrets, name))
}

pub fn desktop_audit_events_at(
    config_path: &Path,
    limit: usize,
) -> Result<Vec<serde_json::Value>, String> {
    if !(1..=500).contains(&limit) {
        return Err("desktop audit limit must be between 1 and 500".into());
    }
    let directory = config_path
        .parent()
        .ok_or_else(|| "config path has no parent".to_string())?;
    let path = directory.join("desktop-audit.jsonl");
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!("refusing to use symlinked file {}", path.display()));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("inspect desktop audit log: {error}")),
    }
    let mut file = OpenOptions::new()
        .read(true)
        .open(&path)
        .map_err(|error| format!("open desktop audit log: {error}"))?;
    let length = file
        .metadata()
        .map_err(|error| format!("inspect desktop audit log: {error}"))?
        .len();
    // Polled readers want the newest few events: start with a small tail and
    // widen it only while the window holds fewer than `limit` events, instead
    // of reading and decoding the whole 2 MiB tail on every call.
    let mut window = INITIAL_AUDIT_READ_BYTES;
    loop {
        let offset = length.saturating_sub(window);
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| format!("seek desktop audit log: {error}"))?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(window)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("read desktop audit log: {error}"))?;
        let events = newest_audit_events(&bytes, offset > 0, limit);
        if events.len() >= limit || offset == 0 || window >= MAX_AUDIT_READ_BYTES {
            return Ok(events);
        }
        window = window.saturating_mul(4).min(MAX_AUDIT_READ_BYTES);
    }
}

/// The newest `limit` recorded events in a tail of the audit log, newest
/// first. A tail that starts mid-file drops its first, possibly partial, line.
fn newest_audit_events(bytes: &[u8], partial_start: bool, limit: usize) -> Vec<serde_json::Value> {
    let body = String::from_utf8_lossy(bytes);
    let mut lines = body.lines();
    if partial_start {
        let _ = lines.next();
    }
    lines
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| {
            event.is_object()
                && event
                    .get("secret_values_recorded")
                    .and_then(serde_json::Value::as_bool)
                    == Some(false)
        })
        .take(limit)
        .collect()
}

#[derive(Debug, Clone)]
struct SettingsStore {
    config_path: PathBuf,
}

impl SettingsStore {
    fn load(&self) -> Result<SettingsSnapshot, String> {
        let existed = self.config_path.exists();
        let root = read_config(&self.config_path)?;
        let secret_path = secret_path(&root, &self.config_path)?;
        let secrets = read_secret_map(&secret_path)?;
        let needs_setup = !existed || configured_sources(&root).is_empty();
        Ok(snapshot(
            &root,
            &self.config_path,
            &secret_path,
            &secrets,
            needs_setup,
            true,
        ))
    }

    fn save(&self, mut update: SettingsUpdate) -> Result<SettingsSnapshot, String> {
        reject_symlink(&self.config_path)?;
        // Settings and schedule updates share this lock so concurrent windows
        // or desktop processes cannot interleave backups, secret writes, and
        // audit events. Keep the guard alive through the final reload.
        let _config_lock = lock_config_file(&self.config_path)?;

        let mut root = read_config(&self.config_path)?;
        if let Some(revision) = &update.revision {
            // The update replaces whole lists, so one made from older settings
            // would remove a source another writer added, and retire its secret.
            let current = load_without_secret_states_at(&self.config_path)?;
            if current.revision != *revision {
                // The web app recognises "changed outside this window".
                return Err("Settings changed outside this window, so nothing was saved. Check the current settings and try again.".into());
            }
        }
        let visible_workspace_ids = configured_workspaces(&root)
            .into_iter()
            .map(|workspace| workspace.id)
            .collect::<BTreeSet<_>>();
        let legacy_source_scopes = configured_source_projects(&root)
            .difference(&visible_workspace_ids)
            .cloned()
            .collect::<BTreeSet<_>>();
        validate_update_with_legacy_scopes(&mut update, &legacy_source_scopes)?;
        let secret_path = secret_path(&root, &self.config_path)?;
        let previous_secret_names = referenced_secret_names(&root);
        let retained_auth_tokens = retained_auth_token_names(&root);
        let mut next_secret_names = update_secret_names(&update);
        next_secret_names.extend(local_reranker_secret_name(&root));
        next_secret_names.extend(retained_auth_tokens.iter().cloned());
        let removed_secret_names = previous_secret_names
            .difference(&next_secret_names)
            .cloned()
            .collect::<Vec<_>>();
        let previous_auth_tokens = configured_auth_principals(&root)
            .into_iter()
            .map(|principal| principal.token_env)
            .collect::<BTreeSet<_>>();
        let mut next_auth_tokens = update
            .auth_principals
            .iter()
            .map(|principal| principal.token_env.clone())
            .collect::<BTreeSet<_>>();
        next_auth_tokens.extend(retained_auth_tokens);
        let removed_auth_tokens = previous_auth_tokens
            .difference(&next_auth_tokens)
            .cloned()
            .collect::<Vec<_>>();
        validate_mutable_sections(&root)?;
        validate_external_sources(&root, &update.sources)?;
        validate_gitlab_bindings(&root, &update.sources)?;
        validate_new_auth_tokens(&root, &update, &previous_auth_tokens, &secret_path)?;
        apply_update(&mut root, &update, &secret_path);

        let native_backend = secret_storage_backend(&root) == "native";
        // The settings that name these secrets are written last. If that write
        // fails, the old settings stay in force, so their secrets must too.
        let native_undo = if native_backend {
            Some(apply_native_secret_updates(
                &update.secrets,
                &removed_secret_names,
            )?)
        } else {
            None
        };
        let mut secret_file_undo = None;
        if !native_backend && (!update.secrets.is_empty() || !removed_auth_tokens.is_empty()) {
            ensure_managed_secret_path(&secret_path, &self.config_path)?;
            let previous = read_settings_file(&secret_path, "secret file")?;
            let mut secrets = parse_secret_map(previous.as_deref().unwrap_or_default())?;
            apply_secret_updates(&mut secrets, &update.secrets)?;
            for name in &removed_secret_names {
                secrets.remove(name);
            }
            atomic_write(&secret_path, render_secrets(&secrets).as_bytes())?;
            secret_file_undo = Some(previous);
        } else if !removed_secret_names.is_empty()
            && self
                .config_path
                .parent()
                .is_some_and(|parent| secret_path == parent.join("secrets.env"))
        {
            // Desktop owns the default secret file, so stale values from a
            // removed source/provider reference can be safely retired. An
            // externally managed runtime.env_file is never modified here.
            let previous = read_settings_file(&secret_path, "secret file")?;
            let mut secrets = parse_secret_map(previous.as_deref().unwrap_or_default())?;
            for name in &removed_secret_names {
                secrets.remove(name);
            }
            atomic_write(&secret_path, render_secrets(&secrets).as_bytes())?;
            secret_file_undo = Some(previous);
        }

        if let Err(error) = self.replace_config(&root) {
            if let Some(previous) = native_undo.as_ref() {
                let _ = restore_native_values(previous);
            }
            match secret_file_undo {
                Some(Some(previous)) => {
                    let _ = atomic_write(&secret_path, previous.as_bytes());
                }
                Some(None) => {
                    let _ = fs::remove_file(&secret_path);
                }
                None => {}
            }
            return Err(error);
        }
        note_missing_audit(append_audit(&self.config_path, &update));
        self.load().map(|mut state| {
            state.restart_required = true;
            state
        })
    }

    /// Back up the settings file and replace it with `root`. After an error the
    /// previous settings are still in place.
    fn replace_config(&self, root: &Table) -> Result<(), String> {
        let rendered =
            toml::to_string_pretty(root).map_err(|error| format!("serialize settings: {error}"))?;
        if self.config_path.exists() {
            let backup = self.config_path.with_extension("toml.backup");
            reject_symlink(&backup)?;
            fs::copy(&self.config_path, &backup)
                .map_err(|error| format!("back up Cortana settings: {error}"))?;
            set_owner_only(&backup)?;
        }
        atomic_write(&self.config_path, rendered.as_bytes())
    }

    fn migrate_secrets_to_secure_storage(&self) -> Result<SecretStorageMigration, String> {
        reject_symlink(&self.config_path)?;
        let _config_lock = lock_config_file(&self.config_path)?;
        let mut root = read_config(&self.config_path)?;
        if secret_storage_backend(&root) == "native" {
            return Ok(SecretStorageMigration {
                backend: "native",
                migrated: 0,
                file_values_removed: false,
            });
        }

        let secret_path = secret_path(&root, &self.config_path)?;
        if self
            .config_path
            .parent()
            .is_none_or(|parent| secret_path != parent.join("secrets.env"))
            && secret_path.exists()
        {
            return Err(
                "Desktop cannot migrate an externally managed secret file; move values through an explicit headless operation first"
                    .into(),
            );
        }
        // With nothing to move yet, no entry is read or written below, and
        // selecting a missing store would stop the runtime from starting.
        secure_storage::check_available()?;
        let mut secrets = read_secret_map(&secret_path)?;
        let referenced = referenced_secret_names(&root);
        let names = referenced
            .iter()
            .filter(|name| secrets.contains_key(*name))
            .cloned()
            .collect::<Vec<_>>();
        let previous = names
            .iter()
            .map(|name| Ok((name.clone(), secure_storage::get(name)?)))
            .collect::<Result<BTreeMap<_, _>, String>>()?;

        let migration_result = (|| {
            for name in &names {
                let value = secrets
                    .get(name)
                    .ok_or_else(|| format!("secret `{name}` disappeared during migration"))?;
                secure_storage::set(name, value)?;
                if secure_storage::get(name)?.as_deref() != Some(value.as_str()) {
                    return Err(format!("secure storage verification failed for `{name}"));
                }
            }
            Ok::<(), String>(())
        })();
        if let Err(error) = migration_result {
            let _ = restore_native_values(&previous);
            return Err(error);
        }

        let previous_secret_body = if names.is_empty() {
            None
        } else {
            let body = fs::read(&secret_path)
                .map_err(|error| format!("back up secret file before migration: {error}"))?;
            for name in &names {
                secrets.remove(name);
            }
            if let Err(error) = atomic_write(&secret_path, render_secrets(&secrets).as_bytes()) {
                let _ = restore_native_values(&previous);
                return Err(error);
            }
            Some(body)
        };
        set_secret_storage_backend(&mut root, "native")?;
        let rendered = match toml::to_string_pretty(&root) {
            Ok(rendered) => rendered,
            Err(error) => {
                let _ = restore_native_values(&previous);
                if let Some(body) = previous_secret_body.as_deref() {
                    let _ = atomic_write(&secret_path, body);
                }
                return Err(format!("serialize secure storage settings: {error}"));
            }
        };
        if let Err(error) = atomic_write(&self.config_path, rendered.as_bytes()) {
            let _ = restore_native_values(&previous);
            if let Some(body) = previous_secret_body.as_deref() {
                let _ = atomic_write(&secret_path, body);
            }
            return Err(error);
        }
        let event = serde_json::json!({
            "at_unix_seconds": crate::unix_now(),
            "event": "secrets.migrated_to_secure_storage",
            "migrated_secret_count": names.len(),
            "file_values_removed": !names.is_empty(),
            "secret_values_recorded": false,
        });
        note_missing_audit(append_audit_event(&self.config_path, &event));
        Ok(SecretStorageMigration {
            backend: "native",
            migrated: names.len(),
            file_values_removed: !names.is_empty(),
        })
    }
}

pub fn export_portable_at(config_path: &Path, path: &Path) -> Result<PortableExport, String> {
    validate_portable_path(path, false)?;
    let store = SettingsStore {
        config_path: config_path.to_path_buf(),
    };
    let snapshot = store.load()?;
    let omitted_external_sources = snapshot
        .sources
        .iter()
        .filter(|source| source.kind == "external")
        .map(|source| source.name.clone())
        .collect::<Vec<_>>();
    let settings = PortableSettings {
        workspaces: snapshot.workspaces,
        sources: snapshot
            .sources
            .into_iter()
            .filter(|source| source.kind != "external")
            .collect(),
        auth_principals: snapshot.auth_principals,
        embedding: snapshot.embedding,
        query: snapshot.query,
        memory: snapshot.memory,
        ingestion: snapshot.ingestion,
        runtime: snapshot.runtime,
    };
    let file = PortableSettingsFile {
        format_version: PORTABLE_SETTINGS_VERSION,
        secrets_included: false,
        settings,
    };
    let rendered = serde_json::to_vec_pretty(&file)
        .map_err(|error| format!("serialize portable settings: {error}"))?;
    if rendered.len() as u64 > MAX_PORTABLE_SETTINGS_BYTES {
        return Err("portable settings exceed the 2 MiB export limit".into());
    }
    write_portable_file(path, &rendered)?;
    note_missing_audit(append_portable_audit(
        config_path,
        "settings.exported",
        omitted_external_sources.len(),
    ));
    Ok(PortableExport {
        path: path.display().to_string(),
        format_version: PORTABLE_SETTINGS_VERSION,
        secrets_included: false,
        omitted_external_sources,
    })
}

pub fn import_portable_at(config_path: &Path, path: &Path) -> Result<PortableImport, String> {
    validate_portable_path(path, true)?;
    let metadata =
        fs::metadata(path).map_err(|error| format!("inspect portable settings: {error}"))?;
    if !metadata.is_file() {
        return Err("portable settings must be a regular file".into());
    }
    if metadata.len() > MAX_PORTABLE_SETTINGS_BYTES {
        return Err("portable settings exceed the 2 MiB import limit".into());
    }
    let bytes = fs::read(path).map_err(|error| format!("read portable settings: {error}"))?;
    let file: PortableSettingsFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse portable settings: {error}"))?;
    if file.format_version != PORTABLE_SETTINGS_VERSION {
        return Err(format!(
            "portable settings format {} is unsupported; expected {}",
            file.format_version, PORTABLE_SETTINGS_VERSION
        ));
    }
    if file.secrets_included {
        return Err("portable settings must never contain secret values".into());
    }
    if file
        .settings
        .sources
        .iter()
        .any(|source| source.kind == "external")
    {
        return Err(
            "portable settings cannot add executable external connectors; retain them locally"
                .into(),
        );
    }

    let store = SettingsStore {
        config_path: config_path.to_path_buf(),
    };
    let current = store.load()?;
    let preserved_external_sources = current
        .sources
        .iter()
        .filter(|source| source.kind == "external")
        .map(|source| source.name.clone())
        .collect::<Vec<_>>();
    let mut update = file.settings.into_update();
    update.sources.extend(
        current
            .sources
            .into_iter()
            .filter(|source| source.kind == "external"),
    );
    let portable_source_scopes = update
        .sources
        .iter()
        .map(|source| source.project.trim().to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    validate_update_with_legacy_scopes(&mut update, &portable_source_scopes)?;
    let root = read_config(config_path)?;
    validate_external_sources(&root, &update.sources)?;
    let settings = PortableSettings::from_update(update);
    append_portable_audit(
        config_path,
        "settings.import.previewed",
        preserved_external_sources.len(),
    )?;
    Ok(PortableImport {
        path: path.display().to_string(),
        format_version: PORTABLE_SETTINGS_VERSION,
        secrets_included: false,
        preserved_external_sources,
        settings,
    })
}

fn workspace_value(workspace: &WorkspaceSettings) -> Value {
    let mut table = Table::new();
    table.insert("id".into(), Value::String(workspace.id.clone()));
    table.insert("name".into(), Value::String(workspace.name.clone()));
    insert_optional_string(&mut table, "account_label", &workspace.account_label);
    insert_optional_string(&mut table, "color", &workspace.color);
    Value::Table(table)
}

/// Keep source scopes that predate the explicit Desktop workspace surface.
///
/// The backend permits arbitrary project scopes when no explicit workspace
/// table exists, and existing installations may therefore contain sources
/// such as `community` or `agents`. A save must not orphan those source scopes
/// and make the backend reject its own configuration on the next restart.
fn workspace_values(root: &Table, update: &SettingsUpdate) -> Vec<Value> {
    let mut values = update
        .workspaces
        .iter()
        .map(workspace_value)
        .collect::<Vec<_>>();
    let mut known = update
        .workspaces
        .iter()
        .map(|workspace| workspace.id.clone())
        .collect::<BTreeSet<_>>();
    let existing = root
        .get("workspaces")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
        .filter_map(|table| {
            Some(WorkspaceSettings {
                id: table.get("id")?.as_str()?.to_ascii_lowercase(),
                name: table.get("name")?.as_str()?.to_string(),
                account_label: table
                    .get("account_label")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                color: table
                    .get("color")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .map(|workspace| (workspace.id.clone(), workspace))
        .collect::<BTreeMap<_, _>>();

    let source_scopes = update
        .sources
        .iter()
        .map(|source| source.project.trim().to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    for id in source_scopes {
        if !known.insert(id.clone()) {
            continue;
        }
        let workspace = existing
            .get(&id)
            .cloned()
            .unwrap_or_else(|| WorkspaceSettings {
                id: id.clone(),
                name: title_case(&id),
                account_label: None,
                color: None,
            });
        values.push(workspace_value(&workspace));
    }
    values
}

impl PortableSettings {
    fn into_update(self) -> SettingsUpdate {
        SettingsUpdate {
            workspaces: self.workspaces,
            sources: self.sources,
            auth_principals: self.auth_principals,
            embedding: self.embedding,
            query: self.query,
            memory: self.memory,
            ingestion: self.ingestion,
            runtime: self.runtime,
            secrets: Vec::new(),
            revision: None,
        }
    }

    fn from_update(update: SettingsUpdate) -> Self {
        Self {
            workspaces: update.workspaces,
            sources: update.sources,
            auth_principals: update.auth_principals,
            embedding: update.embedding,
            query: update.query,
            memory: update.memory,
            ingestion: update.ingestion,
            runtime: update.runtime,
        }
    }
}

fn snapshot(
    root: &Table,
    config_path: &Path,
    secret_path: &Path,
    secrets: &BTreeMap<String, String>,
    needs_setup: bool,
    secret_states: bool,
) -> SettingsSnapshot {
    let workspaces = configured_workspaces(root);
    let sources = configured_sources(root);
    let auth_principals = configured_auth_principals(root)
        .into_iter()
        .filter(|principal| principal.principal != OWNER_PRINCIPAL)
        .collect::<Vec<_>>();
    let embedding_api_key_env = optional_string(root, "embedding", "api_key_env");
    let query_api_key_env = optional_string(root, "query", "api_key_env");
    let embedding_service_program = nested_table(root, "embedding", "service")
        .map(|service| table_string_array(service, "command"))
        .and_then(|command| command.into_iter().next());
    let secret_file_managed = config_path
        .parent()
        .map(|parent| parent.join("secrets.env") == secret_path)
        .unwrap_or(false);
    let native_backend = secret_storage_backend(root) == "native";
    let mut secret_names = BTreeSet::new();
    secret_names.extend(embedding_api_key_env.iter().cloned());
    secret_names.extend(query_api_key_env.iter().cloned());
    secret_names.extend(local_reranker_secret_name(root));
    secret_names.extend(
        sources
            .iter()
            .filter_map(|source| source.token_env.as_ref().cloned()),
    );
    secret_names.extend(
        auth_principals
            .iter()
            .map(|principal| principal.token_env.clone()),
    );
    if !secret_states {
        secret_names.clear();
    }

    let mut state = SettingsSnapshot {
        config_path: config_path.display().to_string(),
        secret_file_path: secret_path.display().to_string(),
        secret_file_managed,
        embedding_service_program,
        managed_embedding_model: nested_table(root, "embedding", "service")
            .and_then(|service| service.get("managed"))
            .and_then(|managed| managed.get("selection"))
            .and_then(|selection| selection.get("model_id"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        needs_setup,
        restart_required: false,
        workspaces,
        sources,
        auth_principals,
        embedding: EmbeddingSettings {
            provider: provider_kind(string(
                root,
                "embedding",
                "base_url",
                "http://127.0.0.1:6999/v1",
            )),
            base_url: string(root, "embedding", "base_url", "http://127.0.0.1:6999/v1"),
            model: string(root, "embedding", "model", "Qwen/Qwen3-Embedding-0.6B"),
            api_key_env: embedding_api_key_env,
            dimension: usize_value(root, "embedding", "dimension", 1024),
            cache_max_entries: usize_value(root, "embedding", "cache_max_entries", 250_000),
            request_timeout_seconds: u64_value(root, "embedding", "request_timeout_seconds", 180),
            request_concurrency: usize_value(root, "embedding", "request_concurrency", 4),
            startup_timeout_seconds: nested_u64(
                root,
                "embedding",
                "service",
                "startup_timeout_seconds",
                300,
            ),
            memory_limit_mb: nested_u64(root, "embedding", "service", "memory_limit_mb", 4096),
        },
        query: QuerySettings {
            synthesis_enabled: bool_value(root, "query", "synthesis_enabled", false),
            provider: provider_kind(string(
                root,
                "query",
                "base_url",
                "http://127.0.0.1:8008/v1",
            )),
            base_url: string(root, "query", "base_url", "http://127.0.0.1:8008/v1"),
            model: string(root, "query", "model", "auto-efficient"),
            api_key_env: query_api_key_env,
            max_planned_queries: usize_value(root, "query", "max_planned_queries", 4),
            retrieval_limit: usize_value(root, "query", "retrieval_limit", 10),
            result_limit: usize_value(root, "query", "result_limit", 20),
            context_tokens: usize_value(root, "query", "context_tokens", 8000),
            output_tokens: usize_value(root, "query", "output_tokens", 1200),
            request_timeout_seconds: u64_value(root, "query", "request_timeout_seconds", 45),
            answer_timeout_seconds: u64_value(root, "query", "answer_timeout_seconds", 55),
            request_concurrency: usize_value(root, "query", "request_concurrency", 4),
            cache_max_entries: usize_value(root, "query", "cache_max_entries", 10_000),
            cache_ttl_seconds: u64_value(root, "query", "cache_ttl_seconds", 3600),
        },
        memory: MemorySettings {
            max_active: usize_value(root, "memory", "max_active", 100_000),
            default_confidence: decimal_value(root, "memory", "default_confidence", 0.7),
            default_importance: decimal_value(root, "memory", "default_importance", 0.5),
        },
        ingestion: IngestionSettings {
            max_documents_per_source: usize_value(
                root,
                "ingestion",
                "max_documents_per_source",
                2000,
            ),
            max_bytes_per_source: u64_value(
                root,
                "ingestion",
                "max_bytes_per_source",
                128 * 1024 * 1024,
            ),
            max_duration_seconds: u64_value(root, "ingestion", "max_duration_seconds", 900),
            document_batch_size: usize_value(root, "ingestion", "document_batch_size", 16),
            request_concurrency: usize_value(root, "ingestion", "request_concurrency", 1),
            sync_freshness_hours: u64_value(root, "ingestion", "sync_freshness_hours", 48),
        },
        runtime: RuntimeSettings {
            data_dir: top_string(root, "data_dir", &default_data_path().display().to_string()),
            connector_timeout_seconds: u64_value(root, "connectors", "timeout_seconds", 21_600),
            audit_max_events: usize_value(root, "auth", "audit_max_events", 10_000),
        },
        secrets: secret_names
            .into_iter()
            .map(|name| {
                let native_configured =
                    native_backend && secure_storage::get(&name).ok().flatten().is_some();
                let configured = if native_backend {
                    native_configured
                } else {
                    secrets.contains_key(&name) || std::env::var_os(&name).is_some()
                };
                SecretState {
                    configured,
                    source: if native_configured {
                        "secure-storage"
                    } else if native_backend {
                        "unset"
                    } else if secrets.contains_key(&name) {
                        "secret-file"
                    } else if std::env::var_os(&name).is_some() {
                        "environment"
                    } else {
                        "unset"
                    },
                    name,
                }
            })
            .collect(),
        revision: String::new(),
    };
    state.revision = settings_revision(&state);
    state
}

/// Hash of the values a settings update replaces. Everything else in the
/// config file is kept by a save, so a change there does not refuse one.
fn settings_revision(state: &SettingsSnapshot) -> String {
    let values = serde_json::json!([
        state.workspaces,
        state.sources,
        state.auth_principals,
        state.embedding,
        state.query,
        state.memory,
        state.ingestion,
        state.runtime,
    ]);
    format!("{:x}", Sha256::digest(values.to_string()))
}

fn configured_auth_principals(root: &Table) -> Vec<AuthPrincipalSettings> {
    table(root, "auth")
        .and_then(|auth| auth.get("tokens"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_table)
                .filter_map(|item| {
                    Some(AuthPrincipalSettings {
                        principal: item.get("principal")?.as_str()?.to_string(),
                        token_env: item.get("token_env")?.as_str()?.to_string(),
                        // The runtime's default for a token without scopes.
                        scopes: if item.contains_key("scopes") {
                            table_string_array(item, "scopes")
                        } else {
                            vec!["query".into(), "status".into()]
                        },
                        acl: table_string_array(item, "acl"),
                    })
                })
                .take(MAX_AUTH_PRINCIPALS)
                .collect()
        })
        .unwrap_or_default()
}

fn retained_auth_principal_names(root: &Table) -> BTreeSet<String> {
    let disabled = table(root, "auth")
        .and_then(|auth| auth.get("disabled_principals"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
    let mut names = disabled.clone();
    names.insert(OWNER_PRINCIPAL.to_string());
    names
}

fn retained_auth_token_names(root: &Table) -> BTreeSet<String> {
    let retained = retained_auth_principal_names(root);
    configured_auth_principals(root)
        .into_iter()
        .filter(|principal| retained.contains(&principal.principal))
        .map(|principal| principal.token_env)
        .collect()
}

fn configured_sources(root: &Table) -> Vec<SourceSettings> {
    root.get("sources")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_table)
                .filter_map(|item| {
                    let kind = item.get("kind")?.as_str()?.to_string();
                    // The runtime keeps chat sources off until they are
                    // enabled explicitly.
                    let default_enabled = !matches!(kind.as_str(), "slack" | "discord");
                    Some(SourceSettings {
                        name: item.get("name")?.as_str()?.to_string(),
                        editable: kind != "external",
                        kind,
                        enabled: item
                            .get("enabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(default_enabled),
                        project: item
                            .get("project")
                            .and_then(Value::as_str)
                            .unwrap_or("default")
                            .to_string(),
                        root: table_optional_string(item, "root"),
                        source: table_optional_string(item, "source"),
                        channels: table_string_array(item, "channels"),
                        folders: table_string_array(item, "folders"),
                        exclude_folders: table_string_array(item, "exclude_folders"),
                        repositories: table_string_array(item, "repositories"),
                        servers: table_string_array(item, "servers"),
                        teams: table_string_array(item, "teams"),
                        team_names: table_string_array(item, "team_names"),
                        communities: table_string_array(item, "communities"),
                        community_names: table_string_array(item, "community_names"),
                        token_env: table_optional_string(item, "token_env"),
                        token_path: table_optional_string(item, "token"),
                        oauth_client_path: table_optional_string(item, "oauth_client"),
                        query: table_optional_string(item, "query"),
                        labels: table_string_array(item, "labels"),
                        max_content_chars: table_optional_usize(item, "max_content_chars"),
                        permission_acl: item
                            .get("permission_acl")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        urls: table_string_array(item, "urls"),
                        allowed_domains: table_string_array(item, "allowed_domains"),
                        max_documents: table_optional_usize(item, "max_documents"),
                        max_bytes: table_optional_u64(item, "max_bytes"),
                        max_duration_seconds: table_optional_u64(item, "max_duration_seconds"),
                        exclude: table_string_array(item, "exclude"),
                        acl: table_string_array(item, "acl"),
                    })
                })
                .take(MAX_SOURCES)
                .collect()
        })
        .unwrap_or_default()
}

fn configured_source_projects(root: &Table) -> BTreeSet<String> {
    configured_sources(root)
        .into_iter()
        .map(|source| source.project.trim().to_ascii_lowercase())
        .collect()
}

fn configured_workspaces(root: &Table) -> Vec<WorkspaceSettings> {
    let explicit = root
        .get("workspaces")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_table)
                .filter_map(|item| {
                    Some(WorkspaceSettings {
                        id: item.get("id")?.as_str()?.to_string(),
                        name: item.get("name")?.as_str()?.to_string(),
                        account_label: item
                            .get("account_label")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        color: item
                            .get("color")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    })
                })
                .take(MAX_WORKSPACES)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !explicit.is_empty() {
        return explicit;
    }

    let mut projects = BTreeSet::new();
    if let Some(sources) = root.get("sources").and_then(Value::as_array) {
        for source in sources {
            if let Some(project) = source
                .as_table()
                .and_then(|table| table.get("project"))
                .and_then(Value::as_str)
            {
                projects.insert(project.to_ascii_lowercase());
            }
        }
    }
    let fallback = prioritized_workspace_projects(projects);
    if !fallback.is_empty() {
        return fallback;
    }
    ["work", "personal", "special"]
        .into_iter()
        .map(|id| WorkspaceSettings {
            id: id.to_string(),
            name: title_case(id),
            account_label: None,
            color: None,
        })
        .collect()
}

fn prioritized_workspace_projects(projects: BTreeSet<String>) -> Vec<WorkspaceSettings> {
    let mut result = Vec::new();
    let mut remaining = projects;
    for id in ["work", "personal", "special"] {
        if remaining.remove(id) {
            result.push(WorkspaceSettings {
                id: id.to_string(),
                name: title_case(id),
                account_label: None,
                color: None,
            });
        }
    }
    for id in remaining {
        if result.len() >= MAX_WORKSPACES {
            break;
        }
        let name = title_case(&id);
        result.push(WorkspaceSettings {
            id,
            name,
            account_label: None,
            color: None,
        });
    }
    result.truncate(MAX_WORKSPACES);
    result
}

fn local_reranker_secret_name(root: &Table) -> Option<String> {
    nested_table(root, "query", "local_reranker")
        .and_then(|profile| table_optional_string(profile, "api_key_env"))
}

fn referenced_secret_names(root: &Table) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    names.extend(local_reranker_secret_name(root));
    for (section, key) in [("embedding", "api_key_env"), ("query", "api_key_env")] {
        if let Some(name) = optional_string(root, section, key) {
            names.insert(name);
        }
    }
    if let Some(sources) = root.get("sources").and_then(Value::as_array) {
        for name in sources
            .iter()
            .filter_map(Value::as_table)
            .filter_map(|source| table_optional_string(source, "token_env"))
        {
            names.insert(name);
        }
    }
    if let Some(principals) = table(root, "auth")
        .and_then(|auth| auth.get("tokens"))
        .and_then(Value::as_array)
    {
        for name in principals
            .iter()
            .filter_map(Value::as_table)
            .filter_map(|principal| table_optional_string(principal, "token_env"))
        {
            names.insert(name);
        }
    }
    names
}

fn update_secret_names(update: &SettingsUpdate) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for name in [
        update.embedding.api_key_env.as_ref(),
        update.query.api_key_env.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        names.insert(name.clone());
    }
    names.extend(
        update
            .sources
            .iter()
            .filter_map(|source| source.token_env.as_ref().cloned()),
    );
    names.extend(
        update
            .auth_principals
            .iter()
            .map(|principal| principal.token_env.clone()),
    );
    names
}

#[cfg(test)]
fn validate_update(update: &mut SettingsUpdate) -> Result<(), String> {
    validate_update_with_legacy_scopes(update, &BTreeSet::new())
}

fn validate_update_with_legacy_scopes(
    update: &mut SettingsUpdate,
    legacy_source_scopes: &BTreeSet<String>,
) -> Result<(), String> {
    if update.workspaces.is_empty() || update.workspaces.len() > MAX_WORKSPACES {
        return Err(format!(
            "configure between 1 and {MAX_WORKSPACES} workspaces"
        ));
    }
    let mut ids = BTreeSet::new();
    for workspace in &mut update.workspaces {
        workspace.id = workspace.id.trim().to_ascii_lowercase();
        workspace.name = workspace.name.trim().to_string();
        validate_workspace_id(&workspace.id)?;
        bounded_text("workspace name", &workspace.name, 80)?;
        if !ids.insert(workspace.id.clone()) {
            return Err(format!("workspace id `{}` is duplicated", workspace.id));
        }
        if let Some(label) = &mut workspace.account_label {
            *label = label.trim().to_string();
            bounded_text("account label", label, 128)?;
        }
        if let Some(color) = &workspace.color
            && (!color.starts_with('#')
                || color.len() != 7
                || !color[1..]
                    .chars()
                    .all(|character| character.is_ascii_hexdigit()))
        {
            return Err("workspace colors must use #RRGGBB".into());
        }
    }
    validate_sources(&mut update.sources, &ids, legacy_source_scopes)?;
    validate_auth_principals(&mut update.auth_principals)?;

    validate_provider("embedding", &update.embedding.provider)?;
    validate_url("embedding", &update.embedding.base_url)?;
    validate_provider_url(
        "embedding",
        &update.embedding.provider,
        &update.embedding.base_url,
    )?;
    bounded_text("embedding model", update.embedding.model.trim(), 256)?;
    validate_optional_env(&update.embedding.api_key_env)?;
    bounded("embedding dimension", update.embedding.dimension, 1, 65_536)?;
    bounded(
        "embedding cache entries",
        update.embedding.cache_max_entries,
        0,
        5_000_000,
    )?;
    bounded(
        "embedding concurrency",
        update.embedding.request_concurrency,
        1,
        64,
    )?;
    bounded_u64(
        "embedding request timeout",
        update.embedding.request_timeout_seconds,
        1,
        3600,
    )?;
    bounded_u64(
        "embedding startup timeout",
        update.embedding.startup_timeout_seconds,
        1,
        3600,
    )?;
    bounded(
        "embedding memory limit",
        update.embedding.memory_limit_mb as usize,
        256,
        262_144,
    )?;

    validate_provider("query", &update.query.provider)?;
    validate_url("query", &update.query.base_url)?;
    validate_provider_url("query", &update.query.provider, &update.query.base_url)?;
    bounded_text("query model", update.query.model.trim(), 256)?;
    validate_optional_env(&update.query.api_key_env)?;
    bounded("planned queries", update.query.max_planned_queries, 1, 8)?;
    bounded("retrieval limit", update.query.retrieval_limit, 1, 100)?;
    bounded("result limit", update.query.result_limit, 1, 50)?;
    bounded("context tokens", update.query.context_tokens, 256, 131_072)?;
    bounded("output tokens", update.query.output_tokens, 64, 32_768)?;
    bounded("query concurrency", update.query.request_concurrency, 1, 32)?;
    bounded_u64(
        "query request timeout",
        update.query.request_timeout_seconds,
        1,
        600,
    )?;
    bounded_u64(
        "answer timeout",
        update.query.answer_timeout_seconds,
        1,
        600,
    )?;
    bounded(
        "query cache entries",
        update.query.cache_max_entries,
        0,
        1_000_000,
    )?;
    bounded_u64(
        "query cache lifetime",
        update.query.cache_ttl_seconds,
        0,
        604_800,
    )?;

    bounded(
        "active native memories",
        update.memory.max_active,
        1,
        1_000_000,
    )?;
    bounded_fraction(
        "default memory confidence",
        update.memory.default_confidence,
    )?;
    bounded_fraction(
        "default memory importance",
        update.memory.default_importance,
    )?;

    bounded(
        "documents per source",
        update.ingestion.max_documents_per_source,
        1,
        1_000_000,
    )?;
    bounded(
        "document batch size",
        update.ingestion.document_batch_size,
        1,
        2048,
    )?;
    bounded(
        "ingestion concurrency",
        update.ingestion.request_concurrency,
        1,
        32,
    )?;
    bounded_u64(
        "bytes per source",
        update.ingestion.max_bytes_per_source,
        1024,
        1024 * 1024 * 1024 * 1024,
    )?;
    bounded_u64(
        "ingestion duration",
        update.ingestion.max_duration_seconds,
        1,
        86_400,
    )?;
    bounded_u64(
        "sync freshness",
        update.ingestion.sync_freshness_hours,
        0,
        8_760,
    )?;
    bounded_u64(
        "connector timeout",
        update.runtime.connector_timeout_seconds,
        1,
        86_400,
    )?;
    bounded(
        "audit events",
        update.runtime.audit_max_events,
        100,
        1_000_000,
    )?;
    let data_path = Path::new(update.runtime.data_dir.trim());
    if !data_path.is_absolute()
        || data_path.parent().is_none()
        || data_path
            .parent()
            .is_none_or(|parent| parent.parent().is_none())
    {
        return Err("data directory must be an absolute non-root path".into());
    }
    update.runtime.data_dir = data_path.display().to_string();
    let referenced_secrets = update_secret_names(update);
    for secret in &update.secrets {
        validate_env_name(&secret.name)?;
        if !referenced_secrets.contains(&secret.name) {
            return Err(format!(
                "secret `{}` is not referenced by the saved settings",
                secret.name
            ));
        }
        if secret.clear && secret.value.is_some() {
            return Err(format!(
                "secret `{}` cannot be set and cleared together",
                secret.name
            ));
        }
        if let Some(value) = &secret.value
            && (value.is_empty()
                || value.len() > MAX_SECRET_BYTES
                || value.contains(['\n', '\r', '\0'])
                || value.trim() != value
                || value.starts_with(['"', '\''])
                || value.ends_with(['"', '\'']))
        {
            return Err(format!("secret `{}` has an invalid value", secret.name));
        }
    }
    Ok(())
}

fn apply_update(root: &mut Table, update: &SettingsUpdate, secret_path: &Path) {
    root.insert(
        "data_dir".into(),
        Value::String(update.runtime.data_dir.clone()),
    );
    root.insert(
        "workspaces".into(),
        Value::Array(workspace_values(root, update)),
    );
    apply_sources(root, &update.sources);
    apply_auth_principals(root, &update.auth_principals);

    set_string(root, "embedding", "base_url", &update.embedding.base_url);
    set_string(root, "embedding", "model", &update.embedding.model);
    set_optional_string(
        root,
        "embedding",
        "api_key_env",
        &update.embedding.api_key_env,
    );
    set_integer(
        root,
        "embedding",
        "dimension",
        update.embedding.dimension as i64,
    );
    set_integer(
        root,
        "embedding",
        "cache_max_entries",
        update.embedding.cache_max_entries as i64,
    );
    set_integer(
        root,
        "embedding",
        "request_timeout_seconds",
        update.embedding.request_timeout_seconds as i64,
    );
    set_integer(
        root,
        "embedding",
        "request_concurrency",
        update.embedding.request_concurrency as i64,
    );
    set_nested_integer(
        root,
        "embedding",
        "service",
        "startup_timeout_seconds",
        update.embedding.startup_timeout_seconds as i64,
    );
    set_nested_integer(
        root,
        "embedding",
        "service",
        "memory_limit_mb",
        update.embedding.memory_limit_mb as i64,
    );

    set_bool(
        root,
        "query",
        "synthesis_enabled",
        update.query.synthesis_enabled,
    );
    set_string(root, "query", "base_url", &update.query.base_url);
    set_string(root, "query", "model", &update.query.model);
    set_optional_string(root, "query", "api_key_env", &update.query.api_key_env);
    for (key, value) in [
        (
            "max_planned_queries",
            update.query.max_planned_queries as i64,
        ),
        ("retrieval_limit", update.query.retrieval_limit as i64),
        ("result_limit", update.query.result_limit as i64),
        ("context_tokens", update.query.context_tokens as i64),
        ("output_tokens", update.query.output_tokens as i64),
        (
            "request_timeout_seconds",
            update.query.request_timeout_seconds as i64,
        ),
        (
            "answer_timeout_seconds",
            update.query.answer_timeout_seconds as i64,
        ),
        (
            "request_concurrency",
            update.query.request_concurrency as i64,
        ),
        ("cache_max_entries", update.query.cache_max_entries as i64),
        ("cache_ttl_seconds", update.query.cache_ttl_seconds as i64),
    ] {
        set_integer(root, "query", key, value);
    }

    set_integer(
        root,
        "memory",
        "max_active",
        update.memory.max_active as i64,
    );
    set_float(
        root,
        "memory",
        "default_confidence",
        update.memory.default_confidence,
    );
    set_float(
        root,
        "memory",
        "default_importance",
        update.memory.default_importance,
    );

    for (key, value) in [
        (
            "max_documents_per_source",
            update.ingestion.max_documents_per_source as i64,
        ),
        (
            "max_bytes_per_source",
            update.ingestion.max_bytes_per_source as i64,
        ),
        (
            "max_duration_seconds",
            update.ingestion.max_duration_seconds as i64,
        ),
        (
            "document_batch_size",
            update.ingestion.document_batch_size as i64,
        ),
        (
            "request_concurrency",
            update.ingestion.request_concurrency as i64,
        ),
        (
            "sync_freshness_hours",
            update.ingestion.sync_freshness_hours as i64,
        ),
    ] {
        set_integer(root, "ingestion", key, value);
    }
    set_integer(
        root,
        "connectors",
        "timeout_seconds",
        update.runtime.connector_timeout_seconds as i64,
    );
    set_integer(
        root,
        "auth",
        "audit_max_events",
        update.runtime.audit_max_events as i64,
    );
    if !update.secrets.is_empty() && secret_storage_backend(root) != "native" {
        set_string(
            root,
            "runtime",
            "env_file",
            &secret_path.display().to_string(),
        );
    }
}

fn apply_auth_principals(root: &mut Table, principals: &[AuthPrincipalSettings]) {
    let retained_names = retained_auth_principal_names(root);
    let incoming_names = principals
        .iter()
        .map(|principal| principal.principal.as_str())
        .collect::<BTreeSet<_>>();
    let mut rendered = root
        .get("auth")
        .and_then(Value::as_table)
        .and_then(|auth| auth.get("tokens"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
        .filter(|principal| {
            principal
                .get("principal")
                .and_then(Value::as_str)
                .is_some_and(|name| {
                    retained_names.contains(name)
                        && (name == OWNER_PRINCIPAL || !incoming_names.contains(name))
                })
        })
        .cloned()
        .map(Value::Table)
        .collect::<Vec<_>>();
    rendered.extend(
        principals
            .iter()
            .filter(|principal| principal.principal != OWNER_PRINCIPAL)
            .map(|principal| {
                let mut table = Table::new();
                table.insert(
                    "principal".into(),
                    Value::String(principal.principal.clone()),
                );
                table.insert(
                    "token_env".into(),
                    Value::String(principal.token_env.clone()),
                );
                set_table_string_array(&mut table, "scopes", &principal.scopes);
                set_table_string_array(&mut table, "acl", &principal.acl);
                Value::Table(table)
            }),
    );
    retain_principal_expiry(root, &rendered);
    mutable_table(root, "auth").insert("tokens".into(), Value::Array(rendered));
}

/// Keep `auth.principal_expiry` in step with the `next` token rows, before
/// they replace the current ones. The runtime refuses an expiry that names no
/// configured token, so a removed principal's goes with it; a renamed
/// principal (same token, new name) keeps its expiry.
fn retain_principal_expiry(root: &mut Table, next: &[Value]) {
    let field = |row: &Value, key: &str| row.get(key).and_then(Value::as_str).map(str::to_string);
    let current = table(root, "auth")
        .and_then(|auth| auth.get("tokens"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let has = |rows: &[Value], name: &str| {
        rows.iter()
            .any(|row| field(row, "principal").as_deref() == Some(name))
    };
    let Some(expiry) = root
        .get_mut("auth")
        .and_then(|auth| auth.get_mut("principal_expiry"))
        .and_then(Value::as_table_mut)
    else {
        return;
    };
    let orphaned = expiry
        .keys()
        .filter(|name| !has(next, name))
        .cloned()
        .collect::<Vec<_>>();
    for name in orphaned {
        let Some(expires_at) = expiry.remove(&name) else {
            continue;
        };
        let token = current
            .iter()
            .find(|row| field(row, "principal").as_deref() == Some(name.as_str()))
            .and_then(|row| field(row, "token_env"));
        let renamed = token.and_then(|token| {
            next.iter()
                .filter(|row| field(row, "token_env").as_deref() == Some(token.as_str()))
                .find_map(|row| field(row, "principal"))
                .filter(|name| !has(&current, name))
        });
        if let Some(renamed) = renamed {
            expiry.entry(renamed).or_insert(expires_at);
        }
    }
}

/// The server refuses to start when a principal's token is not set, so a save must not add a
/// principal without one or clear the token of one it keeps. A principal saved earlier whose
/// token is not stored here is left alone: the server's own environment may hold it.
fn validate_new_auth_tokens(
    root: &Table,
    update: &SettingsUpdate,
    previous: &BTreeSet<String>,
    secret_path: &Path,
) -> Result<(), String> {
    let native = secret_storage_backend(root) == "native";
    for principal in &update.auth_principals {
        let name = &principal.token_env;
        let change = update
            .secrets
            .iter()
            .rfind(|secret| secret.name == *name && (secret.clear || secret.value.is_some()));
        let set = match change {
            Some(secret) if !secret.clear => true,
            None if previous.contains(name) => true,
            None if native => secure_storage::get(name)?.is_some(),
            None => env_or_file_value(&read_secret_map(secret_path)?, name).is_some(),
            Some(_) => !native && env_or_file_value(&BTreeMap::new(), name).is_some(),
        };
        if !set {
            return Err(format!(
                "{} has no bearer token, and the Cortana server does not start without it. Enter a token or remove the principal.",
                principal.principal
            ));
        }
    }
    Ok(())
}

fn validate_auth_principals(principals: &mut [AuthPrincipalSettings]) -> Result<(), String> {
    if principals.len() > MAX_AUTH_PRINCIPALS {
        return Err(format!(
            "configure no more than {MAX_AUTH_PRINCIPALS} auth principals"
        ));
    }
    let mut names = BTreeSet::new();
    let mut token_envs = BTreeSet::new();
    for principal in principals {
        principal.principal = principal.principal.trim().to_string();
        principal.token_env = principal.token_env.trim().to_string();
        if principal.principal == OWNER_PRINCIPAL {
            return Err("the owner auth principal is managed internally".into());
        }
        if principal.principal.is_empty()
            || principal.principal.len() > 128
            || !principal.principal.chars().all(|character| {
                character.is_ascii_alphanumeric()
                    || matches!(character, '-' | '_' | '.' | '@' | ':')
            })
        {
            return Err(
                "auth principal names must use 1-128 letters, numbers, or . _ @ : -".into(),
            );
        }
        if !names.insert(principal.principal.clone()) {
            return Err(format!(
                "auth principal `{}` is duplicated",
                principal.principal
            ));
        }
        validate_env_name(&principal.token_env)?;
        if !token_envs.insert(principal.token_env.clone()) {
            return Err(format!(
                "auth token environment `{}` is reused",
                principal.token_env
            ));
        }
        normalize_string_list("auth scope", &mut principal.scopes, 4, 16)?;
        if principal.scopes.is_empty()
            || principal
                .scopes
                .iter()
                .any(|scope| !matches!(scope.as_str(), "query" | "status" | "admin" | "memory"))
        {
            return Err(format!(
                "auth principal `{}` must have query, status, admin, or memory scopes",
                principal.principal
            ));
        }
        normalize_string_list("auth ACL", &mut principal.acl, 100, 128)?;
        // The runtime refuses to start with these labels.
        if let Some(label) = principal
            .acl
            .iter()
            .find(|label| *label == "*" || label.starts_with("gitlab-project:"))
        {
            return Err(format!(
                "auth principal `{}` cannot use the reserved ACL label `{label}`; list the workspace ids it may read",
                principal.principal
            ));
        }
    }
    Ok(())
}

fn apply_sources(root: &mut Table, sources: &[SourceSettings]) {
    let mut existing = root
        .get("sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
        .filter_map(|table| Some((table.get("name")?.as_str()?.to_string(), table.to_owned())))
        .collect::<BTreeMap<_, _>>();
    let rendered = sources
        .iter()
        .map(|source| {
            let mut table = existing.remove(&source.name).unwrap_or_default();
            table.insert("name".into(), Value::String(source.name.clone()));
            table.insert("kind".into(), Value::String(source.kind.clone()));
            table.insert("enabled".into(), Value::Boolean(source.enabled));
            table.insert("project".into(), Value::String(source.project.clone()));
            if source.kind != "external" {
                set_table_optional_string(&mut table, "root", &source.root);
                set_table_optional_string(&mut table, "source", &source.source);
                set_table_string_array(&mut table, "channels", &source.channels);
                set_table_string_array(&mut table, "folders", &source.folders);
                set_table_string_array(&mut table, "exclude_folders", &source.exclude_folders);
                set_table_string_array(&mut table, "repositories", &source.repositories);
                set_table_string_array(&mut table, "servers", &source.servers);
                set_table_string_array(&mut table, "teams", &source.teams);
                set_table_string_array(&mut table, "team_names", &source.team_names);
                set_table_string_array(&mut table, "communities", &source.communities);
                set_table_string_array(&mut table, "community_names", &source.community_names);
                set_table_optional_string(&mut table, "token_env", &source.token_env);
                set_table_optional_string(&mut table, "token", &source.token_path);
                set_table_optional_string(&mut table, "oauth_client", &source.oauth_client_path);
                set_table_optional_string(&mut table, "query", &source.query);
                set_table_string_array(&mut table, "labels", &source.labels);
                set_table_optional_integer(
                    &mut table,
                    "max_content_chars",
                    source.max_content_chars.map(|value| value as i64),
                );
                if source.permission_acl {
                    table.insert("permission_acl".into(), Value::Boolean(true));
                } else {
                    table.remove("permission_acl");
                }
                set_table_string_array(&mut table, "urls", &source.urls);
                set_table_string_array(&mut table, "allowed_domains", &source.allowed_domains);
                set_table_optional_integer(
                    &mut table,
                    "max_documents",
                    source.max_documents.map(|value| value as i64),
                );
                set_table_optional_integer(
                    &mut table,
                    "max_bytes",
                    source.max_bytes.and_then(|value| i64::try_from(value).ok()),
                );
                set_table_optional_integer(
                    &mut table,
                    "max_duration_seconds",
                    source
                        .max_duration_seconds
                        .and_then(|value| i64::try_from(value).ok()),
                );
                set_table_string_array(&mut table, "exclude", &source.exclude);
                set_table_string_array(&mut table, "acl", &source.acl);
            }
            Value::Table(table)
        })
        .collect();
    root.insert("sources".into(), Value::Array(rendered));
}

fn apply_secret_updates(
    secrets: &mut BTreeMap<String, String>,
    updates: &[SecretUpdate],
) -> Result<(), String> {
    for update in updates {
        if update.clear {
            secrets.remove(&update.name);
        } else if let Some(value) = &update.value {
            secrets.insert(update.name.clone(), value.clone());
        }
    }
    Ok(())
}

fn secret_storage_backend(root: &Table) -> &'static str {
    table(root, "desktop")
        .and_then(|desktop| desktop.get("secret_storage"))
        .and_then(Value::as_str)
        .filter(|value| *value == "native")
        .map_or("file", |_| "native")
}

fn auth_flag(root: &Table, key: &str) -> bool {
    table(root, "auth")
        .and_then(|auth| auth.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn owner_keychain_entry_name(root: &Table) -> Result<Option<String>, String> {
    if !auth_flag(root, "owner_token_native") {
        return Ok(None);
    }
    let id = table(root, "auth")
        .and_then(|auth| auth.get("owner_keychain_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| "native owner auth is missing owner_keychain_id".to_string())?;
    let id = uuid::Uuid::parse_str(id)
        .map_err(|_| "auth.owner_keychain_id must be a UUID".to_string())?;
    Ok(Some(format!("{OWNER_TOKEN_ENV}:{}", id.hyphenated())))
}

fn set_secret_storage_backend(root: &mut Table, backend: &str) -> Result<(), String> {
    if root.get("desktop").is_some_and(|value| !value.is_table()) {
        return Err("settings section `desktop` must be a TOML table".into());
    }
    mutable_table(root, "desktop").insert("secret_storage".into(), Value::String(backend.into()));
    Ok(())
}

fn apply_native_secret_updates(
    updates: &[SecretUpdate],
    removed_names: &[String],
) -> Result<BTreeMap<String, Option<String>>, String> {
    let mut names = BTreeSet::new();
    names.extend(updates.iter().map(|update| update.name.clone()));
    names.extend(removed_names.iter().cloned());
    let previous = names
        .iter()
        .map(|name| Ok((name.clone(), secure_storage::get(name)?)))
        .collect::<Result<BTreeMap<_, _>, String>>()?;
    let result = (|| {
        for update in updates {
            if update.clear {
                secure_storage::clear(&update.name)?;
            } else if let Some(value) = &update.value {
                secure_storage::set(&update.name, value)?;
            }
        }
        for name in removed_names {
            secure_storage::clear(name)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = restore_native_values(&previous);
        return Err(error);
    }
    Ok(previous)
}

fn restore_native_values(previous: &BTreeMap<String, Option<String>>) -> Result<(), String> {
    for (name, value) in previous {
        if let Some(value) = value {
            secure_storage::set(name, value)?;
        } else {
            secure_storage::clear(name)?;
        }
    }
    Ok(())
}

/// The runtime's rule (`cortana_core::config`): an empty or relative XDG
/// folder is ignored. Desktop must agree, or the two read different settings.
fn xdg_directory(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

pub fn default_config_path() -> PathBuf {
    std::env::var_os("CORTANA_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            xdg_directory(std::env::var_os("XDG_CONFIG_HOME"))
                .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
                .unwrap_or_else(|| PathBuf::from(".config"))
                .join("cortana/config.toml")
        })
}

/// Ensure Desktop has a generated owner credential in the OS keychain. Only
/// credentials marked as generated by Cortana are migrated from the env file;
/// connector and provider credentials remain under their existing storage
/// policy.
///
/// Builds without a stable code-signing identity (ad-hoc signed macOS
/// previews) keep the token in the owner-only secret file instead, and move a
/// token an earlier build put in the keychain back there; see
/// [`secure_storage::owner_token_uses_native_storage`].
pub fn ensure_desktop_owner_auth(config_path: &Path) -> Result<bool, String> {
    ensure_desktop_owner_auth_for(
        config_path,
        secure_storage::owner_token_uses_native_storage(),
        secure_storage::get,
        secure_storage::set,
        secure_storage::clear,
    )
}

#[cfg(test)]
fn ensure_desktop_owner_auth_with(
    config_path: &Path,
    get_secret: impl FnMut(&str) -> Result<Option<String>, String>,
    set_secret: impl FnMut(&str, &str) -> Result<(), String>,
    clear_secret: impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, String> {
    ensure_desktop_owner_auth_for(config_path, true, get_secret, set_secret, clear_secret)
}

fn ensure_desktop_owner_auth_for(
    config_path: &Path,
    native_owner_storage: bool,
    mut get_secret: impl FnMut(&str) -> Result<Option<String>, String>,
    mut set_secret: impl FnMut(&str, &str) -> Result<(), String>,
    mut clear_secret: impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, String> {
    reject_symlink(config_path)?;
    let _config_lock = lock_config_file(config_path)?;
    let original_config = read_settings_file(config_path, "Cortana settings")?;
    let mut root = match &original_config {
        Some(body) => toml::from_str::<Table>(body)
            .map_err(|error| format!("parse Cortana settings: {error}"))?,
        None => Table::new(),
    };
    let auth = table(&root, "auth");
    if auth
        .and_then(|auth| auth.get("allow_unauthenticated_loopback"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Ok(false);
    }
    let owner_native = auth
        .and_then(|auth| auth.get("owner_token_native"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if owner_native {
        owner_keychain_entry_name(&root)?
            .ok_or_else(|| "native owner auth is missing owner_keychain_id".to_string())?;
    }
    let managed = auth
        .and_then(|auth| auth.get("owner_token_managed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit_file_mode = auth
        .is_some_and(|auth| auth.get("owner_token_native").and_then(Value::as_bool) == Some(false));
    let mut owner_rows = root
        .get("auth")
        .and_then(Value::as_table)
        .and_then(|auth| auth.get("tokens"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
        .filter(|entry| entry.get("principal").and_then(Value::as_str) == Some(OWNER_PRINCIPAL));
    let existing_owner = owner_rows.next().cloned();
    if owner_rows.next().is_some() {
        return Err("auth config has duplicate owner principals".into());
    }
    if !native_owner_storage {
        // The runtime creates a file-backed owner token itself when none
        // exists; only a managed keychain token from an earlier build moves.
        return match existing_owner.as_ref() {
            Some(owner) if owner_native && managed && secret_storage_backend(&root) == "file" => {
                move_owner_token_to_file(
                    config_path,
                    root,
                    original_config.as_deref(),
                    owner,
                    &mut get_secret,
                    &mut clear_secret,
                )
            }
            _ => Ok(false),
        };
    }
    if owner_native {
        return if existing_owner.is_some() {
            Ok(false)
        } else {
            Err("native owner auth has no owner token principal".into())
        };
    }
    if existing_owner.is_some() && !managed {
        // A user-provided owner credential stays file-backed until they opt
        // into its migration. An explicit `false` also lets fixtures and
        // headless setups avoid native storage.
        return Ok(false);
    }
    if existing_owner.is_none() && explicit_file_mode {
        return Ok(false);
    }

    let (token_env, was_generated) = match existing_owner.as_ref() {
        Some(owner) => {
            let name = owner
                .get("token_env")
                .and_then(Value::as_str)
                .ok_or_else(|| "generated owner token is missing token_env".to_string())?;
            validate_env_name(name)?;
            (name.to_string(), true)
        }
        None => (OWNER_TOKEN_ENV.to_string(), true),
    };
    let owner_keychain_id = match auth
        .and_then(|auth| auth.get("owner_keychain_id"))
        .and_then(Value::as_str)
    {
        Some(id) => uuid::Uuid::parse_str(id)
            .map_err(|_| "auth.owner_keychain_id must be a UUID".to_string())?
            .hyphenated()
            .to_string(),
        None => uuid::Uuid::new_v4().hyphenated().to_string(),
    };
    let keychain_name = format!("{OWNER_TOKEN_ENV}:{owner_keychain_id}");
    let secret_path = secret_path(&root, config_path)?;
    let file_body = if was_generated {
        read_settings_file(&secret_path, "secret file")?
    } else {
        None
    };
    let file_values = match file_body.as_deref() {
        Some(body) => parse_secret_map(body)?,
        None => BTreeMap::new(),
    };
    let file_token = file_values
        .get(&token_env)
        .filter(|value| !value.is_empty());
    if file_token.is_some() {
        ensure_private_secret_file(&secret_path)?;
    }
    let previous_native = get_secret(&keychain_name)?;
    let token_value = match file_token.cloned().or_else(|| previous_native.clone()) {
        Some(value) => value,
        None => generate_desktop_owner_token()?,
    };
    let token = Zeroizing::new(token_value);
    if root.get("auth").is_some_and(|auth| !auth.is_table()) {
        return Err("auth settings must be a TOML table".into());
    }
    let auth = root
        .entry("auth")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| "auth settings must be a TOML table".to_string())?;
    let tokens = auth
        .entry("tokens")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| "auth tokens must be an array".to_string())?;
    if existing_owner.is_none() {
        let mut owner = Table::new();
        owner.insert("principal".into(), Value::String(OWNER_PRINCIPAL.into()));
        owner.insert("token_env".into(), Value::String(token_env.clone()));
        owner.insert(
            "scopes".into(),
            Value::Array(
                ["query", "status", "admin", "memory"]
                    .into_iter()
                    .map(|scope| Value::String(scope.into()))
                    .collect(),
            ),
        );
        owner.insert("acl".into(), Value::Array(Vec::new()));
        tokens.push(Value::Table(owner));
    }
    auth.insert("owner_token_native".into(), Value::Boolean(true));
    auth.insert("owner_keychain_id".into(), Value::String(owner_keychain_id));
    auth.insert("owner_token_managed".into(), Value::Boolean(true));
    if previous_native.as_deref() != Some(token.as_str())
        && let Err(error) = set_secret(&keychain_name, &token)
    {
        restore_owner_keychain(
            &keychain_name,
            previous_native.as_deref(),
            &mut clear_secret,
            &mut set_secret,
        );
        return Err(error);
    }
    let rendered = toml::to_string_pretty(&root)
        .map_err(|error| format!("serialize Cortana settings: {error}"))?;
    if let Err(error) = atomic_write(config_path, rendered.as_bytes()) {
        restore_owner_keychain(
            &keychain_name,
            previous_native.as_deref(),
            &mut clear_secret,
            &mut set_secret,
        );
        return Err(error);
    }

    if let (Some(body), Some(_)) = (file_body.as_deref(), file_token) {
        let stripped = remove_secret_line(body, &token_env);
        if stripped != body
            && let Err(error) = atomic_write(&secret_path, stripped.as_bytes())
        {
            let restore_config = restore_config_file(config_path, original_config.as_deref());
            restore_owner_keychain(
                &keychain_name,
                previous_native.as_deref(),
                &mut clear_secret,
                &mut set_secret,
            );
            return Err(match restore_config {
                Ok(()) => error,
                Err(restore_error) => {
                    format!("{error}; also failed to restore settings: {restore_error}")
                }
            });
        }
    }
    Ok(true)
}

/// Move a Desktop-managed owner token from the keychain to the owner-only
/// secret file and mark the owner file-backed. Called with the config lock
/// held. A keychain that does not answer (or has no item) leaves everything
/// as it was; the runtime then reports the keychain error itself.
fn move_owner_token_to_file(
    config_path: &Path,
    mut root: Table,
    original_config: Option<&str>,
    owner: &Table,
    get_secret: &mut impl FnMut(&str) -> Result<Option<String>, String>,
    clear_secret: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, String> {
    let token_env = owner
        .get("token_env")
        .and_then(Value::as_str)
        .ok_or_else(|| "generated owner token is missing token_env".to_string())?
        .to_string();
    validate_env_name(&token_env)?;
    let keychain_name = owner_keychain_entry_name(&root)?
        .ok_or_else(|| "native owner auth is missing owner_keychain_id".to_string())?;
    if ["auth", "runtime"]
        .iter()
        .any(|section| root.get(*section).is_some_and(|value| !value.is_table()))
    {
        return Err("auth and runtime settings must be TOML tables".into());
    }
    let secret_path = secret_path(&root, config_path)?;
    if ensure_managed_secret_path(&secret_path, config_path).is_err() {
        return Ok(false);
    }
    let Some(token) = get_secret(&keychain_name)?.map(Zeroizing::new) else {
        return Ok(false);
    };
    let previous_secrets = read_settings_file(&secret_path, "secret file")?;
    if previous_secrets.is_some() {
        ensure_private_secret_file(&secret_path)?;
    }
    let mut secrets = match previous_secrets.as_deref() {
        Some(body) => parse_secret_map(body)?,
        None => BTreeMap::new(),
    };
    secrets.insert(token_env, token.to_string());
    let rendered_secrets = Zeroizing::new(render_secrets(&secrets));
    let auth = mutable_table(&mut root, "auth");
    auth.insert("owner_token_native".into(), Value::Boolean(false));
    auth.remove("owner_keychain_id");
    let runtime = mutable_table(&mut root, "runtime");
    if !runtime.contains_key("env_file") {
        runtime.insert("env_file".into(), Value::String("secrets.env".into()));
    }
    let rendered_config = toml::to_string_pretty(&root)
        .map_err(|error| format!("serialize Cortana settings: {error}"))?;
    atomic_write(&secret_path, rendered_secrets.as_bytes())?;
    if let Err(error) = atomic_write(config_path, rendered_config.as_bytes()) {
        let restored = match previous_secrets.as_deref() {
            Some(body) => atomic_write(&secret_path, body.as_bytes()),
            None => fs::remove_file(&secret_path)
                .map_err(|remove| format!("remove new secret file: {remove}")),
        };
        let _ = restore_config_file(config_path, original_config);
        return Err(match restored {
            Ok(()) => error,
            Err(restore_error) => {
                format!("{error}; also failed to restore secrets: {restore_error}")
            }
        });
    }
    // The file now holds the token; a stale keychain copy is only removed.
    let _ = clear_secret(&keychain_name);
    Ok(true)
}

fn restore_owner_keychain(
    name: &str,
    previous: Option<&str>,
    clear_secret: &mut impl FnMut(&str) -> Result<(), String>,
    set_secret: &mut impl FnMut(&str, &str) -> Result<(), String>,
) {
    if let Some(value) = previous {
        let _ = set_secret(name, value);
    } else {
        let _ = clear_secret(name);
    }
}

fn restore_config_file(path: &Path, original: Option<&str>) -> Result<(), String> {
    if let Some(body) = original {
        atomic_write(path, body.as_bytes())
    } else {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("remove new settings file: {error}")),
        }
    }
}

fn remove_secret_line(body: &str, name: &str) -> String {
    let lines = body
        .lines()
        .filter(|line| {
            line.trim()
                .split_once('=')
                .is_none_or(|(candidate, _)| candidate.trim() != name)
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

fn ensure_private_secret_file(_path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(_path)
            .map_err(|error| format!("inspect secret file: {error}"))?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            return Err(format!(
                "refusing to migrate an owner token from non-private secret file {}",
                _path.display()
            ));
        }
    }
    Ok(())
}

fn generate_desktop_owner_token() -> Result<String, String> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|error| format!("generate owner bearer token: {error}"))?;
    let token = URL_SAFE_NO_PAD.encode(bytes);
    bytes.fill(0);
    Ok(token)
}

/// Acquire the per-config lock used by all desktop configuration writers.
///
/// The lock file is intentionally retained after release: its inode is the
/// stable cross-process synchronization primitive, while the advisory lock is
/// held only for the duration of the returned file handle.
pub fn lock_config_file(config_path: &Path) -> Result<std::fs::File, String> {
    let parent = config_path
        .parent()
        .ok_or_else(|| "Cortana config path has no parent directory".to_string())?;
    fs::create_dir_all(parent).map_err(|error| format!("create config lock directory: {error}"))?;
    let lock_path = config_lock_path(config_path);
    reject_symlink(&lock_path)?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&lock_path)
        .map_err(|error| format!("open config lock {}: {error}", lock_path.display()))?;
    set_owner_only_file(&file)?;
    file.lock_exclusive()
        .map_err(|error| format!("lock config {}: {error}", config_path.display()))?;
    Ok(file)
}

pub fn config_lock_path(config_path: &Path) -> PathBuf {
    let name = config_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    config_path.with_file_name(format!(".{name}.lock"))
}

fn default_data_path() -> PathBuf {
    xdg_directory(std::env::var_os("XDG_DATA_HOME"))
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"))
        .join("cortana")
}

fn secret_path(root: &Table, config_path: &Path) -> Result<PathBuf, String> {
    let config_dir = config_path
        .parent()
        .ok_or_else(|| "Cortana config path has no parent directory".to_string())?;
    let path = optional_string(root, "runtime", "env_file")
        .map(PathBuf::from)
        .unwrap_or_else(|| config_dir.join("secrets.env"));
    if !path.is_absolute() {
        return Ok(config_dir.join(path));
    }
    Ok(path)
}

fn ensure_managed_secret_path(path: &Path, config_path: &Path) -> Result<(), String> {
    let config_dir = config_path
        .parent()
        .ok_or_else(|| "Cortana config path has no parent directory".to_string())?;
    let managed_path = config_dir.join("secrets.env");
    if path != managed_path {
        return Err(format!(
            "the configured secret file {} is externally managed; remove runtime.env_file or update it outside Cortana Desktop",
            path.display()
        ));
    }
    Ok(())
}

fn validate_mutable_sections(root: &Table) -> Result<(), String> {
    for section in [
        "embedding",
        "query",
        "memory",
        "ingestion",
        "connectors",
        "auth",
        "runtime",
        "desktop",
    ] {
        if root.get(section).is_some_and(|value| !value.is_table()) {
            return Err(format!("settings section `{section}` must be a TOML table"));
        }
    }
    if nested_table(root, "embedding", "service").is_none()
        && table(root, "embedding")
            .and_then(|section| section.get("service"))
            .is_some()
    {
        return Err("settings section `embedding.service` must be a TOML table".into());
    }
    Ok(())
}

fn validate_external_sources(root: &Table, sources: &[SourceSettings]) -> Result<(), String> {
    let existing_external = root
        .get("sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
        .filter(|source| source.get("kind").and_then(Value::as_str) == Some("external"))
        .filter_map(|source| source.get("name").and_then(Value::as_str))
        .collect::<BTreeSet<_>>();
    for source in sources.iter().filter(|source| source.kind == "external") {
        if !existing_external.contains(source.name.as_str()) {
            return Err(
                "external command sources can be retained but not created in Cortana Desktop"
                    .into(),
            );
        }
    }
    Ok(())
}

/// Keep the sources that `[gitlab_projects]` permission bindings name in the
/// shape the runtime accepts: it refuses the whole config otherwise. Desktop
/// does not edit bindings, and dropping one with a renamed source would widen
/// who can read that project, so such a change is refused.
fn validate_gitlab_bindings(root: &Table, sources: &[SourceSettings]) -> Result<(), String> {
    for name in table(root, "gitlab_projects")
        .into_iter()
        .flat_map(Table::keys)
    {
        let bound = sources.iter().any(|source| {
            source.name == *name
                && matches!(source.kind.as_str(), "gitlab" | "gitlab-activity")
                && source.acl.is_empty()
                && source
                    .repositories
                    .iter()
                    .map(|entry| {
                        entry
                            .split_once('@')
                            .map_or(entry.as_str(), |(path, _)| path)
                    })
                    .collect::<BTreeSet<_>>()
                    .len()
                    == 1
        });
        if !bound {
            return Err(format!(
                "source `{name}` has a GitLab permission binding: keep its name, its kind, one project and no ACL labels, or remove gitlab_projects.{name} from config.toml first"
            ));
        }
    }
    Ok(())
}

fn validate_sources(
    sources: &mut [SourceSettings],
    workspace_ids: &BTreeSet<String>,
    legacy_source_scopes: &BTreeSet<String>,
) -> Result<(), String> {
    if sources.len() > MAX_SOURCES {
        return Err(format!("configure no more than {MAX_SOURCES} sources"));
    }
    let mut names = BTreeSet::new();
    for source in sources.iter_mut() {
        source.name = source.name.trim().to_ascii_lowercase();
        source.kind = source.kind.trim().to_ascii_lowercase();
        source.project = source.project.trim().to_ascii_lowercase();
        validate_source_name(&source.name)?;
        validate_workspace_id(&source.project)?;
        if !names.insert(source.name.clone()) {
            return Err(format!("source name `{}` is duplicated", source.name));
        }
        if !SOURCE_KINDS.contains(&source.kind.as_str()) {
            return Err(format!("source `{}` has an unsupported kind", source.name));
        }
        if !workspace_ids.contains(&source.project)
            && !legacy_source_scopes.contains(&source.project)
        {
            return Err(format!(
                "source `{}` uses unknown workspace `{}`",
                source.name, source.project
            ));
        }
        if source.enabled
            && !workspace_ids.contains(&source.project)
            && legacy_source_scopes.contains(&source.project)
        {
            return Err(format!(
                "source `{}` is enabled but not assigned to a visible workspace `{}`; assign it before enabling or syncing",
                source.name, source.project
            ));
        }
        source.editable = source.kind != "external";
        normalize_optional_text(&mut source.root);
        normalize_optional_text(&mut source.source);
        normalize_optional_text(&mut source.token_env);
        normalize_optional_text(&mut source.token_path);
        normalize_optional_text(&mut source.oauth_client_path);
        normalize_optional_text(&mut source.query);
        for (label, value, maximum) in [
            ("source root", source.root.as_deref(), 4096),
            ("source identifier", source.source.as_deref(), 128),
            ("source token environment", source.token_env.as_deref(), 64),
            ("source token path", source.token_path.as_deref(), 4096),
            (
                "source OAuth client path",
                source.oauth_client_path.as_deref(),
                4096,
            ),
            ("source query", source.query.as_deref(), 2048),
        ] {
            if let Some(value) = value {
                bounded_text(label, value, maximum)?;
                if value.contains(['\n', '\r']) {
                    return Err(format!("{label} contains a line break"));
                }
            }
        }
        normalize_string_list("source channel", &mut source.channels, 100, 128)?;
        normalize_string_list("Apple Notes folder", &mut source.folders, 100, 128)?;
        normalize_string_list(
            "Apple Notes excluded folder",
            &mut source.exclude_folders,
            100,
            128,
        )?;
        if (!source.folders.is_empty() || !source.exclude_folders.is_empty())
            && source.kind != "apple-notes"
        {
            return Err(format!(
                "source `{}` may configure folders only for Apple Notes sources",
                source.name
            ));
        }
        normalize_string_list("source repository", &mut source.repositories, 32, 256)?;
        normalize_string_list("source server", &mut source.servers, 100, 128)?;
        normalize_string_list("source team", &mut source.teams, 1, 12)?;
        normalize_string_list("source team name", &mut source.team_names, 1, 80)?;
        if source.teams.len() != source.team_names.len() {
            return Err(format!(
                "source `{}` must keep Slack team ids and names aligned",
                source.name
            ));
        }
        normalize_string_list("source community", &mut source.communities, 100, 128)?;
        // Two communities may share a display name; only ids are unique.
        if source.community_names.len() > 100 {
            return Err("source community name has too many values".into());
        }
        for name in &mut source.community_names {
            normalize_string_list("source community name", std::slice::from_mut(name), 1, 128)?;
        }
        if source.communities.len() != source.community_names.len() {
            return Err(format!(
                "source `{}` must keep Buzz community ids and names aligned",
                source.name
            ));
        }
        if (!source.communities.is_empty() || !source.community_names.is_empty())
            && source.kind != "buzz"
        {
            return Err(format!(
                "source `{}` may assign communities only for Buzz sources; Slack teams use the `teams` fields",
                source.name
            ));
        }
        validate_website_fields(source)?;
        if source.kind == "github" {
            for repository in &source.repositories {
                if !valid_github_repository(repository) {
                    return Err(format!(
                        "source `{}` has an invalid GitHub repository `{}`; use owner/name",
                        source.name, repository
                    ));
                }
            }
        }
        normalize_string_list("source label", &mut source.labels, 100, 128)?;
        normalize_string_list("source ACL", &mut source.acl, 100, 128)?;
        normalize_string_list("source exclude", &mut source.exclude, 256, 512)?;
        if let Some(token_env) = &source.token_env {
            validate_env_name(token_env)?;
        }
        for exclude in &source.exclude {
            let path = Path::new(exclude);
            if path.is_absolute()
                || path.components().any(|component| {
                    matches!(
                        component,
                        std::path::Component::ParentDir
                            | std::path::Component::RootDir
                            | std::path::Component::Prefix(_)
                    )
                })
            {
                return Err(format!(
                    "source `{}` excludes must be safe relative paths",
                    source.name
                ));
            }
        }
        for (label, value, minimum, maximum) in [
            (
                "content characters",
                source.max_content_chars.map(|value| value as u64),
                1,
                10_000_000,
            ),
            (
                "documents",
                source.max_documents.map(|value| value as u64),
                1,
                1_000_000,
            ),
            ("bytes", source.max_bytes, 1024, 1024 * 1024 * 1024 * 1024),
            ("duration", source.max_duration_seconds, 1, 86_400),
        ] {
            if let Some(value) = value {
                bounded_u64(
                    &format!("source {} {label}", source.name),
                    value,
                    minimum,
                    maximum,
                )?;
            }
        }
        validate_source_paths_and_credentials(source)?;
    }
    let filesystem_roots = sources
        .iter()
        .filter(|source| source.kind == "filesystem")
        .filter_map(|source| source.root.as_deref())
        .map(Path::new)
        .collect::<Vec<_>>();
    for source in sources.iter() {
        for (label, candidate) in [
            ("token", source.token_path.as_deref()),
            ("OAuth client", source.oauth_client_path.as_deref()),
        ] {
            let Some(candidate) = candidate.map(Path::new) else {
                continue;
            };
            if filesystem_roots
                .iter()
                .any(|root| candidate.starts_with(root))
            {
                return Err(format!(
                    "source `{}` {label} path must be outside every filesystem source root",
                    source.name
                ));
            }
        }
    }
    Ok(())
}

/// The same rules the Cortana config applies to `urls` and `allowed_domains`,
/// so a source the desktop saves always loads.
fn validate_website_fields(source: &mut SourceSettings) -> Result<(), String> {
    normalize_string_list("website URL", &mut source.urls, 64, 2048)?;
    normalize_string_list(
        "website allowed domain",
        &mut source.allowed_domains,
        64,
        254,
    )?;
    if source.kind != "website" {
        if !source.urls.is_empty() || !source.allowed_domains.is_empty() {
            return Err(format!(
                "source `{}` may configure urls and allowed_domains only for website sources",
                source.name
            ));
        }
        return Ok(());
    }
    if source.enabled && source.urls.is_empty() {
        return Err(format!(
            "source `{}` requires at least one sitemap or page URL",
            source.name
        ));
    }
    for value in &source.urls {
        let valid = url::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        });
        if !valid {
            return Err(format!(
                "source `{}` has an invalid website URL `{value}`; use an absolute http(s) URL",
                source.name
            ));
        }
    }
    for domain in &source.allowed_domains {
        let host = domain.strip_prefix('.').unwrap_or(domain);
        if host.is_empty()
            || host.len() > 253
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
        {
            return Err(format!(
                "source `{}` has an invalid allowed domain `{domain}`",
                source.name
            ));
        }
    }
    Ok(())
}

fn validate_source_paths_and_credentials(source: &SourceSettings) -> Result<(), String> {
    if let Some(root) = &source.root {
        validate_source_path(&source.name, "root", root)?;
    }
    if let Some(token_path) = &source.token_path {
        validate_source_path(&source.name, "token", token_path)?;
    }
    if let Some(client_path) = &source.oauth_client_path {
        validate_source_path(&source.name, "OAuth client", client_path)?;
    }
    if !source.enabled {
        return Ok(());
    }
    match source.kind.as_str() {
        "filesystem" if source.root.is_none() => {
            Err(format!("filesystem source `{}` needs a root", source.name))
        }
        "slack" if source.channels.is_empty() || source.token_env.is_none() => Err(format!(
            "Slack source `{}` needs channels and a token environment name",
            source.name
        )),
        "discord"
            if source.channels.is_empty()
                || source.token_path.is_none()
                || source.oauth_client_path.is_none()
                || source.token_env.is_some() =>
        {
            Err(format!(
                "Discord source `{}` needs channels, a token destination, and an OAuth client path; token environment names are not supported",
                source.name
            ))
        }
        "github"
            if source.repositories.is_empty()
                || (source.token_env.is_none() && source.token_path.is_none()) =>
        {
            Err(format!(
                "GitHub source `{}` needs repositories and a token environment name or token file",
                source.name
            ))
        }
        "gitlab" | "gitlab-activity"
            if source.repositories.is_empty()
                || (source.token_env.is_none() && source.token_path.is_none()) =>
        {
            Err(format!(
                "GitLab source `{}` needs projects and a token environment name or token file",
                source.name
            ))
        }
        "google-drive" | "gmail" | "google-calendar"
            if source.token_path.is_none() && source.token_env.is_none() =>
        {
            Err(format!(
                "Google source `{}` needs a token file or token environment name",
                source.name
            ))
        }
        _ => Ok(()),
    }
}

fn valid_github_repository(value: &str) -> bool {
    let mut parts = value.trim().split('/');
    let owner = parts.next().unwrap_or_default();
    let repository = parts.next().unwrap_or_default();
    parts.next().is_none()
        && !owner.is_empty()
        && !repository.is_empty()
        && owner.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        && repository.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

fn validate_source_path(source: &str, label: &str, value: &str) -> Result<(), String> {
    let path = Path::new(value);
    if !path.is_absolute()
        || path.parent().is_none()
        || path.parent().is_none_or(|parent| parent.parent().is_none())
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err(format!(
            "source `{source}` {label} must be an absolute path outside the filesystem root"
        ));
    }
    Ok(())
}

fn validate_source_name(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 64
        || !value.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_')
        })
        || !value
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_lowercase() || character.is_ascii_digit())
    {
        return Err(
            "source names must be 1-64 lowercase letters, numbers, dashes, or underscores".into(),
        );
    }
    Ok(())
}

fn normalize_optional_text(value: &mut Option<String>) {
    if let Some(inner) = value {
        *inner = inner.trim().to_string();
        if inner.is_empty() {
            *value = None;
        }
    }
}

fn normalize_string_list(
    label: &str,
    values: &mut [String],
    maximum_items: usize,
    maximum_bytes: usize,
) -> Result<(), String> {
    if values.len() > maximum_items {
        return Err(format!("{label} has too many values"));
    }
    let mut unique = BTreeSet::new();
    for value in values.iter_mut() {
        *value = value.trim().to_string();
        bounded_text(label, value, maximum_bytes)?;
        if value.contains(['\n', '\r']) {
            return Err(format!("{label} contains a line break"));
        }
        if !unique.insert(value.clone()) {
            return Err(format!("{label} contains duplicate values"));
        }
    }
    Ok(())
}

/// Read a settings file without following a symlink at `path`, or `None` when
/// it does not exist. The symlink check and the read happen on one open file
/// descriptor (`O_NOFOLLOW`), so the file cannot be swapped for a symlink
/// between the check and the read.
fn read_settings_file(path: &Path, what: &str) -> Result<Option<String>, String> {
    reject_symlink(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(format!("refusing to use symlinked file {}", path.display()));
        }
        Err(error) => return Err(format!("read {what}: {error}")),
    };
    let mut body = String::new();
    file.read_to_string(&mut body)
        .map_err(|error| format!("read {what}: {error}"))?;
    Ok(Some(body))
}

fn read_config(path: &Path) -> Result<Table, String> {
    let Some(body) = read_settings_file(path, "Cortana settings")? else {
        return Ok(Table::new());
    };
    toml::from_str(&body).map_err(|error| format!("parse Cortana settings: {error}"))
}

/// Parse an env file with the runtime's semantics (`Config::load_environment`
/// in `crates/core`): `NAME=value` lines, `#` comments, names of ASCII
/// alphanumerics and `_`, one matching pair of surrounding quotes removed, and a
/// duplicate name or a NUL in a value rejected rather than resolved last-wins.
fn parse_secret_map(body: &str) -> Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    for (line_number, raw) in body.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| format!("invalid secret file line {}", line_number + 1))?;
        let name = name.trim();
        if name.is_empty()
            || !name
                .chars()
                .all(|character| character == '_' || character.is_ascii_alphanumeric())
        {
            return Err(format!(
                "invalid environment variable name at secret file line {}",
                line_number + 1
            ));
        }
        let value = unquote_secret(value.trim());
        if value.contains('\0') {
            return Err(format!(
                "environment variable value contains NUL at secret file line {}",
                line_number + 1
            ));
        }
        if values.insert(name.to_string(), value.to_string()).is_some() {
            return Err(format!(
                "duplicate environment variable at secret file line {}",
                line_number + 1
            ));
        }
    }
    Ok(values)
}

/// Strip exactly one matching pair of surrounding quotes, as the runtime does;
/// any other quote is part of the value.
fn unquote_secret(value: &str) -> &str {
    ['"', '\'']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(value)
}

fn read_secret_map(path: &Path) -> Result<BTreeMap<String, String>, String> {
    match read_settings_file(path, "secret file")? {
        Some(body) => parse_secret_map(&body),
        None => Ok(BTreeMap::new()),
    }
}

/// Resolve `name` the way the runtime does: the process environment overrides
/// the env file. An empty value counts as unset.
fn env_or_file_value(secrets: &BTreeMap<String, String>, name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .or_else(|| secrets.get(name).cloned())
        .filter(|value| !value.is_empty())
}

fn render_secrets(values: &BTreeMap<String, String>) -> String {
    let mut rendered =
        String::from("# Managed by Cortana Desktop. Values are never returned to the webview.\n");
    for (name, value) in values {
        rendered.push_str(name);
        rendered.push('=');
        // Quote a value that would not read back as itself.
        let quote = if unquote_secret(value.trim()) == value {
            ""
        } else {
            "\""
        };
        rendered.push_str(quote);
        rendered.push_str(value);
        rendered.push_str(quote);
        rendered.push('\n');
    }
    rendered
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    reject_symlink(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("create settings directory: {error}"))?;
    set_directory_owner_only(parent)?;
    replace_file_atomically(path, bytes, "settings")?;
    set_owner_only(path)
}

/// A temporary file name in `parent` no other writer in this or another
/// process uses at the same time.
pub(crate) fn unique_temporary(parent: &Path, label: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    parent.join(format!(
        ".cortana-{label}-{}-{nonce}-{sequence}.tmp",
        std::process::id()
    ))
}

/// Replace `path` with `bytes` (mode 0600 on Unix) so readers see either the
/// old or the new content: write and sync a unique temporary file beside it,
/// rename it over `path`, then sync the directory so the rename itself is
/// durable. The temporary file is removed on any failure.
pub(crate) fn replace_file_atomically(path: &Path, bytes: &[u8], what: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    let temp = unique_temporary(parent, what);
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temp)
        .map_err(|error| format!("create temporary {what}: {error}"))?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("write {what}: {error}"))
        .and_then(|()| {
            drop(file);
            fs::rename(&temp, path).map_err(|error| format!("replace {what}: {error}"))
        });
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    sync_directory(parent);
    Ok(())
}

/// Best-effort fsync of a directory so a rename in it survives a crash.
fn sync_directory(directory: &Path) {
    #[cfg(unix)]
    if let Ok(directory) = fs::File::open(directory) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = directory;
}

fn validate_portable_path(path: &Path, must_exist: bool) -> Result<(), String> {
    if !path.is_absolute()
        || path.parent().is_none()
        || path.parent().is_none_or(|parent| parent.parent().is_none())
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err("portable settings require an absolute non-root path".into());
    }
    if path.extension().and_then(|value| value.to_str()) != Some("json") {
        return Err("portable settings must use a .json file".into());
    }
    reject_symlink(path)?;
    if must_exist && !path.exists() {
        return Err("portable settings file does not exist".into());
    }
    Ok(())
}

fn write_portable_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "portable settings path has no parent".to_string())?;
    if !parent.is_dir() {
        return Err("portable settings parent directory does not exist".into());
    }
    if path.exists() {
        let backup = path.with_extension("json.backup");
        reject_symlink(&backup)?;
        fs::copy(path, &backup).map_err(|error| format!("back up portable settings: {error}"))?;
        set_owner_only(&backup)?;
    }
    replace_file_atomically(path, bytes, "portable-settings")
}

/// The change itself is already in place, so a missing audit entry is noted in
/// the log and never reported as a failed change.
pub(crate) fn note_missing_audit(recorded: Result<(), String>) {
    if let Err(error) = recorded {
        eprintln!("a settings change was made but not added to the audit log: {error}");
    }
}

fn append_portable_audit(
    config_path: &Path,
    event: &str,
    external_source_count: usize,
) -> Result<(), String> {
    let value = serde_json::json!({
        "at_unix_seconds": SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_secs(),
        "event": event,
        "format_version": PORTABLE_SETTINGS_VERSION,
        "external_source_count": external_source_count,
        "secret_values_recorded": false,
    });
    append_audit_event(config_path, &value)
}

fn append_audit(config_path: &Path, update: &SettingsUpdate) -> Result<(), String> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_secs();
    let secret_names = update
        .secrets
        .iter()
        .map(|secret| secret.name.as_str())
        .collect::<Vec<_>>();
    let event = serde_json::json!({
        "at_unix_seconds": at,
        "event": "settings.updated",
        "workspace_ids": update.workspaces.iter().map(|workspace| workspace.id.as_str()).collect::<Vec<_>>(),
        "source_names": update.sources.iter().map(|source| source.name.as_str()).collect::<Vec<_>>(),
        "enabled_source_names": update.sources.iter().filter(|source| source.enabled).map(|source| source.name.as_str()).collect::<Vec<_>>(),
        "auth_principal_names": update.auth_principals.iter().map(|principal| principal.principal.as_str()).collect::<Vec<_>>(),
        "auth_token_environment_names": update.auth_principals.iter().map(|principal| principal.token_env.as_str()).collect::<Vec<_>>(),
        "secret_names": secret_names,
        "secret_values_recorded": false,
    });
    append_audit_event(config_path, &event)
}

pub fn append_audit_event(config_path: &Path, event: &serde_json::Value) -> Result<(), String> {
    let directory = config_path
        .parent()
        .ok_or_else(|| "config path has no parent".to_string())?;
    fs::create_dir_all(directory).map_err(|error| format!("create settings directory: {error}"))?;
    set_directory_owner_only(directory)?;
    let path = directory.join("desktop-audit.jsonl");
    reject_symlink(&path)?;
    let max_events = read_config(config_path)
        .ok()
        .map(|root| usize_value(&root, "auth", "audit_max_events", DEFAULT_AUDIT_MAX_EVENTS))
        .unwrap_or(DEFAULT_AUDIT_MAX_EVENTS)
        .min(MAX_DESKTOP_AUDIT_EVENTS);
    if max_events == 0 {
        return Ok(());
    }
    let counts = DESKTOP_AUDIT_COUNTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut counts = counts
        .lock()
        .map_err(|_| "desktop audit retention lock poisoned".to_string())?;
    // Count the lines already present before appending, so the cached count
    // does not include the new event twice on first use.
    let existing = match counts.get(&path) {
        Some(count) => *count,
        None => count_audit_lines(&path)?,
    };
    let mut options = OpenOptions::new();
    options.create(true).read(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| format!("open desktop audit log: {error}"))?;
    // A crash or a full disk can leave the last line cut off. Start a new line,
    // or this event would be lost with it.
    let separator = if ends_mid_line(&mut file)
        .map_err(|error| format!("inspect desktop audit log: {error}"))?
    {
        "\n"
    } else {
        ""
    };
    writeln!(file, "{separator}{event}")
        .map_err(|error| format!("append desktop audit log: {error}"))?;
    file.sync_data()
        .map_err(|error| format!("sync desktop audit log: {error}"))?;
    drop(file);

    let count = counts.entry(path.clone()).or_insert(existing);
    *count = count.saturating_add(1);
    if *count > max_events {
        // Trim below the cap so the next trim (a full read, rewrite and sync
        // of the log) comes after `max_events / 10` more appends instead of
        // on every append once the log is full.
        let retained = max_events - max_events / 10;
        trim_audit_log(&path, retained)?;
        *count = retained;
    }
    set_owner_only(&path)
}

fn ends_mid_line(file: &mut fs::File) -> std::io::Result<bool> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0_u8];
    file.read_exact(&mut last)?;
    Ok(last != *b"\n")
}

fn count_audit_lines(path: &Path) -> Result<usize, String> {
    let file = match OpenOptions::new().read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(format!("open desktop audit log for retention: {error}")),
    };
    let mut count = 0;
    // Bytes, not text: a cut-off line can end inside a character.
    for line in BufReader::new(file).split(b'\n') {
        let line =
            line.map_err(|error| format!("read desktop audit log for retention: {error}"))?;
        if !line.trim_ascii().is_empty() {
            count += 1;
        }
    }
    Ok(count)
}

fn trim_audit_log(path: &Path, max_events: usize) -> Result<(), String> {
    if max_events == 0 {
        return Ok(());
    }
    reject_symlink(path)?;
    let file = OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|error| format!("open desktop audit log for retention: {error}"))?;
    let mut retained = VecDeque::with_capacity(max_events.min(4096));
    for line in BufReader::new(file).split(b'\n') {
        let line =
            line.map_err(|error| format!("read desktop audit log for retention: {error}"))?;
        if line.trim_ascii().is_empty() {
            continue;
        }
        if retained.len() == max_events {
            retained.pop_front();
        }
        retained.push_back(line);
    }

    let temporary = unique_temporary(
        path.parent()
            .ok_or_else(|| "desktop audit log has no parent directory".to_string())?,
        "audit-trim",
    );
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut created_temporary = false;
    let result = (|| -> Result<(), String> {
        let mut output = options
            .open(&temporary)
            .map_err(|error| format!("create desktop audit retention file: {error}"))?;
        created_temporary = true;
        for line in retained {
            output
                .write_all(&line)
                .and_then(|()| output.write_all(b"\n"))
                .map_err(|error| format!("write desktop audit retention file: {error}"))?;
        }
        output
            .sync_data()
            .map_err(|error| format!("sync desktop audit retention file: {error}"))?;
        set_owner_only(&temporary)?;
        #[cfg(windows)]
        if path.exists() {
            fs::remove_file(path).map_err(|error| format!("replace desktop audit log: {error}"))?;
        }
        fs::rename(&temporary, path)
            .map_err(|error| format!("replace desktop audit log: {error}"))?;
        set_owner_only(path)
    })();
    if result.is_err() && created_temporary && temporary.exists() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn reject_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(format!("refusing to use symlinked file {}", path.display()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("inspect {}: {error}", path.display())),
    }
}

#[cfg(unix)]
fn set_owner_only(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("secure {}: {error}", path.display()))
}

fn set_owner_only_file(_file: &std::fs::File) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        _file
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("secure config lock: {error}"))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn set_directory_owner_only(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("secure {}: {error}", path.display()))
}

#[cfg(not(unix))]
fn set_directory_owner_only(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Whether `url` names the loopback host Cortana treats as local: `localhost`,
/// `127.0.0.1`, or `::1`. Compares the parsed host, because `host_str()`
/// renders an IPv6 literal with brackets (`[::1]`).
pub(crate) fn is_loopback_url(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(address)) => address == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(address)) => address == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    }
}

fn provider_kind(base_url: String) -> String {
    let loopback = url::Url::parse(&base_url)
        .ok()
        .is_some_and(|url| is_loopback_url(&url));
    if loopback {
        "local".into()
    } else {
        "cloud".into()
    }
}

fn validate_provider(name: &str, provider: &str) -> Result<(), String> {
    if matches!(provider, "local" | "cloud") {
        Ok(())
    } else {
        Err(format!("{name} provider must be local or cloud"))
    }
}

fn validate_url(name: &str, value: &str) -> Result<(), String> {
    let url = url::Url::parse(value).map_err(|_| format!("{name} URL is invalid"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{name} URL must use HTTP or HTTPS"));
    }
    let is_loopback = is_loopback_url(&url);
    if url.scheme() == "http" && !is_loopback {
        return Err(format!("{name} cloud URL must use HTTPS"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{name} URL must not include credentials"));
    }
    if url.query().is_some() {
        return Err(format!("{name} URL must not include query parameters"));
    }
    if url.fragment().is_some() {
        return Err(format!("{name} URL must not include a fragment"));
    }
    Ok(())
}

fn validate_provider_url(name: &str, provider: &str, value: &str) -> Result<(), String> {
    let url = url::Url::parse(value).map_err(|_| format!("{name} URL is invalid"))?;
    let is_loopback = is_loopback_url(&url);
    match (provider, is_loopback) {
        ("local", true) | ("cloud", false) => Ok(()),
        ("local", false) => Err(format!("{name} local provider must use a loopback URL")),
        ("cloud", true) => Err(format!("{name} cloud provider must not use a loopback URL")),
        _ => Err(format!("{name} provider must be local or cloud")),
    }
}

fn validate_workspace_id(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 32
        || !value.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_')
        })
        || !value
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_lowercase() || character.is_ascii_digit())
    {
        return Err(
            "workspace ids must be 1-32 lowercase letters, numbers, dashes, or underscores".into(),
        );
    }
    Ok(())
}

fn validate_optional_env(value: &Option<String>) -> Result<(), String> {
    if let Some(value) = value {
        validate_env_name(value)?;
    }
    Ok(())
}

fn validate_env_name(value: &str) -> Result<(), String> {
    // Model activation derives case-sensitive keychain names from lowercase hashes.
    if value
        .strip_prefix(MANAGED_EMBEDDING_ENV_PREFIX)
        .or_else(|| value.strip_prefix(MANAGED_RERANKER_ENV_PREFIX))
        .is_some_and(|suffix| {
            suffix.len() == MANAGED_ENV_SUFFIX_LEN
                && suffix
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    {
        return Ok(());
    }
    if value.is_empty()
        || value.len() > 64
        || !value.chars().all(|character| {
            character == '_' || character.is_ascii_uppercase() || character.is_ascii_digit()
        })
        || !value
            .chars()
            .next()
            .is_some_and(|character| character == '_' || character.is_ascii_uppercase())
    {
        return Err(format!(
            "`{value}` is not a valid environment variable name"
        ));
    }
    Ok(())
}

fn bounded(name: &str, value: usize, minimum: usize, maximum: usize) -> Result<(), String> {
    if (minimum..=maximum).contains(&value) {
        Ok(())
    } else {
        Err(format!("{name} must be between {minimum} and {maximum}"))
    }
}

fn bounded_u64(name: &str, value: u64, minimum: u64, maximum: u64) -> Result<(), String> {
    if (minimum..=maximum).contains(&value) {
        Ok(())
    } else {
        Err(format!("{name} must be between {minimum} and {maximum}"))
    }
}

fn bounded_fraction(name: &str, value: f64) -> Result<(), String> {
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Ok(())
    } else {
        Err(format!("{name} must be a finite number between 0 and 1"))
    }
}

fn bounded_text(name: &str, value: &str, maximum: usize) -> Result<(), String> {
    if value.is_empty() || value.len() > maximum || value.contains('\0') {
        Err(format!("{name} must be between 1 and {maximum} bytes"))
    } else {
        Ok(())
    }
}

fn table<'a>(root: &'a Table, section: &str) -> Option<&'a Table> {
    root.get(section).and_then(Value::as_table)
}

fn nested_table<'a>(root: &'a Table, section: &str, nested: &str) -> Option<&'a Table> {
    table(root, section)?.get(nested).and_then(Value::as_table)
}

fn top_string(root: &Table, key: &str, default: &str) -> String {
    root.get(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

fn string(root: &Table, section: &str, key: &str, default: &str) -> String {
    table(root, section)
        .and_then(|table| table.get(key))
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

fn optional_string(root: &Table, section: &str, key: &str) -> Option<String> {
    table(root, section)
        .and_then(|table| table.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn table_optional_string(table: &Table, key: &str) -> Option<String> {
    table.get(key).and_then(Value::as_str).map(str::to_string)
}

fn table_string_array(table: &Table, key: &str) -> Vec<String> {
    table
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn table_optional_u64(table: &Table, key: &str) -> Option<u64> {
    table
        .get(key)
        .and_then(Value::as_integer)
        .and_then(|value| u64::try_from(value).ok())
}

fn table_optional_usize(table: &Table, key: &str) -> Option<usize> {
    table_optional_u64(table, key).and_then(|value| usize::try_from(value).ok())
}

fn usize_value(root: &Table, section: &str, key: &str, default: usize) -> usize {
    u64_value(root, section, key, default as u64) as usize
}

fn u64_value(root: &Table, section: &str, key: &str, default: u64) -> u64 {
    table(root, section)
        .and_then(|table| table.get(key))
        .and_then(Value::as_integer)
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(default)
}

/// A decimal setting. The runtime keeps these in single precision, so the
/// shortest decimal for that precision is the number the user typed: `0.7`,
/// never `0.699999988079071`.
fn decimal_value(root: &Table, section: &str, key: &str, default: f64) -> f64 {
    table(root, section)
        .and_then(|table| table.get(key))
        // TOML writes a whole number (`1`) as an integer.
        .and_then(|value| {
            value
                .as_float()
                .or_else(|| value.as_integer().map(|value| value as f64))
        })
        .and_then(|value| (value as f32).to_string().parse().ok())
        .unwrap_or(default)
}

fn nested_u64(root: &Table, section: &str, nested: &str, key: &str, default: u64) -> u64 {
    nested_table(root, section, nested)
        .and_then(|table| table.get(key))
        .and_then(Value::as_integer)
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or(default)
}

fn bool_value(root: &Table, section: &str, key: &str, default: bool) -> bool {
    table(root, section)
        .and_then(|table| table.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn mutable_table<'a>(root: &'a mut Table, section: &str) -> &'a mut Table {
    root.entry(section.to_string())
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .expect("settings section must be a table")
}

fn mutable_nested_table<'a>(root: &'a mut Table, section: &str, nested: &str) -> &'a mut Table {
    mutable_table(root, section)
        .entry(nested.to_string())
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .expect("nested settings section must be a table")
}

fn set_string(root: &mut Table, section: &str, key: &str, value: &str) {
    mutable_table(root, section).insert(key.into(), Value::String(value.into()));
}

fn set_optional_string(root: &mut Table, section: &str, key: &str, value: &Option<String>) {
    let table = mutable_table(root, section);
    if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
        table.insert(key.into(), Value::String(value.clone()));
    } else {
        table.remove(key);
    }
}

fn insert_optional_string(table: &mut Table, key: &str, value: &Option<String>) {
    if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
        table.insert(key.into(), Value::String(value.clone()));
    }
}

fn set_table_optional_string(table: &mut Table, key: &str, value: &Option<String>) {
    if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
        table.insert(key.into(), Value::String(value.clone()));
    } else {
        table.remove(key);
    }
}

fn set_table_string_array(table: &mut Table, key: &str, values: &[String]) {
    if values.is_empty() {
        table.remove(key);
    } else {
        table.insert(
            key.into(),
            Value::Array(values.iter().cloned().map(Value::String).collect()),
        );
    }
}

fn set_table_optional_integer(table: &mut Table, key: &str, value: Option<i64>) {
    if let Some(value) = value {
        table.insert(key.into(), Value::Integer(value));
    } else {
        table.remove(key);
    }
}

fn set_integer(root: &mut Table, section: &str, key: &str, value: i64) {
    mutable_table(root, section).insert(key.into(), Value::Integer(value));
}

fn set_float(root: &mut Table, section: &str, key: &str, value: f64) {
    mutable_table(root, section).insert(key.into(), Value::Float(value));
}

fn set_nested_integer(root: &mut Table, section: &str, nested: &str, key: &str, value: i64) {
    mutable_nested_table(root, section, nested).insert(key.into(), Value::Integer(value));
}

fn set_bool(root: &mut Table, section: &str, key: &str, value: bool) {
    mutable_table(root, section).insert(key.into(), Value::Boolean(value));
}

fn title_case(value: &str) -> String {
    let mut characters = value.chars();
    characters
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + characters.as_str())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source_settings(name: &str, kind: &str) -> SourceSettings {
        SourceSettings {
            name: name.into(),
            kind: kind.into(),
            enabled: false,
            project: "work".into(),
            root: None,
            source: None,
            channels: Vec::new(),
            folders: Vec::new(),
            exclude_folders: Vec::new(),
            repositories: Vec::new(),
            servers: Vec::new(),
            teams: Vec::new(),
            team_names: Vec::new(),
            communities: Vec::new(),
            community_names: Vec::new(),
            token_env: None,
            token_path: None,
            oauth_client_path: None,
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
            acl: Vec::new(),
            editable: true,
        }
    }

    fn valid_update(root: &Path) -> SettingsUpdate {
        SettingsUpdate {
            workspaces: vec![WorkspaceSettings {
                id: "work".into(),
                name: "Work".into(),
                account_label: Some("team@example.com".into()),
                color: Some("#E8A83B".into()),
            }],
            sources: Vec::new(),
            auth_principals: vec![AuthPrincipalSettings {
                principal: "work-agent".into(),
                token_env: "CORTANA_WORK_AGENT_TOKEN".into(),
                scopes: vec!["query".into(), "status".into()],
                acl: vec!["work".into()],
            }],
            embedding: EmbeddingSettings {
                provider: "local".into(),
                base_url: "http://127.0.0.1:6999/v1".into(),
                model: "Qwen/Qwen3-Embedding-0.6B".into(),
                api_key_env: None,
                dimension: 1024,
                cache_max_entries: 250_000,
                request_timeout_seconds: 180,
                request_concurrency: 4,
                startup_timeout_seconds: 300,
                memory_limit_mb: 4096,
            },
            query: QuerySettings {
                synthesis_enabled: false,
                provider: "local".into(),
                base_url: "http://127.0.0.1:8080/v1".into(),
                model: "local".into(),
                api_key_env: Some("CORTANA_QUERY_API_KEY".into()),
                max_planned_queries: 4,
                retrieval_limit: 20,
                result_limit: 8,
                context_tokens: 8000,
                output_tokens: 1200,
                request_timeout_seconds: 30,
                answer_timeout_seconds: 65,
                request_concurrency: 4,
                cache_max_entries: 10_000,
                cache_ttl_seconds: 3600,
            },
            memory: MemorySettings::default(),
            ingestion: IngestionSettings {
                max_documents_per_source: 2000,
                max_bytes_per_source: 128 * 1024 * 1024,
                max_duration_seconds: 1800,
                document_batch_size: 64,
                request_concurrency: 2,
                sync_freshness_hours: 48,
            },
            runtime: RuntimeSettings {
                data_dir: root.join("data").display().to_string(),
                connector_timeout_seconds: 3600,
                audit_max_events: 10_000,
            },
            secrets: vec![
                SecretUpdate {
                    name: "CORTANA_QUERY_API_KEY".into(),
                    value: Some("not-returned".into()),
                    clear: false,
                },
                SecretUpdate {
                    name: "CORTANA_WORK_AGENT_TOKEN".into(),
                    value: Some("private-bearer".into()),
                    clear: false,
                },
            ],
            revision: None,
        }
    }

    #[test]
    fn connector_command_configuration_is_atomic_audited_and_keeps_setup_visible() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let first = if cfg!(windows) {
            PathBuf::from(
                r"C:\Users\example\.local\share\cortana\venv\Scripts\cortana-connectors.exe",
            )
        } else {
            PathBuf::from("/Users/example/.local/share/cortana/venv/bin/cortana-connectors")
        };
        let second = if cfg!(windows) {
            PathBuf::from(r"C:\opt\cortana\share\cortana\venv\Scripts\cortana-connectors.exe")
        } else {
            PathBuf::from("/opt/cortana/share/cortana/venv/bin/cortana-connectors")
        };

        assert!(configure_connector_command_at(&config_path, &PathBuf::from("relative")).is_err());
        assert!(
            configure_connector_command_at(&config_path, Path::new("/tmp/not-a-connector"))
                .is_err()
        );
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            "[runtime]\ndata_dir = \"/tmp/cortana-data\"\n",
        )
        .expect("initial config");
        configure_connector_command_at(&config_path, &first).expect("first connector command");
        let state = SettingsStore {
            config_path: config_path.clone(),
        }
        .load()
        .expect("settings state");
        assert!(state.needs_setup);
        let first_body = fs::read_to_string(&config_path).expect("config body");
        assert!(first_body.contains(&first.display().to_string()));
        configure_connector_command_at(&config_path, &second).expect("second connector command");
        let backup = config_path.with_extension("toml.backup");
        assert!(
            fs::read_to_string(backup)
                .expect("config backup")
                .contains("data_dir")
        );
        assert!(
            fs::read_to_string(&config_path)
                .expect("preserved config")
                .contains(&first.display().to_string())
        );
        let audit = desktop_audit_events_at(&config_path, 10).expect("desktop audit");
        assert_eq!(audit.len(), 2);
        assert!(
            audit
                .iter()
                .all(|event| event["secret_values_recorded"] == false)
        );
    }

    #[test]
    fn connector_command_configured_tracks_prior_explicit_install() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        // No config file yet: true first run, never configured.
        assert!(!connector_command_configured_at(&config_path));
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        // Fresh config without a connectors section: still first run.
        fs::write(
            &config_path,
            "[runtime]\ndata_dir = \"/tmp/cortana-data\"\n",
        )
        .expect("initial config");
        assert!(!connector_command_configured_at(&config_path));
        // An explicit install records the command; upgrades may reconcile.
        let command = if cfg!(windows) {
            r"C:\Users\example\.local\share\cortana\venv\Scripts\cortana-connectors.exe"
        } else {
            "/Users/example/.local/share/cortana/venv/bin/cortana-connectors"
        };
        fs::write(
            &config_path,
            format!(
                "[connectors]\ncommand = [{}]\n",
                Value::String(command.into())
            ),
        )
        .expect("configured command");
        assert!(connector_command_configured_at(&config_path));
        // Malformed or mistyped entries fail closed: no silent install.
        fs::write(&config_path, "[connectors]\ncommand = \"not-an-array\"\n")
            .expect("mistyped command");
        assert!(!connector_command_configured_at(&config_path));
        fs::write(&config_path, "not toml = [unclosed").expect("unparsable config");
        assert!(!connector_command_configured_at(&config_path));
    }

    #[test]
    fn config_lock_serializes_desktop_writers() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let first = lock_config_file(&config_path).expect("first config lock");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let second_path = config_path.clone();
        let worker = std::thread::spawn(move || {
            started_tx.send(()).expect("signal lock attempt");
            let second = lock_config_file(&second_path).expect("second config lock");
            acquired_tx.send(()).expect("signal lock acquisition");
            drop(second);
        });

        started_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("second writer started");
        assert!(
            acquired_rx
                .recv_timeout(std::time::Duration::from_millis(100))
                .is_err()
        );
        drop(first);
        acquired_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("second writer acquired lock after release");
        worker.join().expect("lock worker");
        assert_eq!(
            config_lock_path(&config_path),
            temp.path().join("config/.config.toml.lock")
        );
    }

    #[test]
    fn desktop_audit_retention_keeps_newest_events_and_private_permissions() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(&config_path, "[auth]\naudit_max_events = 3\n").expect("audit config");

        for id in 0..5 {
            append_audit_event(
                &config_path,
                &serde_json::json!({
                    "id": id,
                    "event": "test",
                    "secret_values_recorded": false,
                }),
            )
            .expect("append audit event");
        }

        let events = desktop_audit_events_at(&config_path, 10).expect("read audit events");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0]["id"], 4);
        assert_eq!(events[1]["id"], 3);
        assert_eq!(events[2]["id"], 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(
                    config_path
                        .parent()
                        .expect("config parent")
                        .join("desktop-audit.jsonl")
                )
                .expect("audit metadata")
                .permissions()
                .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn a_principal_without_a_token_is_refused_because_the_server_would_not_start() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        store
            .save(valid_update(temp.path()))
            .expect("save settings");
        let saved = fs::read_to_string(&store.config_path).expect("config");

        let mut added = valid_update(temp.path());
        added.secrets.clear();
        added.auth_principals.push(AuthPrincipalSettings {
            principal: "agent-1".into(),
            token_env: "CORTANA_AGENT_1_TOKEN".into(),
            scopes: vec!["query".into()],
            acl: vec!["work".into()],
        });
        let error = store.save(added).expect_err("no token for agent-1");
        assert!(error.contains("agent-1 has no bearer token"), "{error}");

        let mut cleared = valid_update(temp.path());
        cleared.secrets = vec![SecretUpdate {
            name: "CORTANA_WORK_AGENT_TOKEN".into(),
            value: None,
            clear: true,
        }];
        let error = store.save(cleared).expect_err("token cleared, agent kept");
        assert!(error.contains("work-agent has no bearer token"), "{error}");
        assert_eq!(
            fs::read_to_string(&store.config_path).expect("config"),
            saved
        );

        // One that was already saved without a stored token may come from the server's environment.
        fs::remove_file(temp.path().join("config/secrets.env")).expect("drop the stored tokens");
        let mut unchanged = valid_update(temp.path());
        unchanged.secrets.clear();
        store.save(unchanged).expect("other settings still save");
    }

    #[test]
    fn saves_owner_only_settings_and_never_returns_secret_values() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        let state = store
            .save(valid_update(temp.path()))
            .expect("save settings");
        assert_eq!(state.workspaces[0].id, "work");
        assert_eq!(state.auth_principals[0].principal, "work-agent");
        let secret_names = state
            .secrets
            .iter()
            .map(|secret| secret.name.as_str())
            .collect::<Vec<_>>();
        assert!(secret_names.contains(&"CORTANA_QUERY_API_KEY"));
        assert!(secret_names.contains(&"CORTANA_WORK_AGENT_TOKEN"));
        assert!(!format!("{state:?}").contains("not-returned"));
        assert!(!format!("{state:?}").contains("private-bearer"));
        let secret_body =
            fs::read_to_string(temp.path().join("config/secrets.env")).expect("secret file");
        assert!(secret_body.contains("CORTANA_QUERY_API_KEY=not-returned"));
        assert!(secret_body.contains("CORTANA_WORK_AGENT_TOKEN=private-bearer"));
        assert_eq!(
            desktop_bearer_at(&store.config_path, "query").expect("query bearer"),
            Some("private-bearer".into())
        );
        assert!(desktop_bearer_at(&store.config_path, "admin").is_err());
        let audit = desktop_audit_events_at(&store.config_path, 10).expect("desktop audit");
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["event"], "settings.updated");
        assert_eq!(audit[0]["secret_values_recorded"], false);

        let mut removal = valid_update(temp.path());
        removal.auth_principals.clear();
        removal.secrets.clear();
        store.save(removal).expect("remove auth principal");
        let secret_body =
            fs::read_to_string(temp.path().join("config/secrets.env")).expect("secret file");
        assert!(!secret_body.contains("CORTANA_WORK_AGENT_TOKEN"));
        assert!(secret_body.contains("CORTANA_QUERY_API_KEY=not-returned"));
        assert!(temp.path().join("config/desktop-audit.jsonl").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&store.config_path)
                    .expect("config metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn a_save_whose_settings_cannot_be_written_keeps_the_secrets_they_use() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        store.save(valid_update(temp.path())).expect("first save");
        let secret_path = temp.path().join("config/secrets.env");
        let secrets = fs::read_to_string(&secret_path).expect("secret file");
        let settings = fs::read_to_string(&store.config_path).expect("settings");
        // The settings backup cannot be written, as on a full disk.
        let backup = store.config_path.with_extension("toml.backup");
        fs::create_dir(&backup).expect("blocked backup");

        let mut removal = valid_update(temp.path());
        removal.auth_principals.clear();
        removal.secrets = vec![SecretUpdate {
            name: "CORTANA_QUERY_API_KEY".into(),
            value: Some("replacement".into()),
            clear: false,
        }];
        assert!(store.save(removal.clone()).is_err());
        assert_eq!(
            fs::read_to_string(&store.config_path).expect("settings"),
            settings
        );
        assert_eq!(
            fs::read_to_string(&secret_path).expect("secret file"),
            secrets
        );

        // Without new secret values, removing a principal takes another path.
        removal.secrets.clear();
        assert!(store.save(removal.clone()).is_err());
        assert_eq!(
            fs::read_to_string(&secret_path).expect("secret file"),
            secrets
        );

        fs::remove_dir(&backup).expect("free backup");
        store.save(removal).expect("save once the disk has room");
        let secrets = fs::read_to_string(&secret_path).expect("secret file");
        assert!(!secrets.contains("CORTANA_WORK_AGENT_TOKEN"));
    }

    #[test]
    fn an_audit_line_cut_off_by_a_crash_does_not_take_the_next_events_with_it() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config.toml");
        let log = temp.path().join("desktop-audit.jsonl");
        // The write stopped inside a two-byte character.
        let torn = "{\"id\":0,\"event\":\"test\",\"name\":\"caf\u{e9}";
        fs::write(&log, &torn.as_bytes()[..torn.len() - 1]).expect("torn audit log");

        for id in 1..=2 {
            append_audit_event(
                &config_path,
                &serde_json::json!({ "id": id, "event": "test", "secret_values_recorded": false }),
            )
            .expect("append after the crash");
        }

        let events = desktop_audit_events_at(&config_path, 10).expect("read audit events");
        let ids = events.iter().map(|event| &event["id"]).collect::<Vec<_>>();
        assert_eq!(ids, [2, 1]);
    }

    #[test]
    fn settings_save_keeps_internal_owner_and_explicitly_disabled_principals() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        store
            .save(valid_update(temp.path()))
            .expect("initial settings");
        let mut root = read_config(&store.config_path).expect("initial config");
        let auth = root
            .get_mut("auth")
            .and_then(Value::as_table_mut)
            .expect("auth section");
        auth.insert("owner_token_native".into(), Value::Boolean(true));
        auth.insert("owner_token_managed".into(), Value::Boolean(true));
        auth.insert(
            "owner_keychain_id".into(),
            Value::String("11111111-1111-4111-8111-111111111111".into()),
        );
        auth.insert(
            "disabled_principals".into(),
            Value::Array(vec![Value::String("disabled-agent".into())]),
        );
        let mut owner = Table::new();
        owner.insert("principal".into(), Value::String(OWNER_PRINCIPAL.into()));
        owner.insert("token_env".into(), Value::String(OWNER_TOKEN_ENV.into()));
        owner.insert(
            "scopes".into(),
            Value::Array(vec![Value::String("admin".into())]),
        );
        owner.insert("acl".into(), Value::Array(Vec::new()));
        let mut disabled = Table::new();
        disabled.insert("principal".into(), Value::String("disabled-agent".into()));
        disabled.insert(
            "token_env".into(),
            Value::String("CORTANA_DISABLED_TOKEN".into()),
        );
        disabled.insert(
            "scopes".into(),
            Value::Array(vec![Value::String("query".into())]),
        );
        disabled.insert("acl".into(), Value::Array(Vec::new()));
        let tokens = auth
            .get_mut("tokens")
            .and_then(Value::as_array_mut)
            .expect("auth tokens");
        tokens.push(Value::Table(owner));
        tokens.push(Value::Table(disabled));
        atomic_write(
            &store.config_path,
            toml::to_string_pretty(&root)
                .expect("serialize test config")
                .as_bytes(),
        )
        .expect("write test config");
        let secrets_path = temp.path().join("config/secrets.env");
        let mut secrets = read_secret_map(&secrets_path).expect("initial secrets");
        secrets.insert(
            "CORTANA_DISABLED_TOKEN".into(),
            "disabled-test-secret".into(),
        );
        atomic_write(&secrets_path, render_secrets(&secrets).as_bytes())
            .expect("write test secrets");

        let mut removal = valid_update(temp.path());
        removal.auth_principals.clear();
        removal.secrets.clear();
        let saved = store.save(removal).expect("remove editable agent");
        assert!(
            saved
                .auth_principals
                .iter()
                .all(|principal| principal.principal != OWNER_PRINCIPAL)
        );
        assert!(
            saved
                .auth_principals
                .iter()
                .any(|principal| principal.principal == "disabled-agent")
        );

        let root = read_config(&store.config_path).expect("saved config");
        let auth = table(&root, "auth").expect("saved auth");
        assert_eq!(
            auth.get("owner_token_native").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            auth.get("owner_keychain_id").and_then(Value::as_str),
            Some("11111111-1111-4111-8111-111111111111")
        );
        assert_eq!(
            auth.get("disabled_principals")
                .and_then(Value::as_array)
                .and_then(|principals| principals.first())
                .and_then(Value::as_str),
            Some("disabled-agent")
        );
        let principals = configured_auth_principals(&root)
            .into_iter()
            .map(|principal| principal.principal)
            .collect::<BTreeSet<_>>();
        assert!(principals.contains(OWNER_PRINCIPAL));
        assert!(principals.contains("disabled-agent"));
        assert!(!principals.contains("work-agent"));
        let secrets = fs::read_to_string(secrets_path).expect("saved secrets");
        assert!(secrets.contains("CORTANA_DISABLED_TOKEN=disabled-test-secret"));
        assert!(!secrets.contains("CORTANA_WORK_AGENT_TOKEN="));
    }

    #[test]
    fn source_removal_preserves_a_credential_still_used_by_the_model_reranker() {
        let temp = tempfile::tempdir().unwrap();
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        let mut initial = valid_update(temp.path());
        let mut source = source_settings("shared-slack", "slack");
        source.token_env = Some("CORTANA_SHARED_RERANKER_TOKEN".into());
        initial.sources.push(source);
        let value = "s".repeat(48);
        initial.secrets.push(SecretUpdate {
            name: "CORTANA_SHARED_RERANKER_TOKEN".into(),
            value: Some(value.clone()),
            clear: false,
        });
        store.save(initial).unwrap();
        let mut root = read_config(&store.config_path).unwrap();
        let profile: Table = toml::from_str(
            r#"endpoint = "http://127.0.0.1:8081/v1/rerank"
model = "synthetic/reranker"
revision = "1111111111111111111111111111111111111111"
api_key_env = "CORTANA_SHARED_RERANKER_TOKEN"
"#,
        )
        .unwrap();
        root.get_mut("query")
            .unwrap()
            .as_table_mut()
            .unwrap()
            .insert("local_reranker".into(), Value::Table(profile));
        fs::write(&store.config_path, toml::to_string(&root).unwrap()).unwrap();
        let saved = store.save(valid_update(temp.path())).unwrap();
        assert!(
            fs::read_to_string(temp.path().join("config/secrets.env"))
                .unwrap()
                .contains(&value)
        );
        assert!(
            saved
                .secrets
                .iter()
                .any(|secret| secret.name == "CORTANA_SHARED_RERANKER_TOKEN" && secret.configured)
        );
        assert!(!serde_json::to_string(&saved).unwrap().contains(&value));
        assert!(
            nested_table(
                &read_config(&store.config_path).unwrap(),
                "query",
                "local_reranker"
            )
            .is_some()
        );
    }

    #[test]
    fn retires_secret_file_values_when_references_are_removed() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        let mut initial = valid_update(temp.path());
        let mut slack = source_settings("team-slack", "slack");
        slack.token_env = Some("CORTANA_SLACK_TOKEN".into());
        initial.sources.push(slack);
        initial.secrets.push(SecretUpdate {
            name: "CORTANA_SLACK_TOKEN".into(),
            value: Some("slack-secret".into()),
            clear: false,
        });
        store.save(initial).expect("save source secret");
        let secret_path = temp.path().join("config/secrets.env");
        assert!(
            fs::read_to_string(&secret_path)
                .expect("secret file")
                .contains("CORTANA_SLACK_TOKEN=slack-secret")
        );

        store
            .save(valid_update(temp.path()))
            .expect("remove source");
        let secret_body = fs::read_to_string(&secret_path).expect("secret file after removal");
        assert!(!secret_body.contains("CORTANA_SLACK_TOKEN"));
        assert!(secret_body.contains("CORTANA_QUERY_API_KEY=not-returned"));
    }

    #[test]
    fn rejects_unbounded_workspaces_insecure_urls_and_secret_newlines() {
        let temp = tempfile::tempdir().expect("temp directory");

        let mut cache_disabled = valid_update(temp.path());
        cache_disabled.embedding.cache_max_entries = 0;
        cache_disabled.query.cache_max_entries = 0;
        cache_disabled.query.cache_ttl_seconds = 0;
        validate_update(&mut cache_disabled).expect("zero cache values are valid opt-outs");

        let mut update = valid_update(temp.path());
        for index in 1..25 {
            update.workspaces.push(WorkspaceSettings {
                id: format!("workspace-{index:02}"),
                name: format!("Workspace {index:02}"),
                account_label: None,
                color: None,
            });
        }
        validate_update(&mut update).expect("twenty-five workspaces are supported");
        for index in 25..129 {
            update.workspaces.push(WorkspaceSettings {
                id: format!("workspace-{index:03}"),
                name: format!("Workspace {index:03}"),
                account_label: None,
                color: None,
            });
        }
        assert!(validate_update(&mut update).is_err());

        let mut update = valid_update(temp.path());
        update.embedding.base_url = "http://example.com/v1".into();
        assert!(validate_update(&mut update).is_err());

        let mut update = valid_update(temp.path());
        update.embedding.base_url = "https://user:password@example.com/v1".into();
        assert!(validate_update(&mut update).is_err());

        let mut update = valid_update(temp.path());
        update.query.base_url = "https://api.example.com/v1?api_key=secret".into();
        assert!(validate_update(&mut update).is_err());

        let mut update = valid_update(temp.path());
        update.query.base_url = "https://api.example.com/v1#fragment".into();
        assert!(validate_update(&mut update).is_err());

        let mut update = valid_update(temp.path());
        update.secrets[0].value = Some("secret\nINJECTED=yes".into());
        assert!(validate_update(&mut update).is_err());

        let mut update = valid_update(temp.path());
        update.secrets.push(SecretUpdate {
            name: "CORTANA_UNUSED_TOKEN".into(),
            value: Some("must-not-be-written".into()),
            clear: false,
        });
        assert!(validate_update(&mut update).is_err());

        let mut update = valid_update(temp.path());
        update.runtime.data_dir = "/Users".into();
        assert!(validate_update(&mut update).is_err());

        let mut update = valid_update(temp.path());
        update.auth_principals[0].scopes = vec!["root".into()];
        assert!(validate_update(&mut update).is_err());
    }

    #[test]
    fn refuses_to_mutate_externally_managed_secrets_or_malformed_sections() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            format!(
                "[runtime]\nenv_file = {}\n",
                Value::String(
                    temp.path()
                        .join("external.env")
                        .to_str()
                        .expect("UTF-8 fixture path")
                        .into()
                )
            ),
        )
        .expect("external secret config");
        let store = SettingsStore {
            config_path: config_path.clone(),
        };
        let error = store
            .save(valid_update(temp.path()))
            .expect_err("external secrets must not be mutated");
        assert!(error.contains("externally managed"));
        assert!(!temp.path().join("external.env").exists());

        fs::write(&config_path, "embedding = \"invalid\"\n").expect("malformed section");
        let error = store
            .save(valid_update(temp.path()))
            .expect_err("malformed sections must not panic");
        assert!(error.contains("must be a TOML table"));
    }

    #[test]
    fn secure_storage_backend_is_opt_in_and_scoped_to_the_desktop_marker() {
        let mut root = Table::new();
        assert_eq!(secret_storage_backend(&root), "file");
        set_secret_storage_backend(&mut root, "native").expect("valid section");
        assert_eq!(secret_storage_backend(&root), "native");
        let _ = set_secret_storage_backend(&mut root, "unexpected");
        assert_eq!(secret_storage_backend(&root), "file");
    }

    #[test]
    fn defaults_match_the_core_runtime_and_preserve_source_scopes() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        let state = store.load().expect("default settings");
        assert_eq!(state.query.base_url, "http://127.0.0.1:8008/v1");
        assert_eq!(state.query.model, "auto-efficient");
        assert_eq!(state.query.retrieval_limit, 10);
        assert_eq!(state.query.result_limit, 20);
        assert_eq!(state.ingestion.max_duration_seconds, 900);
        assert_eq!(state.ingestion.document_batch_size, 16);
        assert_eq!(state.ingestion.request_concurrency, 1);
        assert_eq!(state.ingestion.sync_freshness_hours, 48);
        assert_eq!(state.runtime.connector_timeout_seconds, 21_600);
        assert_eq!(state.memory.max_active, 100_000);
        assert_eq!(state.memory.default_confidence, 0.7);
        assert_eq!(state.memory.default_importance, 0.5);

        fs::create_dir_all(store.config_path.parent().expect("config parent"))
            .expect("config directory");
        fs::write(
            &store.config_path,
            "[[sources]]\nname = \"mail\"\nkind = \"gmail\"\nenabled = false\nproject = \"personal\"\n",
        )
        .expect("source config");
        let mut update = valid_update(temp.path());
        update.sources = store.load().expect("configured source").sources;
        let error = store
            .save(update.clone())
            .expect_err("source scope cannot be orphaned");
        assert!(error.contains("personal"));
        update.workspaces[0].id = "personal".into();
        store.save(update).expect("matching source scope");
    }

    #[test]
    fn configured_workspaces_prefer_work_personal_special_before_other_projects() {
        let config: Table = toml::from_str(
            r##"
            [[sources]]
            name = "chat-ops"
            kind = "slack"
            enabled = true
            project = "community"

            [[sources]]
            name = "notes"
            kind = "apple-notes"
            enabled = false
            project = "special"

            [[sources]]
            name = "archive"
            kind = "filesystem"
            enabled = true
            project = "work"

            [[sources]]
            name = "journal"
            kind = "filesystem"
            enabled = true
            project = "agents"

            [[sources]]
            name = "personal-box"
            kind = "filesystem"
            enabled = true
            project = "personal"
            "##,
        )
        .expect("config with implicit workspaces");

        let workspaces = configured_workspaces(&config);
        let ids: Vec<_> = workspaces
            .iter()
            .map(|workspace| workspace.id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["work", "personal", "special", "agents", "community"]
        );
        assert_eq!(workspaces[2].name, "Special");
        assert_eq!(workspaces[3].name, "Agents");
    }

    #[test]
    fn configured_workspaces_preserve_twenty_five_explicit_scopes() {
        let mut config = Table::new();
        config.insert(
            "workspaces".into(),
            Value::Array(
                (0..25)
                    .map(|index| {
                        workspace_value(&WorkspaceSettings {
                            id: format!("workspace-{index:02}"),
                            name: format!("Workspace {index:02}"),
                            account_label: None,
                            color: None,
                        })
                    })
                    .collect(),
            ),
        );

        let workspaces = configured_workspaces(&config);
        assert_eq!(workspaces.len(), 25);
        assert_eq!(workspaces[0].id, "workspace-00");
        assert_eq!(workspaces[24].id, "workspace-24");
    }

    #[test]
    fn settings_save_promotes_legacy_source_scopes_without_orphaning_sources() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            r##"
            [[sources]]
            name = "work-notes"
            kind = "filesystem"
            enabled = false
            project = "work"

            [[sources]]
            name = "personal-notes"
            kind = "filesystem"
            enabled = false
            project = "personal"

            [[sources]]
            name = "special-notes"
            kind = "filesystem"
            enabled = false
            project = "special"

            [[sources]]
            name = "community-discord"
            kind = "discord"
            enabled = false
            project = "community"

            [[sources]]
            name = "agent-buzz"
            kind = "buzz"
            enabled = false
            project = "agents"
            "##,
        )
        .expect("legacy source configuration");
        let store = SettingsStore {
            config_path: config_path.clone(),
        };
        let current = store.load().expect("load legacy source configuration");
        assert_eq!(
            current
                .workspaces
                .iter()
                .map(|workspace| workspace.id.as_str())
                .collect::<Vec<_>>(),
            vec!["work", "personal", "special", "agents", "community"]
        );

        let mut update = valid_update(temp.path());
        update.workspaces = current.workspaces;
        update.sources = current.sources;
        store
            .save(update)
            .expect("saving visible settings must retain hidden source scopes");

        let saved = fs::read_to_string(&config_path).expect("saved configuration");
        assert!(saved.contains("id = \"community\""));
        assert!(saved.contains("id = \"agents\""));
        assert_eq!(
            store
                .load()
                .expect("reload saved configuration")
                .sources
                .len(),
            5
        );
    }

    #[test]
    fn configured_workspaces_preserve_explicit_workspace_definition() {
        let config: Table = toml::from_str(
            r##"
            [[workspaces]]
            id = "zeta"
            name = "Zeta"

            [[workspaces]]
            id = "alpha"
            name = "Alpha"

            [[sources]]
            name = "chat-ops"
            kind = "slack"
            enabled = true
            project = "work"
            "##,
        )
        .expect("config with explicit workspaces");

        let workspaces = configured_workspaces(&config);
        let ids: Vec<_> = workspaces
            .iter()
            .map(|workspace| workspace.id.as_str())
            .collect();
        assert_eq!(ids, vec!["zeta", "alpha"]);
    }

    #[test]
    fn source_settings_preserve_external_commands_and_validate_credentials() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        fs::create_dir_all(store.config_path.parent().expect("config parent"))
            .expect("config directory");
        fs::write(
            &store.config_path,
            "[[sources]]\nname = \"custom\"\nkind = \"external\"\nenabled = false\nproject = \"work\"\ncommand = [\"/fixed/connector\", \"--jsonl\"]\n",
        )
        .expect("external source");
        let mut update = valid_update(temp.path());
        update.sources = store.load().expect("load source").sources;
        assert!(!update.sources[0].editable);
        store.save(update).expect("retain external source");
        let rendered = fs::read_to_string(&store.config_path).expect("saved config");
        assert!(rendered.contains("/fixed/connector"));

        let mut update = valid_update(temp.path());
        update.sources.push(SourceSettings {
            name: "team-slack".into(),
            kind: "slack".into(),
            enabled: true,
            project: "work".into(),
            root: None,
            source: None,
            channels: vec!["C012345".into()],
            folders: Vec::new(),
            exclude_folders: Vec::new(),
            repositories: Vec::new(),
            servers: Vec::new(),
            teams: Vec::new(),
            team_names: Vec::new(),
            communities: Vec::new(),
            community_names: Vec::new(),
            token_env: None,
            token_path: None,
            oauth_client_path: None,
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
            acl: vec!["work".into()],
            editable: true,
        });
        let error = validate_update(&mut update).expect_err("enabled Slack needs credentials");
        assert!(error.contains("token environment"));
    }

    #[test]
    fn website_and_drive_permission_fields_round_trip_through_the_config() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        fs::create_dir_all(store.config_path.parent().expect("config parent"))
            .expect("config directory");
        fs::write(
            &store.config_path,
            "[[sources]]\nname = \"docs\"\nkind = \"website\"\nenabled = true\nproject = \"work\"\nurls = [\"https://docs.example.test/sitemap.xml\", \"https://docs.example.test/start/\"]\nallowed_domains = [\".example.test\"]\n\n[[sources]]\nname = \"drive\"\nkind = \"google-drive\"\nenabled = true\nproject = \"work\"\ntoken_env = \"GOOGLE_DRIVE_TOKEN\"\npermission_acl = true\n",
        )
        .expect("sources");
        let loaded = store.load().expect("load sources").sources;
        let website = loaded
            .iter()
            .find(|source| source.name == "docs")
            .expect("website");
        assert_eq!(
            website.urls,
            [
                "https://docs.example.test/sitemap.xml",
                "https://docs.example.test/start/"
            ]
        );
        assert_eq!(website.allowed_domains, [".example.test"]);
        assert!(!website.permission_acl);
        let drive = loaded
            .iter()
            .find(|source| source.name == "drive")
            .expect("drive");
        assert!(drive.permission_acl);
        assert!(drive.urls.is_empty());

        // Saving what the desktop loaded keeps every field in config.toml.
        let mut update = valid_update(temp.path());
        update.sources = loaded.clone();
        store.save(update).expect("save sources");
        let rendered: Table = fs::read_to_string(&store.config_path)
            .expect("saved config")
            .parse()
            .expect("saved TOML");
        let saved = rendered["sources"].as_array().expect("sources array");
        let saved_website = saved
            .iter()
            .find(|source| source["name"].as_str() == Some("docs"))
            .expect("saved website");
        assert_eq!(
            saved_website["urls"].as_array().map(Vec::len),
            Some(2),
            "urls survive a save"
        );
        assert_eq!(
            saved_website["allowed_domains"][0].as_str(),
            Some(".example.test")
        );
        assert!(saved_website.get("permission_acl").is_none());
        let saved_drive = saved
            .iter()
            .find(|source| source["name"].as_str() == Some("drive"))
            .expect("saved drive");
        assert_eq!(saved_drive["permission_acl"].as_bool(), Some(true));
        assert!(saved_drive.get("urls").is_none());
        let reloaded = store.load().expect("reload").sources;
        for (before, after) in loaded.iter().zip(&reloaded) {
            assert_eq!(before.urls, after.urls);
            assert_eq!(before.allowed_domains, after.allowed_domains);
            assert_eq!(before.permission_acl, after.permission_acl);
        }

        // Edits from the settings UI are written back, and clearing them
        // removes the keys.
        let mut edited = reloaded;
        for source in &mut edited {
            if source.name == "docs" {
                source.urls = vec!["https://docs.example.test/sitemap.xml.gz".into()];
                source.allowed_domains = Vec::new();
            } else {
                source.permission_acl = false;
            }
        }
        let mut update = valid_update(temp.path());
        update.sources = edited;
        store.save(update).expect("save edits");
        let rendered = fs::read_to_string(&store.config_path).expect("edited config");
        assert!(rendered.contains("sitemap.xml.gz"));
        assert!(!rendered.contains("allowed_domains"));
        assert!(!rendered.contains("permission_acl"));
    }

    #[test]
    fn website_fields_follow_the_cortana_config_rules() {
        let temp = tempfile::tempdir().expect("temp directory");
        let check = |source: SourceSettings| {
            let mut update = valid_update(temp.path());
            update.sources.push(source);
            validate_update(&mut update)
        };
        let mut website = source_settings("docs", "website");
        website.enabled = true;
        website.urls = vec![" https://docs.example.test/sitemap.xml ".into()];
        website.allowed_domains = vec![".example.test".into()];
        let mut update = valid_update(temp.path());
        update.sources.push(website.clone());
        validate_update(&mut update).expect("valid website source");
        assert_eq!(
            update.sources[0].urls,
            ["https://docs.example.test/sitemap.xml"],
            "values are trimmed"
        );

        // A disabled draft may have no URLs yet; an enabled one may not.
        let mut draft = website.clone();
        draft.urls = Vec::new();
        draft.enabled = false;
        check(draft.clone()).expect("disabled draft");
        draft.enabled = true;
        assert!(
            check(draft)
                .expect_err("enabled website needs URLs")
                .contains("requires at least one sitemap or page URL")
        );

        for url in [
            "file:///etc/hosts",
            "https://user:secret@docs.example.test/",
            "docs.example.test/sitemap.xml",
        ] {
            let mut source = website.clone();
            source.urls = vec![url.into()];
            assert!(
                check(source)
                    .expect_err("invalid URL")
                    .contains("invalid website URL"),
                "{url}"
            );
        }
        for domain in ["bad domain", ".", "exa_mple.test"] {
            let mut source = website.clone();
            source.allowed_domains = vec![domain.into()];
            assert!(
                check(source)
                    .expect_err("invalid domain")
                    .contains("invalid allowed domain"),
                "{domain}"
            );
        }
        let mut duplicated = website.clone();
        duplicated.urls = vec![
            "https://docs.example.test/".into(),
            "https://docs.example.test/".into(),
        ];
        assert!(
            check(duplicated)
                .expect_err("duplicate URLs")
                .contains("duplicate values")
        );
        let mut crowded = website.clone();
        crowded.urls = (0..65)
            .map(|index| format!("https://docs.example.test/{index}"))
            .collect();
        assert!(
            check(crowded)
                .expect_err("too many URLs")
                .contains("too many values")
        );

        // The crawl fields belong to website sources only.
        let mut filesystem = source_settings("notes", "filesystem");
        filesystem.urls = vec!["https://docs.example.test/".into()];
        assert!(
            check(filesystem)
                .expect_err("urls on another kind")
                .contains("only for website sources")
        );
    }

    #[test]
    fn discord_settings_use_desktop_rpc_paths_instead_of_token_environment() {
        let temp = tempfile::tempdir().expect("temp directory");
        let token_path = temp.path().join("discord-rpc-token.json");
        let client_path = temp.path().join("discord-rpc-client.json");
        let mut update = valid_update(temp.path());
        update.sources.push(SourceSettings {
            name: "community-discord".into(),
            kind: "discord".into(),
            enabled: true,
            project: "work".into(),
            root: None,
            source: None,
            channels: vec!["123456789012345678".into()],
            folders: Vec::new(),
            exclude_folders: Vec::new(),
            repositories: Vec::new(),
            servers: vec!["987654321098765432".into()],
            teams: Vec::new(),
            team_names: Vec::new(),
            communities: Vec::new(),
            community_names: Vec::new(),
            token_env: None,
            token_path: Some(token_path.display().to_string()),
            oauth_client_path: Some(client_path.display().to_string()),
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
            acl: vec!["work".into()],
            editable: true,
        });
        validate_update(&mut update).expect("Desktop RPC Discord source is valid");

        update.sources[0].token_env = Some("DISCORD_TOKEN_ENV_SHOULD_FAIL".into());
        let error = validate_update(&mut update).expect_err("Discord token env must be rejected");
        assert!(error.contains("token environment names are not supported"));
    }

    #[test]
    fn slack_team_assignment_is_bounded_to_one_aligned_team_per_source() {
        let temp = tempfile::tempdir().expect("temp directory");
        let mut update = valid_update(temp.path());
        let mut source = source_settings("team-slack", "slack");
        source.enabled = true;
        source.token_env = Some("SLACK_BOT_TOKEN".into());
        source.channels = vec!["C012345".into()];
        update.sources.push(source.clone());

        // A Slack user token is scoped to exactly one workspace, so the
        // config contract allows at most one team and keeps the display name
        // index-aligned.
        source.teams = vec!["T0123456789".into()];
        source.team_names = vec!["Acme Engineering".into()];
        update.sources[0] = source.clone();
        validate_update(&mut update).expect("one aligned team is valid");

        source.teams = vec!["T0123456789".into(), "T9876543210".into()];
        source.team_names = vec!["Acme Engineering".into(), "Acme Community".into()];
        update.sources[0] = source.clone();
        let error = validate_update(&mut update).expect_err("two teams must fail");
        assert!(error.contains("has too many values"));

        source.teams = vec!["T0123456789".into()];
        source.team_names = Vec::new();
        update.sources[0] = source.clone();
        let error = validate_update(&mut update).expect_err("misaligned names must fail");
        assert!(error.contains("must keep Slack team ids and names aligned"));

        // The stored id stays bounded; oversized ids fail closed.
        source.team_names = vec!["Acme Engineering".into()];
        source.teams = vec!["T".to_string() + &"x".repeat(64)];
        update.sources[0] = source.clone();
        let error = validate_update(&mut update).expect_err("oversized team id must fail");
        assert!(error.contains("must be between 1 and 12 bytes"));
    }

    #[test]
    fn buzz_community_assignment_is_bounded_and_index_aligned() {
        let temp = tempfile::tempdir().expect("temp directory");
        let mut update = valid_update(temp.path());
        let mut source = source_settings("agent-buzz", "buzz");
        source.enabled = true;
        update.sources.push(source.clone());

        // Buzz community assignment is the generic `communities` contract
        // (separate from Slack's `teams`), keeps ids and display names
        // index-aligned, and persists bounded ids and names.
        source.communities = vec!["builtin-team:welcome".into(), "team:research".into()];
        source.community_names = vec!["Welcome Team".into(), "Research".into()];
        update.sources[0] = source.clone();
        validate_update(&mut update).expect("aligned Buzz assignment is valid");

        source.communities = vec!["builtin-team:welcome".into()];
        source.community_names = Vec::new();
        update.sources[0] = source.clone();
        let error = validate_update(&mut update).expect_err("misaligned names must fail");
        assert!(error.contains("must keep Buzz community ids and names aligned"));

        // The stored ids stay bounded; oversized community ids fail closed.
        source.communities = vec!["builtin-team:welcome".into()];
        source.community_names = vec!["Welcome Team".into()];
        source.communities = vec!["x".repeat(129)];
        update.sources[0] = source.clone();
        let error = validate_update(&mut update).expect_err("oversized community id must fail");
        assert!(error.contains("must be between 1 and 128 bytes"));

        // Duplicate community ids fail closed.
        source.communities = vec!["team:research".into(), "team:research".into()];
        source.community_names = vec!["Research".into(), "Research Again".into()];
        update.sources[0] = source.clone();
        let error = validate_update(&mut update).expect_err("duplicate community id must fail");
        assert!(error.contains("contains duplicate values"));

        // The generic fields are reserved for Buzz: Slack sources keep using
        // the `teams` fields, so community assignment on any other kind fails
        // closed instead of being silently reinterpreted.
        source.communities = vec!["team:research".into()];
        source.community_names = vec!["Research".into()];
        let mut slack = source_settings("team-slack", "slack");
        slack.enabled = true;
        slack.token_env = Some("SLACK_BOT_TOKEN".into());
        slack.channels = vec!["C012345".into()];
        slack.communities = source.communities.clone();
        slack.community_names = source.community_names.clone();
        update.sources[0] = slack;
        let error = validate_update(&mut update).expect_err("communities on Slack must fail");
        assert!(error.contains("may assign communities only for Buzz sources"));
    }

    #[test]
    fn github_source_requires_a_repository_allowlist_and_token() {
        let temp = tempfile::tempdir().expect("temp directory");
        let mut update = valid_update(temp.path());
        let mut source = source_settings("github-code", "github");
        source.enabled = true;
        source.repositories = vec!["acme/project".into()];
        source.token_env = Some("GITHUB_TOKEN".into());
        update.sources.push(source.clone());
        validate_update(&mut update).expect("valid GitHub source");

        source.repositories = vec!["https://github.com/acme/project".into()];
        update.sources = vec![source.clone()];
        assert!(validate_update(&mut update).is_err());
        source.repositories = vec!["acme/project".into()];
        source.token_env = None;
        update.sources = vec![source];
        assert!(validate_update(&mut update).is_err());
        let mut token_file_source = source_settings("github-file", "github");
        token_file_source.enabled = true;
        token_file_source.repositories = vec!["acme/project".into()];
        token_file_source.token_path =
            Some(temp.path().join("github-token.json").display().to_string());
        update.sources = vec![token_file_source];
        validate_update(&mut update).expect("GitHub token file is an accepted credential path");
    }

    #[test]
    fn source_credentials_must_stay_outside_indexed_roots() {
        let temp = tempfile::tempdir().expect("temp directory");
        let root = temp.path().join("documents");
        let mut filesystem = source_settings("documents", "filesystem");
        filesystem.root = Some(root.display().to_string());
        let mut google = source_settings("drive", "google-drive");
        google.token_path = Some(root.join("token.json").display().to_string());
        google.oauth_client_path = Some(
            temp.path()
                .join("private/client.json")
                .display()
                .to_string(),
        );
        let mut update = valid_update(temp.path());
        update.sources = vec![filesystem, google];

        let error = validate_update(&mut update).expect_err("credential path must not be indexed");
        assert!(error.contains("outside every filesystem source root"));
    }

    #[test]
    fn portable_settings_redact_secrets_and_preserve_external_connectors() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            "[[sources]]\nname = \"custom\"\nkind = \"external\"\nenabled = false\nproject = \"work\"\ncommand = [\"/fixed/private-connector\", \"--jsonl\"]\n",
        )
        .expect("external source");
        let store = SettingsStore {
            config_path: config_path.clone(),
        };
        let mut update = valid_update(temp.path());
        update.sources = store.load().expect("load external source").sources;
        store.save(update).expect("save settings with secrets");

        let portable_path = temp.path().join("cortana-settings.json");
        let exported =
            export_portable_at(&config_path, &portable_path).expect("export portable settings");
        assert_eq!(exported.omitted_external_sources, vec!["custom"]);
        assert!(!exported.secrets_included);
        let body = fs::read_to_string(&portable_path).expect("portable settings body");
        assert!(!body.contains("not-returned"));
        assert!(!body.contains("private-bearer"));
        assert!(!body.contains("/fixed/private-connector"));
        assert!(!body.contains("\"kind\": \"external\""));

        export_portable_at(&config_path, &portable_path).expect("replace portable settings");
        let portable_backup = temp.path().join("cortana-settings.json.backup");
        assert!(portable_backup.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&portable_path, &portable_backup] {
                assert_eq!(
                    fs::metadata(path)
                        .expect("portable settings metadata")
                        .permissions()
                        .mode()
                        & 0o777,
                    0o600
                );
            }
        }
        let config_before_import =
            fs::read(&config_path).expect("read config before import preview");
        let audit_before_import = temp.path().join("config/desktop-audit.jsonl");
        let audit_lines_before_import = fs::read_to_string(&audit_before_import)
            .map(|body| body.lines().count())
            .unwrap_or_default();
        let imported =
            import_portable_at(&config_path, &portable_path).expect("import portable settings");
        assert_eq!(
            fs::read(&config_path).expect("read config after import preview"),
            config_before_import,
            "import must return a preview without mutating live settings"
        );
        let audit_after_import =
            fs::read_to_string(&audit_before_import).expect("read import preview audit");
        assert_eq!(
            audit_after_import.lines().count(),
            audit_lines_before_import + 1,
            "import preview must append exactly one metadata-only audit event"
        );
        assert!(
            audit_after_import
                .lines()
                .last()
                .expect("import audit line")
                .contains("settings.import.previewed")
        );
        assert_eq!(imported.preserved_external_sources, vec!["custom"]);
        assert!(
            imported
                .settings
                .sources
                .iter()
                .any(|source| source.name == "custom" && source.kind == "external")
        );
        assert!(!format!("{imported:?}").contains("private-bearer"));
        assert!(!format!("{imported:?}").contains("not-returned"));
    }

    #[cfg(unix)]
    #[test]
    fn replacing_portable_settings_never_leaves_the_path_without_a_file() {
        let temp = tempfile::tempdir().expect("temp directory");
        let path = temp.path().join("cortana-settings.json");
        fs::write(&path, "old").expect("old export");
        let watched = path.clone();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = done.clone();
        let watcher = std::thread::spawn(move || {
            let mut missing = 0;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                missing += usize::from(!watched.exists());
            }
            missing
        });
        for _ in 0..200 {
            write_portable_file(&path, b"new").expect("replace export");
        }
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(watcher.join().expect("watcher"), 0);
        assert_eq!(fs::read(&path).expect("new export"), b"new");
    }

    #[test]
    fn a_change_that_was_made_is_not_reported_as_failed_without_its_audit_entry() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        // A directory where the audit log belongs: no entry can be written.
        fs::create_dir_all(temp.path().join("config/desktop-audit.jsonl")).expect("blocked log");
        let store = SettingsStore {
            config_path: config_path.clone(),
        };
        let mut update = valid_update(temp.path());
        update.query.model = "saved-model".into();
        let saved = store.save(update).expect("settings are saved");
        assert_eq!(saved.query.model, "saved-model");

        let portable_path = temp.path().join("cortana-settings.json");
        export_portable_at(&config_path, &portable_path).expect("settings are exported");
        assert!(portable_path.is_file());

        let connector = temp.path().join("cortana-connectors");
        fs::write(&connector, "").expect("connector command");
        configure_connector_command_at(&config_path, &connector).expect("command is configured");
        assert!(connector_command_configured_at(&config_path));

        crate::schedule::save(&config_path, crate::schedule::ScheduleSettings::default())
            .expect("schedule is saved");
    }

    #[test]
    fn portable_settings_reject_secrets_oversize_and_symlinks() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let store = SettingsStore {
            config_path: config_path.clone(),
        };
        store
            .save(valid_update(temp.path()))
            .expect("save source settings");
        let portable_path = temp.path().join("cortana-settings.json");
        export_portable_at(&config_path, &portable_path).expect("export portable settings");

        let body = fs::read_to_string(&portable_path)
            .expect("portable settings")
            .replacen(
                "\"secrets_included\": false",
                "\"secrets_included\": true",
                1,
            );
        fs::write(&portable_path, body).expect("write unsafe portable settings");
        assert!(
            import_portable_at(&config_path, &portable_path)
                .expect_err("secret-bearing settings must fail")
                .contains("never contain secret values")
        );

        fs::write(
            &portable_path,
            vec![b' '; MAX_PORTABLE_SETTINGS_BYTES as usize + 1],
        )
        .expect("write oversized portable settings");
        assert!(
            import_portable_at(&config_path, &portable_path)
                .expect_err("oversized settings must fail")
                .contains("2 MiB")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let target = temp.path().join("target.json");
            fs::write(&target, "{}").expect("symlink target");
            let linked = temp.path().join("linked.json");
            symlink(&target, &linked).expect("portable settings symlink");
            assert!(
                import_portable_at(&config_path, &linked)
                    .expect_err("symlinked settings must fail")
                    .contains("symlinked")
            );

            let dangling = temp.path().join("dangling-secrets.env");
            symlink(temp.path().join("missing-secrets.env"), &dangling)
                .expect("dangling secret symlink");
            assert!(
                read_secret_map(&dangling)
                    .expect_err("dangling secret symlink must fail")
                    .contains("symlinked")
            );
        }
    }

    #[test]
    fn secret_storage_backend_fails_closed_on_non_table_desktop_section() {
        let mut root = Table::new();
        root.insert("desktop".into(), Value::String("hand-edited".into()));
        let error = set_secret_storage_backend(&mut root, "native")
            .expect_err("a non-table desktop section must fail, not panic");
        assert!(error.contains("`desktop` must be a TOML table"));
    }

    #[test]
    fn desktop_owner_keychain_credentials_are_isolated_per_config_root() {
        use std::{cell::RefCell, collections::HashMap};

        let first = tempfile::tempdir().expect("first install");
        let second = tempfile::tempdir().expect("second install");
        let first_config = first.path().join("config.toml");
        let second_config = second.path().join("config.toml");
        let fake_keychain = RefCell::new(HashMap::<String, String>::new());
        let ensure = |path: &Path| {
            ensure_desktop_owner_auth_with(
                path,
                |name| Ok(fake_keychain.borrow().get(name).cloned()),
                |name, value| {
                    fake_keychain
                        .borrow_mut()
                        .insert(name.to_string(), value.to_string());
                    Ok(())
                },
                |name| {
                    fake_keychain.borrow_mut().remove(name);
                    Ok(())
                },
            )
        };

        assert!(ensure(&first_config).expect("provision first install"));
        assert!(ensure(&second_config).expect("provision second install"));
        let first_root = read_config(&first_config).expect("first config");
        let second_root = read_config(&second_config).expect("second config");
        let first_name = owner_keychain_entry_name(&first_root)
            .expect("first keychain name")
            .expect("first owner is native");
        let second_name = owner_keychain_entry_name(&second_root)
            .expect("second keychain name")
            .expect("second owner is native");
        assert_ne!(first_name, second_name);
        assert_eq!(fake_keychain.borrow().len(), 2);
        assert_ne!(
            fake_keychain.borrow().get(&first_name),
            fake_keychain.borrow().get(&second_name)
        );
    }

    #[test]
    fn desktop_migrates_only_the_managed_owner_token_from_a_private_file() {
        use std::{cell::RefCell, collections::HashMap};

        let temp = tempfile::tempdir().expect("temporary directory");
        let config_path = temp.path().join("config/config.toml");
        let secrets_path = temp.path().join("config/secrets.env");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            r#"
[runtime]
env_file = "secrets.env"

[auth]
owner_token_native = false
owner_token_managed = true

[[auth.tokens]]
principal = "owner"
token_env = "CORTANA_OWNER_TOKEN"
scopes = ["query", "status", "admin", "memory"]
acl = []
"#,
        )
        .expect("managed CLI config");
        fs::write(
            &secrets_path,
            "# managed secrets\nCORTANA_OWNER_TOKEN=generated-owner-secret\nCORTANA_CONNECTOR_TOKEN=connector-secret\n",
        )
        .expect("secret file");
        set_owner_only(&secrets_path).expect("private secret file");
        let fake_keychain = RefCell::new(HashMap::<String, String>::new());

        assert!(
            ensure_desktop_owner_auth_with(
                &config_path,
                |name| Ok(fake_keychain.borrow().get(name).cloned()),
                |name, value| {
                    fake_keychain
                        .borrow_mut()
                        .insert(name.to_string(), value.to_string());
                    Ok(())
                },
                |name| {
                    fake_keychain.borrow_mut().remove(name);
                    Ok(())
                },
            )
            .expect("migrate managed owner")
        );

        let root = read_config(&config_path).expect("migrated config");
        let keychain_name = owner_keychain_entry_name(&root)
            .expect("keychain name")
            .expect("owner keychain entry");
        assert_eq!(
            fake_keychain.borrow().get(&keychain_name),
            Some(&"generated-owner-secret".to_string())
        );
        let secrets = fs::read_to_string(&secrets_path).expect("remaining secrets");
        assert!(secrets.contains("CORTANA_CONNECTOR_TOKEN=connector-secret"));
        assert!(!secrets.contains("CORTANA_OWNER_TOKEN="));
        assert_eq!(fake_keychain.borrow().len(), 1);
    }

    #[test]
    fn ad_hoc_builds_move_a_managed_keychain_owner_token_to_the_private_file() {
        use std::{cell::RefCell, collections::HashMap};

        let temp = tempfile::tempdir().expect("temporary directory");
        let config_path = temp.path().join("config/config.toml");
        let secrets_path = temp.path().join("config/secrets.env");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        let keychain_name = "CORTANA_OWNER_TOKEN:44444444-4444-4444-8444-444444444444";
        fs::write(
            &config_path,
            r#"
[auth]
owner_token_native = true
owner_token_managed = true
owner_keychain_id = "44444444-4444-4444-8444-444444444444"

[[auth.tokens]]
principal = "owner"
token_env = "CORTANA_OWNER_TOKEN"
scopes = ["query", "status", "admin", "memory"]
acl = []
"#,
        )
        .expect("native owner config");
        fs::write(&secrets_path, "CORTANA_CONNECTOR_TOKEN=connector-secret\n")
            .expect("secret file");
        set_owner_only(&secrets_path).expect("private secret file");
        let fake_keychain = RefCell::new(HashMap::from([(
            keychain_name.to_string(),
            "keychain-owner-secret".to_string(),
        )]));
        let ensure = || {
            ensure_desktop_owner_auth_for(
                &config_path,
                false,
                |name| Ok(fake_keychain.borrow().get(name).cloned()),
                |_, _| panic!("ad-hoc builds never write the owner token to the keychain"),
                |name| {
                    fake_keychain.borrow_mut().remove(name);
                    Ok(())
                },
            )
        };

        assert!(ensure().expect("move owner token to the file"));
        let root = read_config(&config_path).expect("updated config");
        assert_eq!(owner_keychain_entry_name(&root), Ok(None));
        assert!(!auth_flag(&root, "owner_token_native"));
        assert_eq!(
            optional_string(&root, "runtime", "env_file").as_deref(),
            Some("secrets.env")
        );
        let secrets = read_secret_map(&secrets_path).expect("secrets");
        assert_eq!(
            secrets.get("CORTANA_OWNER_TOKEN").map(String::as_str),
            Some("keychain-owner-secret")
        );
        assert_eq!(
            secrets.get("CORTANA_CONNECTOR_TOKEN").map(String::as_str),
            Some("connector-secret")
        );
        assert!(fake_keychain.borrow().is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&secrets_path)
                .expect("mode")
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "secret file stays owner-only");
        }

        // Nothing more to move, and a fresh ad-hoc install gets no keychain item.
        assert!(!ensure().expect("second start"));
        let fresh = tempfile::tempdir().expect("fresh install");
        assert!(
            !ensure_desktop_owner_auth_for(
                &fresh.path().join("config.toml"),
                false,
                |_| panic!("no keychain read"),
                |_, _| panic!("no keychain write"),
                |_| panic!("no keychain removal"),
            )
            .expect("fresh ad-hoc install")
        );
    }

    #[test]
    fn ad_hoc_builds_leave_the_owner_alone_when_the_keychain_does_not_answer() {
        let temp = tempfile::tempdir().expect("temporary directory");
        let config_path = temp.path().join("config.toml");
        let body = r#"
[auth]
owner_token_native = true
owner_token_managed = true
owner_keychain_id = "55555555-5555-4555-8555-555555555555"

[[auth.tokens]]
principal = "owner"
token_env = "CORTANA_OWNER_TOKEN"
scopes = ["query", "admin"]
acl = []
"#;
        fs::write(&config_path, body).expect("native owner config");
        let error = ensure_desktop_owner_auth_for(
            &config_path,
            false,
            |_| Err("read secure storage entry: no answer within 15s".into()),
            |_, _| panic!("no keychain write"),
            |_| panic!("no keychain removal"),
        )
        .expect_err("a silent keychain is reported");
        assert!(error.contains("no answer"));
        assert_eq!(fs::read_to_string(&config_path).expect("config"), body);
        assert!(!temp.path().join("secrets.env").exists());
    }

    #[test]
    fn desktop_does_not_migrate_a_user_managed_owner_token_automatically() {
        use std::{cell::RefCell, collections::HashMap};

        let temp = tempfile::tempdir().expect("temporary directory");
        let config_path = temp.path().join("config.toml");
        let secrets_path = temp.path().join("secrets.env");
        fs::write(
            &config_path,
            r#"
[auth]
owner_token_native = false
owner_token_managed = false

[[auth.tokens]]
principal = "owner"
token_env = "CORTANA_OWNER_TOKEN"
scopes = ["query", "admin"]
acl = []
"#,
        )
        .expect("user config");
        fs::write(&secrets_path, "CORTANA_OWNER_TOKEN=user-owned-secret\n")
            .expect("user secret file");
        let original = fs::read_to_string(&secrets_path).expect("secret text");
        let fake_keychain = RefCell::new(HashMap::<String, String>::new());

        assert!(
            !ensure_desktop_owner_auth_with(
                &config_path,
                |name| Ok(fake_keychain.borrow().get(name).cloned()),
                |name, value| {
                    fake_keychain
                        .borrow_mut()
                        .insert(name.to_string(), value.to_string());
                    Ok(())
                },
                |name| {
                    fake_keychain.borrow_mut().remove(name);
                    Ok(())
                },
            )
            .expect("preserve user owner config")
        );
        assert!(fake_keychain.borrow().is_empty());
        assert_eq!(
            fs::read_to_string(&secrets_path).expect("unchanged secrets"),
            original
        );
    }

    #[test]
    fn desktop_owner_bearer_uses_its_install_keychain_entry_without_file_fallback() {
        let temp = tempfile::tempdir().expect("temporary directory");
        let config_path = temp.path().join("config.toml");
        fs::write(
            &config_path,
            r#"
[auth]
owner_token_native = true
owner_keychain_id = "11111111-1111-4111-8111-111111111111"

[[auth.tokens]]
principal = "owner"
token_env = "CORTANA_OWNER_TOKEN"
scopes = ["query", "admin"]
acl = []
"#,
        )
        .expect("config");
        fs::write(
            temp.path().join("secrets.env"),
            "CORTANA_OWNER_TOKEN=file-owner-token\n",
        )
        .expect("fallback file");
        let inputs = bearer_inputs(&config_path).expect("bearer inputs");
        let keychain_name = owner_keychain_entry_name(&read_config(&config_path).expect("config"))
            .expect("keychain entry")
            .expect("owner keychain name");
        assert_eq!(
            desktop_bearer_from_inputs(inputs.as_ref(), "query", |name| {
                assert_eq!(name, keychain_name);
                Ok(Some("keychain-owner-token".into()))
            })
            .expect("native owner bearer"),
            Some("keychain-owner-token".into())
        );
        assert!(desktop_bearer_from_inputs(inputs.as_ref(), "query", |_| Ok(None)).is_err());
    }

    #[test]
    fn desktop_bearer_prefers_owner_principals_and_reads_each_file_once() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config.toml");
        assert_eq!(desktop_bearer_at(&config_path, "query"), Ok(None));
        fs::write(
            &config_path,
            r#"
[[auth.tokens]]
principal = "status-admin"
token_env = "CORTANA_BEARER_TEST_STATUS_ADMIN"
scopes = ["admin", "status"]

[[auth.tokens]]
principal = "agent"
token_env = "CORTANA_BEARER_TEST_AGENT"
scopes = ["query"]

[[auth.tokens]]
principal = "owner-without-value"
token_env = "CORTANA_BEARER_TEST_MISSING"
scopes = ["admin", "query"]

[[auth.tokens]]
principal = "owner"
token_env = "CORTANA_BEARER_TEST_OWNER"
scopes = ["admin", "query"]

[[auth.tokens]]
principal = "status"
token_env = "CORTANA_BEARER_TEST_STATUS"
scopes = ["status"]
"#,
        )
        .expect("config");
        fs::write(
            temp.path().join("secrets.env"),
            "CORTANA_BEARER_TEST_STATUS_ADMIN=status-admin-token\nCORTANA_BEARER_TEST_AGENT=agent-token\nCORTANA_BEARER_TEST_OWNER=owner-token\nCORTANA_BEARER_TEST_STATUS=status-token\n",
        )
        .expect("secrets");
        assert_eq!(
            desktop_bearer_at(&config_path, "query"),
            Ok(Some("owner-token".into())),
            "an admin principal that also holds the scope wins over a narrow agent, \
             and an admin principal without the scope is never preferred"
        );
        assert_eq!(
            desktop_bearer_at(&config_path, "admin"),
            Ok(Some("status-admin-token".into())),
            "the admin scope takes the first admin principal with a value"
        );
        assert_eq!(
            desktop_bearer_at(&config_path, "status"),
            Ok(Some("status-admin-token".into()))
        );
        assert!(desktop_bearer_at(&config_path, "memory").is_err());
        assert!(desktop_bearer_at(&config_path, "write").is_err());
    }

    #[test]
    fn configuration_reads_skip_secret_states() {
        let temp = tempfile::tempdir().expect("temp directory");
        let store = SettingsStore {
            config_path: temp.path().join("config/config.toml"),
        };
        let saved = store
            .save(valid_update(temp.path()))
            .expect("save settings");
        assert!(!saved.secrets.is_empty());
        let view = load_without_secret_states_at(&store.config_path).expect("configuration");
        assert!(view.secrets.is_empty());
        assert_eq!(view.sources.len(), saved.sources.len());
        assert_eq!(view.runtime.data_dir, saved.runtime.data_dir);
        assert_eq!(view.embedding.provider, saved.embedding.provider);
        assert!(!view.restart_required);
        assert!(configured_source(&store.config_path, "absent").is_err());
    }

    #[test]
    fn desktop_audit_retention_trims_with_headroom() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(&config_path, "[auth]\naudit_max_events = 20\n").expect("audit config");
        let log = temp.path().join("config/desktop-audit.jsonl");
        let append = |id: usize| {
            append_audit_event(
                &config_path,
                &serde_json::json!({ "id": id, "event": "test", "secret_values_recorded": false }),
            )
            .expect("append audit event");
        };
        let lines = || fs::read_to_string(&log).expect("audit log").lines().count();
        for id in 0..20 {
            append(id);
        }
        assert_eq!(lines(), 20);
        append(20);
        assert_eq!(lines(), 18, "a trim keeps the newest 90%");
        append(21);
        append(22);
        assert_eq!(lines(), 20, "no trim until the cap is exceeded again");
        let events = desktop_audit_events_at(&config_path, 100).expect("read audit events");
        assert_eq!(events[0]["id"], 22);
        assert_eq!(events[19]["id"], 3);
    }

    #[test]
    fn audit_tail_widens_past_unrecorded_lines_and_matches_a_full_read() {
        let temp = tempfile::tempdir().expect("temp dir");
        let config_path = temp.path().join("config.toml");
        let log = temp.path().join("desktop-audit.jsonl");
        let mut body = String::new();
        for id in 0..400 {
            body.push_str(&format!(
                "{{\"id\":{id},\"event\":\"test\",\"secret_values_recorded\":false}}\n"
            ));
        }
        // Newer lines that are not recorded events fill the first 64 KiB
        // window, so the reader must widen to find enough events.
        let filler = format!("{{\"pad\":\"{}\"}}\n", "x".repeat(1000));
        for _ in 0..100 {
            body.push_str(&filler);
        }
        fs::write(&log, &body).expect("audit log");
        let events = desktop_audit_events_at(&config_path, 100).expect("read audit events");
        assert_eq!(events.len(), 100);
        assert_eq!(events[0]["id"], 399);
        assert_eq!(events[99]["id"], 300);
        assert_eq!(
            events,
            newest_audit_events(body.as_bytes(), false, 100),
            "the widened window returns what a full read returns"
        );
        let few = desktop_audit_events_at(&config_path, 3).expect("read audit events");
        assert_eq!(few.len(), 3);
        assert_eq!(few[0]["id"], 399);
    }

    #[test]
    fn ipv6_loopback_is_local_and_may_use_http() {
        let parse = |value: &str| url::Url::parse(value).expect("url");
        assert!(is_loopback_url(&parse("http://[::1]:6999/v1")));
        assert!(is_loopback_url(&parse("http://localhost:6999/v1")));
        assert!(is_loopback_url(&parse("http://127.0.0.1:6999/v1")));
        assert!(!is_loopback_url(&parse("http://[::2]:6999/v1")));
        assert!(!is_loopback_url(&parse("http://localhost.example.com/v1")));
        assert_eq!(provider_kind("http://[::1]:6999/v1".into()), "local");
        assert!(validate_url("embedding", "http://[::1]:6999/v1").is_ok());
        assert!(validate_provider_url("embedding", "local", "http://[::1]:6999/v1").is_ok());
        assert!(validate_provider_url("embedding", "cloud", "https://[::1]/v1").is_err());
    }

    #[test]
    fn connector_command_waits_for_the_config_lock() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let command = if cfg!(windows) {
            PathBuf::from(r"C:\opt\cortana\venv\Scripts\cortana-connectors.exe")
        } else {
            PathBuf::from("/opt/cortana/venv/bin/cortana-connectors")
        };
        let held = lock_config_file(&config_path).expect("hold config lock");
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker_config = config_path.clone();
        let worker = std::thread::spawn(move || {
            let result = configure_connector_command_at(&worker_config, &command);
            done_tx.send(result).expect("signal completion");
        });
        assert!(
            done_rx
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "configuring the connector must wait for the settings lock"
        );
        drop(held);
        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("configure finished after the lock was released")
            .expect("configure connector command");
        worker.join().expect("worker");
    }

    #[test]
    fn accepts_generated_managed_credential_names() {
        for name in [
            "CORTANA_MANAGED_EMBEDDING_0123456789abcdef01234567",
            "CORTANA_MANAGED_RERANKER_abcdef0123456789abcdef01",
            "CORTANA_USER_API_KEY",
        ] {
            assert!(validate_env_name(name).is_ok(), "rejected {name}");
        }
        for name in [
            "CORTANA_MANAGED_EMBEDDING_0123456789abcdef0123456",
            "CORTANA_MANAGED_RERANKER_abcdef0123456789abcdef0g",
            "CORTANA_USER_KEY_lowercase",
        ] {
            assert!(validate_env_name(name).is_err(), "accepted {name}");
        }
    }

    #[test]
    fn secret_file_parser_matches_runtime_semantics() {
        let parsed =
            parse_secret_map("# comment\nlower_case=1\nQUOTED=\"two\"\n").expect("valid env file");
        assert_eq!(parsed["lower_case"], "1");
        assert_eq!(parsed["QUOTED"], "two");
        assert!(
            parse_secret_map("A=1\nA=2\n")
                .expect_err("duplicate names are rejected")
                .contains("duplicate")
        );
        assert!(parse_secret_map("BAD-NAME=1\n").is_err());
        assert!(parse_secret_map("A=x\0y\n").is_err());
    }

    #[test]
    fn process_environment_overrides_the_secret_file() {
        let name = format!("CORTANA_DESKTOP_ENV_PRECEDENCE_{}", std::process::id());
        let mut secrets = BTreeMap::new();
        secrets.insert(name.clone(), "from-file".to_string());
        assert_eq!(
            env_or_file_value(&secrets, &name).as_deref(),
            Some("from-file")
        );
        // SAFETY: the variable name is unique to this test.
        unsafe { std::env::set_var(&name, "from-env") };
        let value = env_or_file_value(&secrets, &name);
        // SAFETY: as above.
        unsafe { std::env::remove_var(&name) };
        assert_eq!(value.as_deref(), Some("from-env"));
    }

    #[cfg(unix)]
    #[test]
    fn settings_reads_refuse_symlinks() {
        let temp = tempfile::tempdir().expect("temp directory");
        let target = temp.path().join("target.toml");
        fs::write(&target, "[runtime]\n").expect("target");
        let linked = temp.path().join("config.toml");
        std::os::unix::fs::symlink(&target, &linked).expect("symlink");
        assert!(
            read_config(&linked)
                .expect_err("symlinked config must fail")
                .contains("symlinked")
        );
        assert!(
            read_config(&temp.path().join("missing.toml"))
                .expect("missing config is empty")
                .is_empty()
        );
    }

    #[test]
    fn desktop_bearer_cache_follows_config_and_secret_changes() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config.toml");
        let secrets = temp.path().join("secrets.env");
        let principal = |name: &str| {
            format!(
                "[[auth.tokens]]\nprincipal = \"desk\"\ntoken_env = \"{name}\"\nscopes = [\"query\"]\n"
            )
        };
        fs::write(&config_path, principal("CORTANA_BEARER_CACHE_A")).expect("config");
        fs::write(&secrets, "CORTANA_BEARER_CACHE_A=first\n").expect("secrets");
        assert_eq!(
            desktop_bearer_at(&config_path, "query"),
            Ok(Some("first".into()))
        );
        assert_eq!(
            desktop_bearer_at(&config_path, "query"),
            Ok(Some("first".into())),
            "an unchanged pair of files is served from the cache"
        );
        fs::write(&secrets, "CORTANA_BEARER_CACHE_A=second-value\n").expect("rotate secret");
        assert_eq!(
            desktop_bearer_at(&config_path, "query"),
            Ok(Some("second-value".into())),
            "a rotated secret file is re-read"
        );
        fs::write(
            &secrets,
            "CORTANA_BEARER_CACHE_A=second-value\nCORTANA_BEARER_CACHE_BB=third\n",
        )
        .expect("add secret");
        fs::write(&config_path, principal("CORTANA_BEARER_CACHE_BB")).expect("config change");
        assert_eq!(
            desktop_bearer_at(&config_path, "query"),
            Ok(Some("third".into())),
            "a changed config is re-read"
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_replace_leaves_no_temporary_file_on_failure() {
        let temp = tempfile::tempdir().expect("temp directory");
        // Renaming a file over a non-empty directory fails after the
        // temporary file was written.
        let target = temp.path().join("occupied");
        fs::create_dir(&target).expect("directory target");
        fs::write(target.join("child"), b"x").expect("child");
        assert!(replace_file_atomically(&target, b"body", "test").is_err());
        let leftovers = fs::read_dir(temp.path())
            .expect("list")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0, "the temporary file is removed");

        let file = temp.path().join("file.toml");
        replace_file_atomically(&file, b"one", "test").expect("first write");
        replace_file_atomically(&file, b"two", "test").expect("replace");
        assert_eq!(fs::read(&file).expect("read"), b"two");
        assert_ne!(
            unique_temporary(temp.path(), "x"),
            unique_temporary(temp.path(), "x")
        );
    }

    /// Write `body` as the config, then save exactly what Settings loaded.
    fn save_unchanged(config_path: &Path, body: &str) -> Result<Table, String> {
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(config_path, body).expect("config");
        let snapshot = load_at(config_path)?;
        save_at(
            config_path,
            SettingsUpdate {
                workspaces: snapshot.workspaces,
                sources: snapshot.sources,
                auth_principals: snapshot.auth_principals,
                embedding: snapshot.embedding,
                query: snapshot.query,
                memory: snapshot.memory,
                ingestion: snapshot.ingestion,
                runtime: snapshot.runtime,
                secrets: Vec::new(),
                revision: Some(snapshot.revision),
            },
        )?;
        read_config(config_path)
    }

    #[test]
    fn a_save_from_settings_read_before_another_writer_is_refused_and_removes_nothing() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("cortana/config.toml");
        let secrets_path = temp.path().join("cortana/secrets.env");
        let before = save_at(&config_path, valid_update(temp.path())).expect("first save");
        assert_eq!(
            before.revision,
            load_at(&config_path).expect("load").revision
        );

        // Another writer, such as the CLI, adds a source and its secret.
        let mut root = read_config(&config_path).expect("config");
        let source: Table = toml::from_str(
            "name = \"added\"\nkind = \"slack\"\nproject = \"work\"\ntoken_env = \"ADDED_TOKEN\"\n",
        )
        .expect("source");
        root.insert("sources".into(), Value::Array(vec![Value::Table(source)]));
        fs::write(&config_path, toml::to_string(&root).expect("render")).expect("config");
        let mut secrets = fs::read_to_string(&secrets_path).expect("secrets");
        secrets.push_str("ADDED_TOKEN=kept\n");
        fs::write(&secrets_path, &secrets).expect("secrets");

        let mut update = valid_update(temp.path());
        update.revision = Some(before.revision);
        let written = fs::read_to_string(&config_path).expect("config");
        let error = save_at(&config_path, update).expect_err("an outdated save");
        assert!(error.contains("changed outside this window"), "{error}");
        assert_eq!(fs::read_to_string(&config_path).expect("config"), written);
        assert_eq!(fs::read_to_string(&secrets_path).expect("secrets"), secrets);

        // Settings read again can be saved, and keep the added source.
        let saved = save_unchanged(&config_path, &written).expect("a current save");
        assert_eq!(configured_sources(&saved)[0].name, "added");
        assert!(
            fs::read_to_string(&secrets_path)
                .expect("secrets")
                .contains("ADDED_TOKEN")
        );
    }

    #[test]
    fn a_change_that_a_settings_save_keeps_does_not_refuse_it() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("cortana/config.toml");
        let before = save_at(&config_path, valid_update(temp.path())).expect("first save");
        let mut body = fs::read_to_string(&config_path).expect("config");
        body.push_str("\n[connectors.extra]\nnote = \"kept\"\n");
        fs::write(&config_path, body).expect("config");
        let mut update = valid_update(temp.path());
        update.revision = Some(before.revision);
        save_at(&config_path, update).expect("save");
        assert!(
            fs::read_to_string(&config_path)
                .expect("config")
                .contains("note = \"kept\"")
        );
    }

    #[test]
    fn chat_sources_without_an_enabled_key_stay_off_when_settings_are_saved() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let root = save_unchanged(
            &config_path,
            r#"
[[sources]]
name = "team-chat"
kind = "slack"
project = "work"
channels = ["C012345"]
token_env = "SLACK_BOT_TOKEN"

[[sources]]
name = "notes"
kind = "apple-notes"
project = "work"
"#,
        )
        .expect("save unchanged settings");
        let sources = configured_sources(&root);
        assert!(
            !sources[0].enabled,
            "the runtime keeps this Slack source off"
        );
        assert!(sources[1].enabled, "other kinds default to on");
    }

    #[test]
    fn an_activated_embedding_model_is_reported_by_its_catalog_name() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config.toml");
        let alias = format!("cortana-managed/{}", "a".repeat(64));
        fs::write(
            &config_path,
            format!(
                "[embedding]\nmodel = \"{alias}\"\n\n[embedding.service.managed.selection]\nmodel_id = \"example/embed-small\"\n"
            ),
        )
        .expect("config");
        let snapshot = load_at(&config_path).expect("settings");
        assert_eq!(snapshot.embedding.model, alias);
        assert_eq!(
            snapshot.managed_embedding_model.as_deref(),
            Some("example/embed-small")
        );
    }

    #[test]
    fn secure_storage_is_not_selected_on_a_computer_without_a_keyring() {
        if secure_storage::check_available().is_ok() {
            return;
        }
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config.toml");
        migrate_secrets_to_secure_storage(&config_path, true).expect_err("no keyring");
        assert!(!config_path.exists());
    }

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
    fn gitlab_sources_do_not_block_saving_settings() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let body = r#"
[[sources]]
name = "team-code"
kind = "gitlab"
project = "work"
repositories = ["acme/app@main"]
token_env = "GITLAB_TOKEN"

[[sources]]
name = "team-activity"
kind = "gitlab-activity"
project = "work"
repositories = ["acme/platform/app"]
token_env = "GITLAB_TOKEN"

[gitlab_projects.team-code]
issuer = "https://gitlab.com"
project_id = 42

[gitlab_projects.team-activity]
issuer = "https://gitlab.com"
project_id = 42
"#;
        let root = save_unchanged(&config_path, body).expect("save unchanged settings");
        let sources = configured_sources(&root);
        assert_eq!(sources[0].kind, "gitlab");
        assert_eq!(sources[0].repositories, ["acme/app@main"]);
        assert_eq!(sources[1].kind, "gitlab-activity");

        // The runtime refuses a permission binding without its source.
        let snapshot = load_at(&config_path).expect("settings");
        let mut update = valid_update(temp.path());
        update.workspaces = snapshot.workspaces;
        update.sources = snapshot.sources;
        update.sources.remove(0);
        let error = save_at(&config_path, update).expect_err("a bound source stays");
        assert!(error.contains("permission binding"), "{error}");
        assert_eq!(
            configured_sources(&read_config(&config_path).expect("config")).len(),
            2
        );

        let mut update = valid_update(temp.path());
        let mut source = source_settings("team-code", "gitlab");
        source.enabled = true;
        update.sources.push(source);
        let error = validate_update(&mut update).expect_err("nothing to index");
        assert!(error.contains("GitLab source"), "{error}");
    }

    #[test]
    fn auth_tokens_without_scopes_keep_the_runtime_default() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let root = save_unchanged(
            &config_path,
            r#"
[[auth.tokens]]
principal = "agent"
token_env = "CORTANA_AGENT_TOKEN"
acl = ["work"]
"#,
        )
        .expect("save unchanged settings");
        assert_eq!(
            configured_auth_principals(&root)[0].scopes,
            ["query", "status"]
        );
    }

    #[test]
    fn a_wildcard_principal_acl_is_refused_before_it_stops_the_runtime() {
        let temp = tempfile::tempdir().expect("temp directory");
        let mut update = valid_update(temp.path());
        update.auth_principals[0].acl = vec!["*".into()];
        let error = validate_update(&mut update).expect_err("the runtime refuses `*`");
        assert!(error.contains("work-agent"), "{error}");
    }

    #[test]
    fn principal_expiry_follows_a_removed_or_renamed_principal() {
        let expiry = |config_path: &Path| {
            table(&read_config(config_path).expect("config"), "auth")
                .and_then(|auth| auth.get("principal_expiry"))
                .and_then(Value::as_table)
                .cloned()
                .unwrap_or_default()
        };
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        save_at(&config_path, valid_update(temp.path())).expect("initial settings");
        let mut root = read_config(&config_path).expect("config");
        mutable_nested_table(&mut root, "auth", "principal_expiry").insert(
            "work-agent".into(),
            Value::String("2030-01-01T00:00:00Z".into()),
        );
        atomic_write(
            &config_path,
            toml::to_string_pretty(&root).expect("config").as_bytes(),
        )
        .expect("write config");

        let mut update = valid_update(temp.path());
        update.auth_principals[0].principal = "renamed-agent".into();
        save_at(&config_path, update).expect("rename the principal");
        let renamed = expiry(&config_path);
        assert_eq!(renamed.len(), 1, "{renamed:?}");
        assert_eq!(
            renamed.get("renamed-agent").and_then(Value::as_str),
            Some("2030-01-01T00:00:00Z"),
            "a renamed token still expires"
        );

        let mut update = valid_update(temp.path());
        update.auth_principals.clear();
        update.secrets.pop();
        save_at(&config_path, update).expect("remove the principal");
        assert!(
            expiry(&config_path).is_empty(),
            "the runtime refuses an expiry without its principal"
        );
    }

    #[test]
    fn saving_one_secret_leaves_quotes_inside_other_secrets_alone() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let secrets_path = temp.path().join("config/secrets.env");
        fs::create_dir_all(temp.path().join("config")).expect("config directory");
        let body = "UNPAIRED=pass\"\nQUOTED=\"two\"\nINNER='\"json\"'\nMIXED=\"abc'\nQUOTE=\"\n";
        fs::write(&secrets_path, body).expect("secret file");
        set_owner_only(&secrets_path).expect("private secret file");
        let before = parse_secret_map(body).expect("valid env file");
        assert_eq!(before["UNPAIRED"], "pass\"");
        assert_eq!(before["QUOTED"], "two");
        assert_eq!(before["INNER"], "\"json\"");
        assert_eq!(before["MIXED"], "\"abc'");
        assert_eq!(before["QUOTE"], "\"");

        save_at(&config_path, valid_update(temp.path())).expect("save settings");
        let after = read_secret_map(&secrets_path).expect("saved secrets");
        for (name, value) in &before {
            assert_eq!(after.get(name), Some(value), "{name}");
        }
    }

    #[test]
    fn whole_number_memory_defaults_survive_a_settings_save() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let root = save_unchanged(
            &config_path,
            "[memory]\ndefault_confidence = 1\ndefault_importance = 0\n",
        )
        .expect("save unchanged settings");
        assert_eq!(
            decimal_value(&root, "memory", "default_confidence", 0.7),
            1.0
        );
        assert_eq!(
            decimal_value(&root, "memory", "default_importance", 0.5),
            0.0
        );
    }

    #[test]
    fn buzz_communities_may_share_a_display_name() {
        let temp = tempfile::tempdir().expect("temp directory");
        let mut update = valid_update(temp.path());
        let mut source = source_settings("agent-buzz", "buzz");
        source.communities = vec!["team:one".into(), "team:two".into()];
        source.community_names = vec!["Research".into(), "Research".into()];
        update.sources.push(source);
        validate_update(&mut update).expect("two communities called Research");
        assert_eq!(update.sources[0].community_names, ["Research", "Research"]);
    }

    #[test]
    fn memory_defaults_are_shown_and_saved_as_the_numbers_people_typed() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config_path = temp.path().join("config/config.toml");
        let root = save_unchanged(&config_path, "").expect("save unchanged settings");
        let snapshot = load_at(&config_path).expect("settings");
        let shown = serde_json::to_value(&snapshot.memory).expect("encode");
        assert_eq!(shown["default_confidence"].to_string(), "0.7");
        let memory = table(&root, "memory").expect("memory");
        assert_eq!(memory["default_confidence"].to_string(), "0.7");

        // Values earlier releases saved with the extra digits read clean.
        fs::write(
            &config_path,
            "[memory]\ndefault_confidence = 0.699999988079071\n",
        )
        .expect("config");
        let snapshot = load_at(&config_path).expect("settings");
        assert_eq!(
            serde_json::to_value(snapshot.memory.default_confidence)
                .expect("encode")
                .to_string(),
            "0.7"
        );
    }
}
