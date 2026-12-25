use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use keyring::{Entry, Error as KeyringError};
use sha2::{Digest, Sha256};
use toml::Value;
use uuid::Uuid;
use zeroize::Zeroize;

use crate::{
    config::{
        AuthRateLimitConfig, Config, GITLAB_ACL_PREFIX, GITLAB_ISSUER, GitLabUserIdentity,
        ManagedAuthPrincipal,
    },
    oauth_common,
};

pub const QUERY_SCOPE: &str = "query";
pub const STATUS_SCOPE: &str = "status";
pub const ADMIN_SCOPE: &str = "admin";
pub const MEMORY_SCOPE: &str = "memory";
pub const OWNER_PRINCIPAL: &str = "owner";
pub const OWNER_TOKEN_ENV: &str = "CORTANA_OWNER_TOKEN";
const KEYRING_SERVICE_NAME: &str = "ai.cortana.desktop";
/// Seconds to wait for one OS keychain call. On macOS a read can block on an
/// access prompt that a background `cortana serve` cannot answer.
pub const KEYCHAIN_TIMEOUT_ENV: &str = "CORTANA_KEYCHAIN_TIMEOUT_SECONDS";
const DEFAULT_KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_AUTH_PRINCIPALS: usize = 64;
const MAX_ALLOWED_HOSTS: usize = 128;
const MAX_RATE_LIMIT_PER_MINUTE: u32 = 60_000;
const MAX_RATE_LIMIT_BURST: u32 = 10_000;

#[derive(Clone, Debug)]
pub struct Principal {
    pub name: String,
    pub user: Option<String>,
    gitlab_user: Option<GitLabUserIdentity>,
    active_gitlab_acls: Arc<HashSet<String>>,
    scopes: HashSet<String>,
    acl: HashSet<String>,
    trusted_local_owner: bool,
}

impl Principal {
    pub fn local(name: &str) -> Self {
        Self {
            name: name.into(),
            user: None,
            gitlab_user: None,
            active_gitlab_acls: Arc::default(),
            scopes: [QUERY_SCOPE, STATUS_SCOPE, ADMIN_SCOPE, MEMORY_SCOPE]
                .into_iter()
                .map(str::to_string)
                .collect(),
            acl: ["*".to_string()].into_iter().collect(),
            trusted_local_owner: true,
        }
    }

    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.contains(scope)
    }

    pub fn gitlab_identity(&self) -> Option<&GitLabUserIdentity> {
        self.gitlab_user.as_ref()
    }

    pub(crate) fn clear_gitlab_projects(&mut self) {
        self.acl
            .retain(|label| !label.starts_with(GITLAB_ACL_PREFIX));
    }

    pub(crate) fn grant_gitlab_projects(&mut self, labels: impl IntoIterator<Item = String>) {
        self.acl.extend(
            labels
                .into_iter()
                .filter(|label| self.active_gitlab_acls.contains(label)),
        );
    }

    /// Admin credentials can inspect the complete local brain, including
    /// configured sources outside their named labels.
    pub fn is_owner(&self) -> bool {
        self.has_scope(ADMIN_SCOPE)
    }

    /// ACL labels that govern scoped read access.
    pub fn acl_labels(&self) -> Vec<String> {
        let mut labels = self.acl.iter().cloned().collect::<Vec<_>>();
        labels.sort();
        labels
    }

    /// Effective ACL used for scoped read paths.
    pub fn visible_acl(&self) -> Vec<String> {
        if self.is_owner() {
            vec!["*".to_string()]
        } else {
            self.acl_labels()
        }
    }
}

#[derive(Clone)]
struct Credential {
    digest: [u8; 32],
    principal: Principal,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Clone)]
pub struct AuthPolicy {
    credentials: Vec<Credential>,
    /// Whether any `[[auth.tokens]]` principal is configured, including ones
    /// that are emergency-disabled. Disabling every principal must deny all
    /// requests rather than fall back to tokenless local access.
    tokens_configured: bool,
    allowed_hosts: HashSet<String>,
    allow_unauthenticated_loopback: bool,
    rate_limit: AuthRateLimitConfig,
}

impl Default for AuthPolicy {
    /// The default policy is fail-closed. Tokenless loopback requests are
    /// permitted only through the explicit unsafe auth opt-out.
    fn default() -> Self {
        Self {
            credentials: Vec::new(),
            tokens_configured: false,
            allowed_hosts: HashSet::new(),
            allow_unauthenticated_loopback: false,
            rate_limit: AuthRateLimitConfig::default(),
        }
    }
}

impl AuthPolicy {
    pub fn from_config(config: &Config) -> Result<Self> {
        Self::from_config_with_secret_reader(config, false, keyring_token)
    }

    /// Build a policy using the private env file before the inherited process
    /// environment. Long-lived MCP sessions use this variant so replacing a
    /// stable `token_env` value in the 0600 file takes effect without a
    /// reconnect; process-environment-only credentials remain startup-scoped.
    pub fn from_config_file_preferred(config: &Config) -> Result<Self> {
        Self::from_config_with_secret_reader(config, true, keyring_token)
    }

    fn from_config_with_secret_reader(
        config: &Config,
        prefer_file: bool,
        read_native_secret: impl Fn(&str) -> Result<Option<String>>,
    ) -> Result<Self> {
        Self::from_config_with_secret_sources(config, prefer_file, read_native_secret, |name| {
            std::env::var(name).ok()
        })
    }

    fn from_config_with_secret_sources(
        config: &Config,
        prefer_file: bool,
        read_native_secret: impl Fn(&str) -> Result<Option<String>>,
        process_env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        anyhow::ensure!(
            matches!(config.desktop.secret_storage.as_str(), "file" | "native"),
            "desktop secret_storage must be `file` or `native`"
        );
        let allowed_hosts = normalize_allowed_hosts(&config.auth.allowed_hosts)?;
        let rate_limit = config.auth.rate_limit.clone();
        validate_rate_limit(&rate_limit)?;
        let owner_keychain_name = if config.auth.owner_token_native {
            let id = config
                .auth
                .owner_keychain_id
                .as_deref()
                .context("native owner auth requires auth.owner_keychain_id")?;
            Some(owner_keychain_account(id)?)
        } else {
            None
        };
        // Revoked managed principals stay on record but hold no credential, so
        // they do not use up a place.
        let active_managed = config
            .auth
            .managed_principals
            .values()
            .filter(|record| record.digest.is_some())
            .count();
        anyhow::ensure!(
            config.auth.tokens.len() + active_managed <= MAX_AUTH_PRINCIPALS,
            "auth tokens exceed the {MAX_AUTH_PRINCIPALS} principal safety limit"
        );
        let mut credentials = Vec::new();
        let mut principals = HashSet::new();
        let disabled = config
            .auth
            .disabled_principals
            .iter()
            .cloned()
            .collect::<HashSet<_>>();
        anyhow::ensure!(
            disabled.len() == config.auth.disabled_principals.len(),
            "disabled auth principals must be unique"
        );
        config.validate_gitlab_projects()?;
        let active_gitlab_acls = Arc::new(
            config
                .sources
                .iter()
                .filter(|source| source.enabled)
                .filter_map(|source| config.gitlab_projects.get(&source.name))
                .map(|binding| binding.acl())
                .collect::<HashSet<_>>(),
        );
        for token in &config.auth.tokens {
            anyhow::ensure!(
                !token.principal.trim().is_empty(),
                "auth token principal must not be empty"
            );
            anyhow::ensure!(
                principals.insert(token.principal.clone()),
                "duplicate auth principal {}",
                token.principal
            );
            let scopes = token.scopes.iter().cloned().collect::<HashSet<_>>();
            anyhow::ensure!(
                !scopes.is_empty()
                    && scopes.iter().all(|scope| matches!(
                        scope.as_str(),
                        QUERY_SCOPE | STATUS_SCOPE | ADMIN_SCOPE | MEMORY_SCOPE
                    )),
                "auth principal {} has an invalid scope",
                token.principal
            );
            let acl = token.acl.iter().cloned().collect::<HashSet<_>>();
            anyhow::ensure!(
                !acl.contains("*"),
                "auth principal {} cannot use reserved acl \"*\"",
                token.principal
            );
            anyhow::ensure!(
                !acl.iter().any(|label| label.starts_with(GITLAB_ACL_PREFIX)),
                "GitLab project ACLs come from verified membership"
            );
            if disabled.contains(&token.principal) {
                continue;
            }
            let expires_at = config
                .auth
                .principal_expiry
                .get(&token.principal)
                .map(|value| {
                    DateTime::parse_from_rfc3339(value)
                        .map(|value| value.with_timezone(&Utc))
                        .with_context(|| {
                            format!("auth principal {} expiry must be RFC3339", token.principal)
                        })
                })
                .transpose()?;
            let owner_native = (token.principal == OWNER_PRINCIPAL)
                .then_some(owner_keychain_name.as_deref())
                .flatten();
            let value = if let Some(keychain_name) = owner_native {
                // Per-install owner credentials never share the general
                // token_env keychain entry used by connector/provider secrets.
                match read_native_secret(keychain_name) {
                    Ok(value) => value,
                    Err(error) => Some(owner_token_after_keychain_failure(
                        error,
                        process_env(OWNER_TOKEN_ENV),
                    )?),
                }
            } else if config.desktop.secret_storage == "native" {
                // Native mode is deliberately keychain-only. A missing or
                // unreadable keychain item must never fall back to an older
                // plaintext env-file value.
                read_native_secret(&token.token_env)
                    .with_context(|| format!("read native auth credential {}", token.token_env))?
            } else if prefer_file {
                config
                    .environment
                    .get(&token.token_env)
                    .cloned()
                    .or_else(|| std::env::var(&token.token_env).ok())
            } else {
                config.environment_value(&token.token_env)
            }
            .with_context(|| {
                format!(
                    "auth token environment variable {} is not set",
                    token.token_env
                )
            })?;
            anyhow::ensure!(!value.is_empty(), "auth bearer token must not be empty");
            let mut value = value;
            let digest = Sha256::digest(value.as_bytes()).into();
            value.zeroize();
            credentials.push(Credential {
                digest,
                principal: Principal {
                    name: token.principal.clone(),
                    user: None,
                    gitlab_user: None,
                    active_gitlab_acls: Arc::default(),
                    scopes,
                    acl,
                    trusted_local_owner: false,
                },
                expires_at,
            });
        }
        anyhow::ensure!(
            disabled.iter().all(|name| principals.contains(name)),
            "disabled auth principal does not match a configured token"
        );
        anyhow::ensure!(
            config
                .auth
                .principal_expiry
                .keys()
                .all(|name| principals.contains(name)),
            "auth principal expiry does not match a configured token"
        );
        for (name, managed) in &config.auth.managed_principals {
            validate_managed_principal(name, &managed.scopes, &managed.acl)?;
            if let Some(user) = &managed.user {
                validate_managed_user(user)?;
            }
            validate_gitlab_user(managed.user.as_deref(), managed.gitlab_user.as_ref())?;
            anyhow::ensure!(
                principals.insert(name.clone()),
                "duplicate auth principal {name}"
            );
            if let Some(encoded) = &managed.digest {
                let digest = URL_SAFE_NO_PAD
                    .decode(encoded)
                    .ok()
                    .and_then(|bytes| bytes.try_into().ok())
                    .context("invalid managed auth principal digest")?;
                credentials.push(Credential {
                    digest,
                    principal: Principal {
                        name: name.clone(),
                        user: managed.user.clone(),
                        gitlab_user: managed.gitlab_user.clone(),
                        active_gitlab_acls: active_gitlab_acls.clone(),
                        scopes: managed.scopes.iter().cloned().collect(),
                        acl: managed.acl.iter().cloned().collect(),
                        trusted_local_owner: false,
                    },
                    expires_at: None,
                });
            }
        }
        let mut digests = HashSet::new();
        anyhow::ensure!(
            credentials
                .iter()
                .all(|credential| digests.insert(credential.digest)),
            "auth bearer token values must be unique"
        );
        Ok(Self {
            credentials,
            tokens_configured: !config.auth.tokens.is_empty()
                || !config.auth.managed_principals.is_empty(),
            allowed_hosts,
            allow_unauthenticated_loopback: config.auth.allow_unauthenticated_loopback,
            rate_limit,
        })
    }

    /// Whether requests must present a bearer token. True whenever tokens are
    /// configured, even if every principal is disabled, so an emergency
    /// disable denies instead of opening tokenless local admin access.
    pub fn requires_token(&self) -> bool {
        self.tokens_configured || !self.credentials.is_empty()
    }

    pub fn allows_unauthenticated_loopback(&self) -> bool {
        self.allow_unauthenticated_loopback
    }

    pub fn allows_host(&self, authority: &str, remote_listener: bool) -> bool {
        let Some(host) = normalize_authority_host(authority) else {
            return false;
        };
        if remote_listener {
            self.allowed_hosts.contains(&host)
        } else {
            is_loopback_host(&host)
        }
    }

    pub fn allowed_hosts(&self) -> impl Iterator<Item = &str> {
        self.allowed_hosts.iter().map(String::as_str)
    }

    pub fn rate_limit_config(&self) -> &AuthRateLimitConfig {
        &self.rate_limit
    }

    pub fn authenticate(&self, token: &str) -> Option<Principal> {
        self.authenticate_at_time(token, Utc::now())
    }

    pub fn authenticate_at(&self, token: &str, at: &str) -> Result<Option<Principal>> {
        let at = DateTime::parse_from_rfc3339(at)
            .context("authentication time must be RFC3339")?
            .with_timezone(&Utc);
        Ok(self.authenticate_at_time(token, at))
    }

    fn authenticate_at_time(&self, token: &str, at: DateTime<Utc>) -> Option<Principal> {
        let provided: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        self.credentials
            .iter()
            .find(|credential| {
                constant_time_eq(&provided, &credential.digest)
                    && credential.expires_at.is_none_or(|expiry| at < expiry)
            })
            .map(|credential| credential.principal.clone())
    }
}

#[derive(Clone)]
pub struct PrincipalRateLimiter {
    state: Arc<Mutex<RateLimitState>>,
}

struct RateLimitState {
    config: AuthRateLimitConfig,
    buckets: HashMap<String, TokenBucket>,
}

struct TokenBucket {
    tokens: f64,
    updated_at: Instant,
}

impl PrincipalRateLimiter {
    pub fn new(config: AuthRateLimitConfig) -> Result<Self> {
        validate_rate_limit(&config)?;
        Ok(Self {
            state: Arc::new(Mutex::new(RateLimitState {
                config,
                buckets: HashMap::new(),
            })),
        })
    }

    /// Apply a newly loaded limit policy without resetting buckets on every
    /// unchanged request. A real configuration change starts fresh buckets
    /// under the new limits.
    pub fn reconfigure(&self, config: AuthRateLimitConfig) -> Result<()> {
        validate_rate_limit(&config)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.config != config {
            state.config = config;
            state.buckets.clear();
        }
        Ok(())
    }

    /// Consume one request for the principal. Buckets are keyed by principal
    /// identity, so credentials that resolve to the same identity share the
    /// same budget. The named owner principal bypasses the bucket by default.
    pub fn check(&self, principal: &Principal) -> Option<u64> {
        self.check_at(principal, Instant::now())
    }

    fn check_at(&self, principal: &Principal, now: Instant) -> Option<u64> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.config.owner_unlimited
            && (principal.trusted_local_owner
                || (principal.name == OWNER_PRINCIPAL && principal.is_owner()))
        {
            return None;
        }
        let burst = f64::from(state.config.burst);
        let refill_per_second = f64::from(state.config.requests_per_minute) / 60.0;
        if !state.buckets.contains_key(&principal.name)
            && state.buckets.len() >= MAX_RATE_LIMIT_BUCKETS
            && let Some(oldest) = state
                .buckets
                .iter()
                .min_by_key(|(_, bucket)| bucket.updated_at)
                .map(|(name, _)| name.clone())
        {
            state.buckets.remove(&oldest);
        }
        let bucket = state
            .buckets
            .entry(principal.name.clone())
            .or_insert(TokenBucket {
                tokens: burst,
                updated_at: now,
            });
        let elapsed = now
            .saturating_duration_since(bucket.updated_at)
            .as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * refill_per_second).min(burst);
        bucket.updated_at = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            None
        } else {
            let wait = ((1.0 - bucket.tokens) / refill_per_second).ceil() as u64;
            Some(wait.max(1))
        }
    }
}

const MAX_RATE_LIMIT_BUCKETS: usize = 128;

fn validate_rate_limit(config: &AuthRateLimitConfig) -> Result<()> {
    anyhow::ensure!(
        (1..=MAX_RATE_LIMIT_PER_MINUTE).contains(&config.requests_per_minute),
        "auth rate limit requests_per_minute must be between 1 and {MAX_RATE_LIMIT_PER_MINUTE}"
    );
    anyhow::ensure!(
        (1..=MAX_RATE_LIMIT_BURST).contains(&config.burst),
        "auth rate limit burst must be between 1 and {MAX_RATE_LIMIT_BURST}"
    );
    Ok(())
}

fn normalize_allowed_hosts(hosts: &[String]) -> Result<HashSet<String>> {
    anyhow::ensure!(
        hosts.len() <= MAX_ALLOWED_HOSTS,
        "auth allowed_hosts exceeds the {MAX_ALLOWED_HOSTS} host safety limit"
    );
    let mut normalized = HashSet::new();
    for host in hosts {
        let normalized_host = normalize_allowed_host(host)
            .with_context(|| format!("auth allowed host {host:?} is invalid"))?;
        anyhow::ensure!(
            normalized.insert(normalized_host),
            "auth allowed_hosts entries must be unique"
        );
    }
    Ok(normalized)
}

fn normalize_allowed_host(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return None;
    }
    if let Ok(address) = value.parse::<IpAddr>() {
        return Some(address.to_string());
    }
    if value.starts_with('[')
        || value.rsplit_once(':').is_some_and(|(_, suffix)| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return normalize_authority_host(value);
    }
    normalize_dns_host(value)
}

fn normalize_authority_host(authority: &str) -> Option<String> {
    let authority = authority.trim();
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return None;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once(']')?;
        if !suffix.is_empty() {
            let port = suffix.strip_prefix(':')?;
            port.parse::<u16>().ok()?;
        }
        host.parse::<std::net::Ipv6Addr>().ok()?.to_string()
    } else {
        match authority.split_once(':') {
            Some((host, port)) if !authority[host.len() + 1..].contains(':') => {
                port.parse::<u16>().ok()?;
                host
            }
            Some(_) => return None,
            None => authority,
        }
        .to_string()
    };
    if let Ok(address) = host.parse::<IpAddr>() {
        Some(address.to_string())
    } else {
        normalize_dns_host(&host)
    }
}

fn normalize_dns_host(host: &str) -> Option<String> {
    let host = host.to_ascii_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return None;
        }
    }
    Some(host.to_string())
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "::1")
}

/// Ensure a named owner credential exists for this config installation. CLI
/// installs use a private env file; native storage uses a UUID-scoped keychain
/// entry. The secret itself is never returned or logged.
pub fn ensure_default_owner_auth(config_path: &Path, _config: &Config) -> Result<bool> {
    ensure_default_owner_auth_with(
        config_path,
        _config,
        keyring_token,
        set_keyring_token,
        clear_keyring_token,
    )
}

fn ensure_default_owner_auth_with(
    config_path: &Path,
    _stale_config: &Config,
    mut get_native_secret: impl FnMut(&str) -> Result<Option<String>>,
    mut set_native_secret: impl FnMut(&str, &str) -> Result<()>,
    mut clear_native_secret: impl FnMut(&str) -> Result<()>,
) -> Result<bool> {
    let _config_lock = lock_auth_config(config_path)?;
    let mut config = Config::load(Some(config_path))?;
    let has_owner = config
        .auth
        .tokens
        .iter()
        .any(|token| token.principal == OWNER_PRINCIPAL);
    let owner_disabled = config
        .auth
        .disabled_principals
        .iter()
        .any(|principal| principal == OWNER_PRINCIPAL);
    let native = config.desktop.secret_storage == "native";
    let migrate_managed_native_owner =
        has_owner && native && config.auth.owner_token_managed && !config.auth.owner_token_native;
    if config.auth.allow_unauthenticated_loopback
        || owner_disabled
        || (has_owner && !migrate_managed_native_owner)
    {
        return Ok(false);
    }

    let mut root = read_config_table(config_path)?;
    if !native && config.runtime.env_file.is_none() {
        // Another configuration in this folder may already keep its token in
        // the default file. A second entry would make the file unreadable.
        let path = default_env_file_path(config_path)?;
        if path.exists() {
            ensure_table(&mut root, "runtime")?
                .insert("env_file".into(), Value::String("secrets.env".into()));
            config.runtime.env_file = Some(path);
        }
    }
    if !native && config.runtime.env_file.as_deref().is_some_and(Path::exists) {
        config.load_environment()?;
    }
    let mut env_file_path = None;
    let mut previous_env_body = None;
    let mut native_entry_to_clear = None;
    let mut native_secret_to_write = None;
    let mut owner_keychain_id = None;
    let (token_value, owner_token_managed) = if native {
        let id = Uuid::new_v4().hyphenated().to_string();
        let keychain_name = owner_keychain_account(&id)?;
        let existing = get_native_secret(&keychain_name)?;
        let (value, needs_write) = match existing.filter(|value| !value.is_empty()) {
            Some(value) => (value, false),
            None => (generate_owner_token()?, true),
        };
        if needs_write {
            native_entry_to_clear = Some(keychain_name.clone());
            native_secret_to_write = Some((keychain_name, value.clone()));
        }
        owner_keychain_id = Some(id);
        (value, true)
    } else if let Some(value) = config
        .environment
        .get(OWNER_TOKEN_ENV)
        .cloned()
        .filter(|value| !value.is_empty())
    {
        (value, false)
    } else {
        let path = match config.runtime.env_file.as_ref() {
            Some(path) => path.clone(),
            None => {
                ensure_table(&mut root, "runtime")?
                    .insert("env_file".into(), Value::String("secrets.env".into()));
                default_env_file_path(config_path)?
            }
        };
        let body = if path.exists() {
            oauth_common::read_private_file(&path, "Cortana auth env file", 1024 * 1024)?
        } else {
            Vec::new()
        };
        let token = generate_owner_token()?;
        env_file_path = Some(path);
        previous_env_body = Some(body);
        (token, true)
    };

    let auth = ensure_table(&mut root, "auth")?;
    let tokens = auth
        .entry("tokens")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .context("auth tokens must be an array")?;
    if !has_owner {
        let mut owner = toml::map::Map::new();
        owner.insert("principal".into(), Value::String(OWNER_PRINCIPAL.into()));
        owner.insert("token_env".into(), Value::String(OWNER_TOKEN_ENV.into()));
        owner.insert(
            "scopes".into(),
            Value::Array(
                [QUERY_SCOPE, STATUS_SCOPE, ADMIN_SCOPE, MEMORY_SCOPE]
                    .into_iter()
                    .map(|scope| Value::String(scope.into()))
                    .collect(),
            ),
        );
        owner.insert("acl".into(), Value::Array(Vec::new()));
        tokens.push(Value::Table(owner));
    }
    auth.insert(
        "owner_token_managed".into(),
        Value::Boolean(owner_token_managed),
    );
    auth.insert("owner_token_native".into(), Value::Boolean(native));
    if let Some(id) = owner_keychain_id {
        auth.insert("owner_keychain_id".into(), Value::String(id));
    } else {
        auth.remove("owner_keychain_id");
    }

    if let Some((name, value)) = native_secret_to_write
        && let Err(error) = set_native_secret(&name, &value)
    {
        let _ = clear_native_secret(&name);
        return Err(error);
    }

    if let Some(path) = env_file_path.as_deref() {
        let mut body = previous_env_body
            .as_ref()
            .expect("generated env token has a prior file snapshot")
            .clone();
        if !body.is_empty() && !body.ends_with(b"\n") {
            body.push(b'\n');
        }
        body.extend_from_slice(format!("{OWNER_TOKEN_ENV}={token_value}\n").as_bytes());
        if let Err(error) = oauth_common::write_owner_only_file(
            path,
            &body,
            "Cortana auth env file",
            "cortana-auth-env",
        ) {
            if let Some(name) = native_entry_to_clear.as_deref() {
                let _ = clear_native_secret(name);
            }
            return Err(error);
        }
    }

    if let Err(error) = write_config_table(config_path, &root) {
        if let Some(name) = native_entry_to_clear.as_deref() {
            let _ = clear_native_secret(name);
        }
        if let (Some(path), Some(body)) = (env_file_path, previous_env_body) {
            if body.is_empty() {
                let _ = std::fs::remove_file(path);
            } else {
                let _ = oauth_common::write_owner_only_file(
                    &path,
                    &body,
                    "Cortana auth env file",
                    "cortana-auth-env-rollback",
                );
            }
        }
        return Err(error);
    }
    Ok(true)
}

fn lock_auth_config(config_path: &Path) -> Result<File> {
    oauth_common::reject_symlink(config_path)?;
    oauth_common::reject_symlink_components(config_path)?;
    let parent = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("create configuration directory {}", parent.display()))?;
    let name = config_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let lock_path = config_path.with_file_name(format!(".{name}.lock"));
    oauth_common::reject_symlink(&lock_path)?;
    oauth_common::reject_symlink_components(&lock_path)?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&lock_path)
        .with_context(|| format!("open auth config lock {}", lock_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.lock_exclusive()
        .with_context(|| format!("lock auth config {}", config_path.display()))?;
    Ok(file)
}

fn default_env_file_path(config_path: &Path) -> Result<std::path::PathBuf> {
    let parent = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let path = parent.join("secrets.env");
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn owner_keychain_account(id: &str) -> Result<String> {
    let id = Uuid::parse_str(id).context("auth.owner_keychain_id must be a UUID")?;
    Ok(format!("{OWNER_TOKEN_ENV}:{}", id.hyphenated()))
}

fn read_config_table(config_path: &Path) -> Result<toml::map::Map<String, Value>> {
    oauth_common::reject_symlink(config_path)?;
    oauth_common::reject_symlink_components(config_path)?;
    if !config_path.exists() {
        return Ok(toml::map::Map::new());
    }
    let body = std::fs::read_to_string(config_path)
        .with_context(|| format!("read auth configuration {}", config_path.display()))?;
    let value: Value = toml::from_str(&body)
        .with_context(|| format!("parse auth configuration {}", config_path.display()))?;
    value
        .as_table()
        .cloned()
        .context("auth configuration must be a TOML table")
}

fn write_config_table(config_path: &Path, root: &toml::map::Map<String, Value>) -> Result<()> {
    let body = toml::to_string_pretty(root).context("serialize auth configuration")?;
    oauth_common::write_owner_only_file(
        config_path,
        body.as_bytes(),
        "Cortana auth configuration",
        "cortana-auth-config",
    )
}

fn ensure_table<'a>(
    root: &'a mut toml::map::Map<String, Value>,
    name: &str,
) -> Result<&'a mut toml::map::Map<String, Value>> {
    root.entry(name.to_string())
        .or_insert_with(|| Value::Table(toml::map::Map::new()))
        .as_table_mut()
        .with_context(|| format!("configuration section `{name}` must be a table"))
}

fn valid_managed_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub fn validate_managed_user(user: &str) -> Result<()> {
    anyhow::ensure!(valid_managed_id(user), "invalid managed user identity");
    Ok(())
}

fn validate_gitlab_user(user: Option<&str>, identity: Option<&GitLabUserIdentity>) -> Result<()> {
    if let Some(identity) = identity {
        anyhow::ensure!(
            user.is_some() && identity.issuer == GITLAB_ISSUER && identity.user_id > 0,
            "GitLab identity requires a managed user, a supported issuer and a positive numeric ID"
        );
    }
    Ok(())
}

fn validate_managed_principal(name: &str, scopes: &[String], acl: &[String]) -> Result<()> {
    anyhow::ensure!(
        valid_managed_id(name) && name != OWNER_PRINCIPAL,
        "invalid managed principal name"
    );
    anyhow::ensure!(
        !scopes.is_empty()
            && scopes.len() <= 3
            && scopes
                .iter()
                .all(|scope| matches!(scope.as_str(), QUERY_SCOPE | STATUS_SCOPE | MEMORY_SCOPE))
            && scopes.iter().collect::<HashSet<_>>().len() == scopes.len(),
        "managed principals require distinct query, status or memory scopes"
    );
    anyhow::ensure!(
        acl.len() <= 64
            && acl.iter().all(|label| valid_managed_id(label))
            && acl.iter().collect::<HashSet<_>>().len() == acl.len(),
        "managed principals require distinct bounded ACL labels"
    );
    Ok(())
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManagedPrincipalEdit {
    Mint {
        principal: String,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        gitlab_user: Option<GitLabUserIdentity>,
        scopes: Vec<String>,
        acl: Vec<String>,
    },
    Rotate {
        principal: String,
    },
    Revoke {
        principal: String,
    },
    RevokeUser {
        user: String,
    },
}

impl ManagedPrincipalEdit {
    pub fn audit_action(&self) -> &'static str {
        match self {
            Self::Mint { .. } => "auth.principal.mint",
            Self::Rotate { .. } => "auth.principal.rotate",
            Self::Revoke { .. } => "auth.principal.revoke",
            Self::RevokeUser { .. } => "auth.principal.revoke_user",
        }
    }
}

#[derive(serde::Serialize)]
pub struct ManagedPrincipalView {
    pub principal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gitlab_user: Option<GitLabUserIdentity>,
    pub scopes: Vec<String>,
    pub acl: Vec<String>,
    pub active: bool,
}

impl ManagedPrincipalView {
    fn new(principal: String, record: &ManagedAuthPrincipal) -> Self {
        Self {
            principal,
            user: record.user.clone(),
            gitlab_user: record.gitlab_user.clone(),
            scopes: record.scopes.clone(),
            acl: record.acl.clone(),
            active: record.digest.is_some(),
        }
    }
}

pub fn managed_principals(config: &Config) -> Vec<ManagedPrincipalView> {
    config
        .auth
        .managed_principals
        .iter()
        .map(|(principal, record)| ManagedPrincipalView::new(principal.clone(), record))
        .collect()
}

#[derive(serde::Serialize)]
#[serde(untagged)]
pub enum ManagedPrincipalReceipt {
    Principal {
        #[serde(flatten)]
        principal: ManagedPrincipalView,
        #[serde(skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    User {
        user: String,
        revoked: Vec<String>,
    },
}

impl ManagedPrincipalReceipt {
    fn principal(name: String, record: &ManagedAuthPrincipal, token: Option<String>) -> Self {
        Self::Principal {
            principal: ManagedPrincipalView::new(name, record),
            token,
        }
    }
}

pub fn edit_managed_principal(
    config_path: &Path,
    edit: ManagedPrincipalEdit,
    validate_listener_policy: impl FnOnce(&AuthPolicy) -> Result<()>,
) -> Result<(AuthPolicy, ManagedPrincipalReceipt)> {
    let _lock = lock_auth_config(config_path)?;
    let mut config = Config::load(Some(config_path))?;
    config.load_environment()?;
    let records = &mut config.auth.managed_principals;
    let receipt = match edit {
        ManagedPrincipalEdit::Mint {
            principal,
            user,
            gitlab_user,
            scopes,
            acl,
        } => {
            validate_managed_principal(&principal, &scopes, &acl)?;
            if let Some(user) = &user {
                validate_managed_user(user)?;
            }
            validate_gitlab_user(user.as_deref(), gitlab_user.as_ref())?;
            anyhow::ensure!(
                !records.contains_key(&principal),
                "managed principal already exists"
            );
            let token = generate_owner_token()?;
            let digest = Some(URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())));
            let record = records
                .entry(principal.clone())
                .or_insert(ManagedAuthPrincipal {
                    digest,
                    user,
                    gitlab_user,
                    scopes,
                    acl,
                });
            ManagedPrincipalReceipt::principal(principal, record, Some(token))
        }
        ManagedPrincipalEdit::Rotate { principal } => {
            let record = records
                .get_mut(&principal)
                .filter(|record| record.digest.is_some())
                .context("active managed principal not found")?;
            let token = generate_owner_token()?;
            record.digest = Some(URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())));
            ManagedPrincipalReceipt::principal(principal, record, Some(token))
        }
        ManagedPrincipalEdit::Revoke { principal } => {
            let record = records
                .get_mut(&principal)
                .filter(|record| record.digest.is_some())
                .context("active managed principal not found")?;
            record.digest = None;
            ManagedPrincipalReceipt::principal(principal, record, None)
        }
        ManagedPrincipalEdit::RevokeUser { user } => {
            validate_managed_user(&user)?;
            let mut revoked = Vec::new();
            for (name, record) in records {
                if record.user.as_ref() == Some(&user) && record.digest.take().is_some() {
                    revoked.push(name.clone());
                }
            }
            ManagedPrincipalReceipt::User { user, revoked }
        }
    };
    let policy = AuthPolicy::from_config_file_preferred(&config)?;
    validate_listener_policy(&policy)?;
    let mut root = read_config_table(config_path)?;
    ensure_table(&mut root, "auth")?.insert(
        "managed_principals".into(),
        Value::try_from(&config.auth.managed_principals)?,
    );
    write_config_table(config_path, &root)?;
    Ok((policy, receipt))
}

fn generate_owner_token() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).context("generate owner bearer token")?;
    let token = URL_SAFE_NO_PAD.encode(bytes);
    bytes.zeroize();
    Ok(token)
}

pub fn provider_secret(config: &Config, name: &str) -> Result<Option<String>> {
    provider_secret_with_reader(config, name, keyring_token)
}

pub fn local_owner_token(config: &Config) -> Result<String> {
    let owner = config
        .auth
        .tokens
        .iter()
        .find(|token| token.principal == OWNER_PRINCIPAL)
        .context("Cortana owner credential is not configured")?;
    if config.auth.owner_token_native {
        let id = config
            .auth
            .owner_keychain_id
            .as_deref()
            .context("native owner keychain ID is missing")?;
        return keyring_token(&owner_keychain_account(id)?)?
            .context("Cortana owner token is missing");
    }
    provider_secret(config, &owner.token_env)?.context("Cortana owner token is missing")
}

fn provider_secret_with_reader(
    config: &Config,
    name: &str,
    read_native: impl Fn(&str) -> Result<Option<String>>,
) -> Result<Option<String>> {
    anyhow::ensure!(
        !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && name
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_'),
        "provider credential reference is invalid"
    );
    match config.desktop.secret_storage.as_str() {
        "native" => read_native(name),
        "file" => Ok(config.environment_value(name)),
        _ => anyhow::bail!("provider secret storage must be file or native"),
    }
}

/// A native owner credential could not be read (timeout, denied prompt or a
/// locked keychain). An owner token passed explicitly in this process's
/// environment is used instead, with a warning; the private env file is still
/// never consulted. Otherwise the error says how to recover.
fn owner_token_after_keychain_failure(
    error: anyhow::Error,
    process_value: Option<String>,
) -> Result<String> {
    if let Some(value) = process_value.filter(|value| !value.is_empty()) {
        tracing::warn!(
            error = %error,
            "owner token unavailable from the OS keychain; using {OWNER_TOKEN_ENV} from the process environment"
        );
        return Ok(value);
    }
    Err(error.context(format!(
        "could not read the owner token from the OS keychain. Allow the keychain \
         prompt and start again, or pass the owner token in {OWNER_TOKEN_ENV} for \
         this process. Headless installs can keep it in the private env file \
         instead: set auth.owner_token_native = false and put {OWNER_TOKEN_ENV} \
         in runtime.env_file"
    )))
}

fn keychain_timeout() -> Duration {
    keychain_timeout_from(std::env::var(KEYCHAIN_TIMEOUT_ENV).ok().as_deref())
}

fn keychain_timeout_from(value: Option<&str>) -> Duration {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .map_or(DEFAULT_KEYCHAIN_TIMEOUT, |timeout| {
            timeout.min(MAX_KEYCHAIN_TIMEOUT)
        })
}

/// Run one keychain call on its own thread and stop waiting after `timeout`.
/// The OS call cannot be cancelled, so a call stuck on a prompt is left to
/// finish (or not) in the background while the caller gets an error.
fn bounded_keychain_call<T: Send + 'static>(
    action: &'static str,
    timeout: Duration,
    call: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("cortana-keychain".into())
        .spawn(move || {
            let _ = sender.send(call());
        })
        .context("start the keychain call")?;
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(anyhow!(
            "{action} Desktop keychain credential: no answer within {}s (an OS \
             access prompt may be waiting; set {KEYCHAIN_TIMEOUT_ENV} to wait longer)",
            timeout.as_secs()
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(anyhow!(
            "{action} Desktop keychain credential: the call stopped"
        )),
    }
}

fn keyring_token(name: &str) -> Result<Option<String>> {
    let name = name.to_owned();
    bounded_keychain_call("read", keychain_timeout(), move || {
        let entry = Entry::new(KEYRING_SERVICE_NAME, &name)
            .map_err(|error| anyhow!("open Desktop keychain credential: {error}"))?;
        match entry.get_password() {
            Ok(value) if !value.is_empty() => Ok(Some(value)),
            Ok(_) | Err(KeyringError::NoEntry) => Ok(None),
            Err(error) => Err(anyhow!("read Desktop keychain credential: {error}")),
        }
    })
}

fn set_keyring_token(name: &str, value: &str) -> Result<()> {
    let name = name.to_owned();
    let value = zeroize::Zeroizing::new(value.to_owned());
    bounded_keychain_call("write", keychain_timeout(), move || {
        Entry::new(KEYRING_SERVICE_NAME, &name)
            .map_err(|error| anyhow!("open Desktop keychain credential: {error}"))?
            .set_password(&value)
            .map_err(|error| anyhow!("write Desktop keychain credential: {error}"))
    })
}

fn clear_keyring_token(name: &str) -> Result<()> {
    let name = name.to_owned();
    bounded_keychain_call("remove", keychain_timeout(), move || {
        let entry = Entry::new(KEYRING_SERVICE_NAME, &name)
            .map_err(|error| anyhow!("open Desktop keychain credential: {error}"))?;
        match entry.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(error) => Err(anyhow!("remove Desktop keychain credential: {error}")),
        }
    })
}

pub fn acl_allows(document_acl: &[String], principal_acl: &[String]) -> bool {
    document_acl.is_empty()
        || principal_acl.iter().any(|label| label == "*")
        || document_acl
            .iter()
            .any(|required| principal_acl.iter().any(|label| label == required))
}

fn constant_time_eq(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AuthRateLimitConfig, AuthTokenConfig};

    fn write_config_fixture(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().expect("config parent"))
            .expect("create config directory");
        std::fs::write(path, body).expect("write config fixture");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .expect("secure config fixture");
        }
    }

    fn ensure_owner_with_fake_keychain(
        config_path: &Path,
        keychain: Arc<Mutex<HashMap<String, String>>>,
    ) -> Result<bool> {
        let reader = keychain.clone();
        let writer = keychain.clone();
        ensure_default_owner_auth_with(
            config_path,
            &Config::default(),
            move |name| {
                Ok(reader
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(name)
                    .cloned())
            },
            move |name, value| {
                writer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(name.into(), value.into());
                Ok(())
            },
            move |name| {
                keychain
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(name);
                Ok(())
            },
        )
    }

    #[test]
    fn acl_requires_an_intersection_unless_document_is_public_or_principal_is_owner() {
        assert!(acl_allows(&[], &[]));
        assert!(acl_allows(&["work".into()], &["*".into()]));
        assert!(acl_allows(&["work".into()], &["work".into()]));
        assert!(!acl_allows(&["personal".into()], &["work".into()]));
    }

    #[test]
    fn configured_tokens_require_valid_unique_principals_scopes_and_values() {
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

        let policy = AuthPolicy::from_config(&config).expect("valid policy");
        let principal = policy.authenticate("work-secret").expect("principal");
        assert_eq!(principal.name, "work-agent");
        assert!(principal.has_scope(QUERY_SCOPE));
        assert!(!principal.has_scope(ADMIN_SCOPE));
        assert!(!principal.is_owner());
        assert_eq!(principal.acl_labels(), vec!["work"]);
        assert!(policy.authenticate("wrong-secret").is_none());

        config.auth.tokens[0].scopes = vec!["unknown".into()];
        assert!(AuthPolicy::from_config(&config).is_err());

        config.auth.tokens[0].scopes = vec![QUERY_SCOPE.into()];
        config.auth.tokens.push(config.auth.tokens[0].clone());
        assert!(AuthPolicy::from_config(&config).is_err());

        config.auth.tokens.pop();
        config.auth.tokens[0].scopes = vec![ADMIN_SCOPE.into()];
        let owner = AuthPolicy::from_config(&config)
            .expect("admin policy")
            .authenticate("work-secret")
            .expect("admin principal");
        assert!(owner.is_owner());

        let wildcard_named = Principal {
            name: "wildcard-agent".into(),
            user: None,
            gitlab_user: None,
            active_gitlab_acls: Arc::default(),
            scopes: vec![QUERY_SCOPE.to_string()].into_iter().collect(),
            acl: vec!["*".to_string()].into_iter().collect(),
            trusted_local_owner: false,
        };
        assert!(!wildcard_named.is_owner());
        assert_eq!(wildcard_named.visible_acl(), vec!["*".to_string()]);
    }

    #[test]
    fn configured_token_acl_rejects_reserved_wildcard_label() {
        let mut config = Config::default();
        config
            .environment
            .insert("WORK_TOKEN".into(), "work-secret".into());
        config.auth.tokens = vec![AuthTokenConfig {
            principal: "work-agent".into(),
            token_env: "WORK_TOKEN".into(),
            scopes: vec![QUERY_SCOPE.into()],
            acl: vec!["*".into()],
        }];

        assert!(AuthPolicy::from_config(&config).is_err());
    }

    #[test]
    fn bearer_values_must_be_unique_across_named_tokens() {
        let mut config = Config::default();
        config
            .environment
            .insert("WORK_TOKEN".into(), "same-secret".into());
        config
            .environment
            .insert("ADMIN_TOKEN".into(), "same-secret".into());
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
                scopes: vec![ADMIN_SCOPE.into()],
                acl: Vec::new(),
            },
        ];

        assert!(AuthPolicy::from_config(&config).is_err());
    }

    #[test]
    fn configured_principals_fail_closed_on_expiry_and_emergency_disable() {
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
        config
            .auth
            .principal_expiry
            .insert("work-agent".into(), "2030-01-01T00:00:00Z".into());

        let policy = AuthPolicy::from_config(&config).expect("expiring policy");
        assert!(
            policy
                .authenticate_at("work-secret", "2029-12-31T23:59:59Z")
                .unwrap()
                .is_some()
        );
        assert!(
            policy
                .authenticate_at("work-secret", "2030-01-01T00:00:00Z")
                .unwrap()
                .is_none()
        );

        config.auth.disabled_principals.push("work-agent".into());
        config.environment.remove("WORK_TOKEN");
        let disabled = AuthPolicy::from_config(&config).expect("disabled policy");
        assert!(disabled.authenticate("work-secret").is_none());
        assert!(
            disabled.requires_token(),
            "disabling every principal must deny, not fall back to tokenless access"
        );
        assert!(!AuthPolicy::default().requires_token());
    }

    #[test]
    fn host_policy_accepts_only_the_loopback_aliases_or_configured_remote_hosts() {
        let mut config = Config::default();
        config.auth.allowed_hosts = vec!["docs.example.test".into(), "2001:db8::1".into()];
        let policy = AuthPolicy::from_config(&config).expect("valid host policy");

        for authority in ["localhost", "localhost:7331", "127.0.0.1:7331", "[::1]"] {
            assert!(policy.allows_host(authority, false), "{authority}");
        }
        assert!(!policy.allows_host("localhost", true));
        assert!(!policy.allows_host("docs.example.test", false));
        assert!(!policy.allows_host("[2001:db8::1]", false));
        assert!(policy.allows_host("docs.example.test:8443", true));
        assert!(policy.allows_host("DOCS.EXAMPLE.TEST", true));
        assert!(policy.allows_host("[2001:db8::1]:8443", true));
        for authority in [
            "127.0.0.2",
            "localhost.example.test",
            "user@docs.example.test",
            "docs.example.test/path",
            "[::1]:bad",
            "",
        ] {
            assert!(!policy.allows_host(authority, false), "{authority}");
        }
    }

    #[test]
    fn native_auth_reads_are_injected_and_never_fall_back_to_the_env_file() {
        let mut config = Config::default();
        config.desktop.secret_storage = "native".into();
        config
            .environment
            .insert("OWNER_TOKEN".into(), "must-not-be-used".into());
        config.auth.tokens.push(AuthTokenConfig {
            principal: OWNER_PRINCIPAL.into(),
            token_env: "OWNER_TOKEN".into(),
            scopes: vec![ADMIN_SCOPE.into()],
            acl: Vec::new(),
        });

        let missing = AuthPolicy::from_config_with_secret_reader(&config, true, |_| Ok(None));
        assert!(missing.is_err(), "missing keychain values must fail closed");
        let policy = AuthPolicy::from_config_with_secret_reader(&config, true, |name| {
            assert_eq!(name, "OWNER_TOKEN");
            Ok(Some("keychain-token".into()))
        })
        .expect("injected native credential");
        assert!(policy.authenticate("keychain-token").is_some());
        assert!(policy.authenticate("must-not-be-used").is_none());
    }

    #[test]
    fn keychain_calls_stop_waiting_after_the_timeout() {
        let (release, blocked) = mpsc::channel::<()>();
        let started = Instant::now();
        let error = bounded_keychain_call("read", Duration::from_millis(50), move || {
            // Stands in for a macOS access prompt nobody answers.
            let _ = blocked.recv();
            Ok(Some("late".to_string()))
        })
        .expect_err("a blocked keychain call must time out");
        assert!(started.elapsed() < Duration::from_secs(5));
        let message = format!("{error:#}");
        assert!(message.contains("no answer within"), "{message}");
        assert!(message.contains(KEYCHAIN_TIMEOUT_ENV), "{message}");
        drop(release);

        let value = bounded_keychain_call("read", Duration::from_secs(5), || {
            Ok(Some("ready".to_string()))
        })
        .expect("a prompt-free call answers");
        assert_eq!(value.as_deref(), Some("ready"));
    }

    #[test]
    fn keychain_timeout_is_configurable_and_bounded() {
        assert_eq!(keychain_timeout_from(None), DEFAULT_KEYCHAIN_TIMEOUT);
        assert_eq!(keychain_timeout_from(Some("3")), Duration::from_secs(3));
        assert_eq!(keychain_timeout_from(Some("0")), DEFAULT_KEYCHAIN_TIMEOUT);
        assert_eq!(
            keychain_timeout_from(Some("soon")),
            DEFAULT_KEYCHAIN_TIMEOUT
        );
        assert_eq!(keychain_timeout_from(Some("86400")), MAX_KEYCHAIN_TIMEOUT);
    }

    #[test]
    fn unreadable_native_owner_uses_only_an_explicit_process_token() {
        let mut config = Config::default();
        config.auth.owner_token_native = true;
        config.auth.owner_keychain_id = Some("33333333-3333-4333-8333-333333333333".into());
        config
            .environment
            .insert(OWNER_TOKEN_ENV.into(), "env-file-token".into());
        config.auth.tokens.push(AuthTokenConfig {
            principal: OWNER_PRINCIPAL.into(),
            token_env: OWNER_TOKEN_ENV.into(),
            scopes: vec![ADMIN_SCOPE.into()],
            acl: Vec::new(),
        });
        let timed_out = |_: &str| Err(anyhow!("read Desktop keychain credential: no answer"));

        let error = AuthPolicy::from_config_with_secret_sources(&config, true, timed_out, |_| None)
            .err()
            .expect("no keychain and no process token must fail");
        let message = format!("{error:#}");
        assert!(message.contains("Allow the keychain prompt"), "{message}");
        assert!(message.contains(OWNER_TOKEN_ENV), "{message}");
        assert!(message.contains("owner_token_native = false"), "{message}");

        let policy =
            AuthPolicy::from_config_with_secret_sources(&config, true, timed_out, |name| {
                assert_eq!(name, OWNER_TOKEN_ENV);
                Some("process-token".into())
            })
            .expect("explicit process token");
        assert!(policy.authenticate("process-token").is_some());
        assert!(policy.authenticate("env-file-token").is_none());

        // An empty process value is not a credential.
        assert!(
            AuthPolicy::from_config_with_secret_sources(&config, true, timed_out, |_| Some(
                String::new()
            ))
            .is_err()
        );
    }

    #[test]
    fn owner_keychain_identity_is_per_install_and_file_values_never_fall_back() {
        let mut config = Config::default();
        config.auth.owner_token_native = true;
        config.auth.owner_keychain_id = Some("11111111-1111-4111-8111-111111111111".into());
        config
            .environment
            .insert(OWNER_TOKEN_ENV.into(), "file-owner-token".into());
        config.auth.tokens.push(AuthTokenConfig {
            principal: OWNER_PRINCIPAL.into(),
            token_env: OWNER_TOKEN_ENV.into(),
            scopes: vec![ADMIN_SCOPE.into()],
            acl: Vec::new(),
        });

        let policy = AuthPolicy::from_config_with_secret_reader(&config, true, |name| {
            assert_eq!(
                name,
                "CORTANA_OWNER_TOKEN:11111111-1111-4111-8111-111111111111"
            );
            Ok(Some("first-install-token".into()))
        })
        .expect("first install policy");
        assert!(policy.authenticate("first-install-token").is_some());
        assert!(policy.authenticate("file-owner-token").is_none());

        config.auth.owner_keychain_id = Some("22222222-2222-4222-8222-222222222222".into());
        let second = AuthPolicy::from_config_with_secret_reader(&config, true, |name| {
            assert_eq!(
                name,
                "CORTANA_OWNER_TOKEN:22222222-2222-4222-8222-222222222222"
            );
            Ok(Some("second-install-token".into()))
        })
        .expect("second install policy");
        assert!(second.authenticate("second-install-token").is_some());
        assert!(second.authenticate("first-install-token").is_none());

        config.auth.owner_keychain_id = None;
        assert!(AuthPolicy::from_config_with_secret_reader(&config, true, |_| Ok(None)).is_err());
    }

    #[test]
    fn principal_rate_buckets_are_isolated_and_owner_bypass_is_configurable() {
        let config = AuthRateLimitConfig {
            requests_per_minute: 60,
            burst: 2,
            owner_unlimited: true,
        };
        let limiter = PrincipalRateLimiter::new(config.clone()).expect("limiter");
        let principal = |name: &str, owner: bool| Principal {
            name: name.into(),
            user: None,
            gitlab_user: None,
            active_gitlab_acls: Arc::default(),
            scopes: if owner {
                [ADMIN_SCOPE.to_string()].into_iter().collect()
            } else {
                [QUERY_SCOPE.to_string()].into_iter().collect()
            },
            acl: HashSet::new(),
            trusted_local_owner: false,
        };
        let agent_a = principal("agent-a", false);
        let agent_b = principal("agent-b", false);
        let admin_agent = principal("admin-agent", true);
        let now = Instant::now();
        assert_eq!(limiter.check_at(&agent_a, now), None);
        assert_eq!(limiter.check_at(&agent_a, now), None);
        assert_eq!(limiter.check_at(&agent_a, now), Some(1));
        assert_eq!(limiter.check_at(&agent_b, now), None);
        assert_eq!(limiter.check_at(&admin_agent, now), None);
        assert_eq!(limiter.check_at(&admin_agent, now), None);
        assert_eq!(limiter.check_at(&admin_agent, now), Some(1));
        let local_mcp = Principal::local("local-mcp");
        for _ in 0..10_000 {
            assert_eq!(limiter.check_at(&local_mcp, now), None);
        }
        let configured_admin_named_local_mcp = Principal {
            name: "local-mcp".into(),
            user: None,
            gitlab_user: None,
            active_gitlab_acls: Arc::default(),
            scopes: [ADMIN_SCOPE.to_string()].into_iter().collect(),
            acl: HashSet::new(),
            trusted_local_owner: false,
        };
        assert_eq!(
            limiter.check_at(&configured_admin_named_local_mcp, now),
            None
        );
        assert_eq!(
            limiter.check_at(&configured_admin_named_local_mcp, now),
            None
        );
        assert_eq!(
            limiter.check_at(&configured_admin_named_local_mcp, now),
            Some(1)
        );
        let owner_without_admin = principal(OWNER_PRINCIPAL, false);
        assert_eq!(limiter.check_at(&owner_without_admin, now), None);
        assert_eq!(limiter.check_at(&owner_without_admin, now), None);
        assert_eq!(limiter.check_at(&owner_without_admin, now), Some(1));
        let owner = principal(OWNER_PRINCIPAL, true);
        for _ in 0..10_000 {
            assert_eq!(limiter.check_at(&owner, now), None);
        }

        let limited_owner = PrincipalRateLimiter::new(AuthRateLimitConfig {
            owner_unlimited: false,
            ..config
        })
        .expect("limited owner policy");
        let limited_local = PrincipalRateLimiter::new(AuthRateLimitConfig {
            requests_per_minute: 60,
            burst: 2,
            owner_unlimited: false,
        })
        .expect("limited local policy");
        assert_eq!(limited_local.check_at(&local_mcp, now), None);
        assert_eq!(limited_local.check_at(&local_mcp, now), None);
        assert_eq!(limited_local.check_at(&local_mcp, now), Some(1));
        assert_eq!(limited_owner.check_at(&owner, now), None);
        assert_eq!(limited_owner.check_at(&owner, now), None);
        assert_eq!(limited_owner.check_at(&owner, now), Some(1));
    }

    #[cfg(unix)]
    #[test]
    fn cli_owner_bootstrap_migrates_to_a_private_default_env_file() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary directory");
        let config_path = directory.path().join("config/config.toml");
        let config = Config::default();

        assert!(ensure_default_owner_auth(&config_path, &config).expect("owner bootstrap"));
        let mut migrated = Config::load(Some(&config_path)).expect("migrated config");
        migrated.load_environment().expect("migrated environment");
        let secret_path = migrated
            .runtime
            .env_file
            .as_deref()
            .expect("env file configured");
        assert_eq!(
            std::fs::metadata(secret_path)
                .expect("secret file metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let owner = migrated
            .auth
            .tokens
            .iter()
            .find(|token| token.principal == OWNER_PRINCIPAL)
            .expect("owner auth entry");
        assert_eq!(owner.token_env, OWNER_TOKEN_ENV);
        assert!(owner.scopes.iter().any(|scope| scope == ADMIN_SCOPE));
        assert!(!migrated.auth.owner_token_native);
        assert!(migrated.auth.owner_token_managed);
        let token = migrated
            .environment
            .get(OWNER_TOKEN_ENV)
            .expect("generated owner token");
        assert_eq!(token.len(), 43);
        assert!(
            AuthPolicy::from_config_file_preferred(&migrated)
                .expect("auth policy")
                .authenticate(token)
                .is_some()
        );
        assert_eq!(
            std::fs::metadata(&config_path)
                .expect("config metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(!ensure_default_owner_auth(&config_path, &migrated).expect("idempotent"));
    }

    #[test]
    fn a_second_config_in_the_folder_shares_the_owner_token_already_there() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let first = directory.path().join("config.toml");
        let second = directory.path().join("work.toml");
        let env = directory.path().join("secrets.env");
        for path in [&first, &second] {
            std::fs::write(path, toml::to_string(&Config::default()).expect("config"))
                .expect("write config");
            ensure_default_owner_auth(path, &Config::default()).expect("owner bootstrap");
        }

        let body = std::fs::read_to_string(&env).expect("environment file");
        assert_eq!(body.matches(OWNER_TOKEN_ENV).count(), 1, "one owner token");
        for path in [&first, &second] {
            let mut config = Config::load(Some(path)).expect("config");
            config.load_environment().expect("environment file loads");
            assert!(config.environment.contains_key(OWNER_TOKEN_ENV));
        }
    }

    #[test]
    fn owner_bootstrap_rechecks_current_config_under_the_desktop_lock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let directory = tempfile::tempdir().expect("temporary directory");
        let config_path = directory.path().join("config/config.toml");
        let held_lock = lock_auth_config(&config_path).expect("hold shared config lock");
        let worker_path = config_path.clone();
        let stale = Config::default();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            started_tx.send(()).expect("signal bootstrap start");
            let result = ensure_default_owner_auth_with(
                &worker_path,
                &stale,
                |_| Ok(None),
                |_, _| Ok(()),
                |_| Ok(()),
            );
            done_tx.send(result).expect("signal bootstrap completion");
        });
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("bootstrap started");
        assert!(
            done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "bootstrap must wait for the shared Desktop config lock"
        );

        let concurrent_settings = "[memory]\ndefault_confidence = 0.73\n\n[auth]\nallow_unauthenticated_loopback = true\n";
        write_config_fixture(&config_path, concurrent_settings);
        drop(held_lock);

        assert!(
            !done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("bootstrap completion")
                .expect("bootstrap result")
        );
        worker.join().expect("bootstrap thread");
        assert_eq!(
            std::fs::read_to_string(&config_path).expect("read current config"),
            concurrent_settings,
            "stale startup data must not overwrite the concurrent settings update"
        );
        assert!(!config_path.with_file_name("secrets.env").exists());
    }

    #[test]
    fn concurrent_owner_bootstraps_write_one_private_token_and_one_owner_row() {
        use std::sync::{Arc, Barrier};

        let directory = tempfile::tempdir().expect("temporary directory");
        let config_path = directory.path().join("config/config.toml");
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let path = config_path.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                ensure_default_owner_auth_with(
                    &path,
                    &Config::default(),
                    |_| Ok(None),
                    |_, _| Ok(()),
                    |_| Ok(()),
                )
                .expect("owner bootstrap")
            }));
        }
        barrier.wait();
        let results = workers
            .into_iter()
            .map(|worker| worker.join().expect("bootstrap worker"))
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|changed| **changed).count(), 1);

        let mut config = Config::load(Some(&config_path)).expect("final config");
        config.load_environment().expect("final environment");
        assert_eq!(
            config
                .auth
                .tokens
                .iter()
                .filter(|token| token.principal == OWNER_PRINCIPAL)
                .count(),
            1
        );
        let token = config
            .environment
            .get(OWNER_TOKEN_ENV)
            .expect("single generated owner token");
        assert_eq!(token.len(), 43);
        assert!(
            AuthPolicy::from_config(&config)
                .expect("final policy")
                .authenticate(token)
                .is_some()
        );
    }

    #[test]
    fn native_owner_bootstrap_uses_distinct_install_keychain_entries() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let directory = tempfile::tempdir().expect("temporary directory");
        let first_path = directory.path().join("first/config.toml");
        let second_path = directory.path().join("second/config.toml");
        write_config_fixture(&first_path, "[desktop]\nsecret_storage = \"native\"\n");
        write_config_fixture(&second_path, "[desktop]\nsecret_storage = \"native\"\n");
        let keychain = Arc::new(Mutex::new(HashMap::new()));
        assert!(ensure_owner_with_fake_keychain(&first_path, keychain.clone()).expect("first"));
        assert!(ensure_owner_with_fake_keychain(&second_path, keychain.clone()).expect("second"));

        let first = Config::load(Some(&first_path)).expect("first config");
        let second = Config::load(Some(&second_path)).expect("second config");
        assert!(first.auth.owner_token_native);
        assert!(second.auth.owner_token_native);
        let first_id = first
            .auth
            .owner_keychain_id
            .as_deref()
            .expect("first keychain id");
        let second_id = second
            .auth
            .owner_keychain_id
            .as_deref()
            .expect("second keychain id");
        assert_ne!(first_id, second_id);
        let first_account = owner_keychain_account(first_id).expect("first account");
        let second_account = owner_keychain_account(second_id).expect("second account");
        let credentials = keychain
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let first_token = credentials.get(&first_account).expect("first credential");
        let second_token = credentials.get(&second_account).expect("second credential");
        assert_ne!(first_token, second_token);
        assert_eq!(credentials.len(), 2);
        assert!(!first_path.with_file_name("secrets.env").exists());
        assert!(!second_path.with_file_name("secrets.env").exists());

        let first_policy = AuthPolicy::from_config_with_secret_reader(&first, true, |name| {
            assert_eq!(name, first_account);
            Ok(credentials.get(name).cloned())
        })
        .expect("first keychain policy");
        let second_policy = AuthPolicy::from_config_with_secret_reader(&second, true, |name| {
            assert_eq!(name, second_account);
            Ok(credentials.get(name).cloned())
        })
        .expect("second keychain policy");
        assert!(first_policy.authenticate(first_token).is_some());
        assert!(second_policy.authenticate(second_token).is_some());
        assert!(first_policy.authenticate(second_token).is_none());
        assert!(second_policy.authenticate(first_token).is_none());
    }

    #[test]
    fn managed_legacy_native_owner_migrates_to_a_scoped_entry_without_touching_shared_secret() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let directory = tempfile::tempdir().expect("temporary directory");
        let config_path = directory.path().join("config.toml");
        write_config_fixture(
            &config_path,
            "[desktop]\nsecret_storage = \"native\"\n\n[auth]\nowner_token_managed = true\n\n[[auth.tokens]]\nprincipal = \"owner\"\ntoken_env = \"CORTANA_OWNER_TOKEN\"\nscopes = [\"query\", \"status\", \"admin\", \"memory\"]\n",
        );
        let old_shared = "old-shared-generated-secret";
        let keychain = Arc::new(Mutex::new(HashMap::from([(
            OWNER_TOKEN_ENV.to_string(),
            old_shared.to_string(),
        )])));
        assert!(
            ensure_owner_with_fake_keychain(&config_path, keychain.clone()).expect("migration")
        );

        let config = Config::load(Some(&config_path)).expect("migrated config");
        assert!(config.auth.owner_token_native);
        assert!(config.auth.owner_token_managed);
        let id = config
            .auth
            .owner_keychain_id
            .as_deref()
            .expect("per-install id");
        let scoped_account = owner_keychain_account(id).expect("per-install keychain account");
        let credentials = keychain
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let token = credentials.get(&scoped_account).expect("scoped token");
        assert_ne!(token, old_shared);
        assert_eq!(
            credentials.get(OWNER_TOKEN_ENV).map(String::as_str),
            Some(old_shared)
        );
    }

    #[test]
    fn provider_secrets_honor_native_storage_without_plaintext_fallback() {
        let mut config = Config::default();
        let name = format!("CORTANA_PROVIDER_TEST_{}", uuid::Uuid::new_v4().simple());
        config
            .environment
            .insert(name.clone(), "stale-file-value".into());
        config.desktop.secret_storage = "native".into();
        assert_eq!(
            provider_secret_with_reader(&config, &name, |_| Ok(None)).unwrap(),
            None
        );
        assert!(
            provider_secret_with_reader(&config, &name, |_| Err(anyhow!(
                "synthetic unavailable vault"
            )))
            .is_err()
        );
        assert_eq!(
            provider_secret_with_reader(&config, &name, |_| Ok(Some(
                "current-native-value".into()
            )))
            .unwrap()
            .as_deref(),
            Some("current-native-value")
        );
        config.desktop.secret_storage = "file".into();
        assert_eq!(
            provider_secret_with_reader(&config, &name, |_| panic!(
                "file-backed provider must not read the vault"
            ))
            .unwrap()
            .as_deref(),
            Some("stale-file-value")
        );
        assert!(
            provider_secret_with_reader(&config, "INVALID=NAME", |_| panic!("invalid name"))
                .is_err()
        );
        config.desktop.secret_storage = "unknown".into();
        assert!(
            provider_secret_with_reader(&config, &name, |_| panic!("invalid backend")).is_err()
        );
    }

    #[test]
    fn revoked_managed_principals_do_not_use_up_the_principal_limit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, "").unwrap();
        let mint = |principal: String| {
            edit_managed_principal(
                &path,
                ManagedPrincipalEdit::Mint {
                    principal,
                    user: None,
                    gitlab_user: None,
                    scopes: vec![QUERY_SCOPE.into()],
                    acl: Vec::new(),
                },
                |_| Ok(()),
            )
        };
        for index in 0..MAX_AUTH_PRINCIPALS {
            mint(format!("agent-{index}")).unwrap();
        }
        assert!(mint("one-too-many".into()).is_err());
        edit_managed_principal(
            &path,
            ManagedPrincipalEdit::Revoke {
                principal: "agent-0".into(),
            },
            |_| Ok(()),
        )
        .unwrap();
        mint("replacement".into()).expect("a revoked principal frees its place");
    }
}
