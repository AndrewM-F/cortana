//! Shared primitives for browser OAuth authorization flows.
//!
//! Google and Discord authorization share the same security-critical
//! building blocks: a random loopback HTTP listener that accepts only the
//! exact state-verified callback, byte-bounded response reading, and
//! owner-only token file writes that reject symlinks and group-readable
//! inputs. Keeping them in one module means the hardened implementation is
//! reviewed and tested once instead of being duplicated per provider.
//!
//! Slack, GitHub, and the source status checks reuse the same file,
//! path, and token-request helpers so every provider applies the strictest
//! variant (symlink rejection on every component, owner-only mode, bounded
//! reads through the opened handle, lowercase source names).
//!
//! Every function takes a human-readable `provider` or `label` argument so
//! errors keep naming the provider that failed without embedding any
//! credential value.

use crate::config::{Config, SourceConfig};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use reqwest::{Client, Response, Url, redirect::Policy};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use uuid::Uuid;

pub const MAX_CLIENT_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;
pub const MAX_CALLBACK_BYTES: usize = 8 * 1024;
pub const MAX_CALLBACK_CONNECTIONS: usize = 20;
pub const MAX_TOKEN_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_CREDENTIAL_BYTES: usize = 16 * 1024;
pub const MAX_CLIENT_ID_BYTES: usize = 2048;
pub const MAX_CLIENT_SECRET_BYTES: usize = 4096;
pub const TOKEN_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
pub const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
/// How long one loopback connection may take to deliver its request line
/// and headers before it is dropped and the listener keeps waiting.
pub const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Return a new 64-character random secret for OAuth state or PKCE verifier.
pub fn random_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Longest token lifetime accepted from a provider's `expires_in` (ten
/// years). Anything larger is a malformed response, not a real lifetime.
pub const MAX_TOKEN_LIFETIME_SECONDS: u64 = 10 * 365 * 24 * 60 * 60;

/// RFC 3339 expiry `seconds` from now for a server-supplied `expires_in`.
/// `chrono::Duration::seconds` panics on out-of-range input, so the value is
/// bounded and converted with checked arithmetic; an out-of-range lifetime
/// fails closed instead of crashing or wrapping.
pub fn expiry_after_seconds(seconds: u64, provider: &str) -> Result<String> {
    expiry_from(chrono::Utc::now(), seconds, provider)
}

fn expiry_from(now: chrono::DateTime<chrono::Utc>, seconds: u64, provider: &str) -> Result<String> {
    let expiry = (seconds <= MAX_TOKEN_LIFETIME_SECONDS)
        .then(|| i64::try_from(seconds).ok())
        .flatten()
        .and_then(chrono::TimeDelta::try_seconds)
        .and_then(|lifetime| now.checked_add_signed(lifetime))
        .with_context(|| format!("{provider} token expires_in is out of range"))?;
    Ok(expiry.to_rfc3339())
}

pub fn validate_credential(label: &str, value: &str, maximum_bytes: usize) -> Result<()> {
    anyhow::ensure!(
        !value.is_empty()
            && value.len() <= maximum_bytes
            && !value.contains(['\0', '\n', '\r'])
            && value.trim() == value,
        "{label} is invalid"
    );
    Ok(())
}

/// A bearer access token must additionally contain no whitespace or control
/// characters anywhere (RFC 6750 `b64token`), on top of
/// [`validate_credential`].
pub fn validate_bearer_token(label: &str, value: &str, maximum_bytes: usize) -> Result<()> {
    validate_credential(label, value, maximum_bytes)?;
    anyhow::ensure!(
        !value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace()),
        "{label} contains whitespace or control characters"
    );
    Ok(())
}

/// Configured source names follow the config contract: 1-64 lowercase
/// letters, digits, `-` or `_`, starting with a letter or digit. Every OAuth
/// entry point validates the operator-selected name the same way.
pub fn validate_source_name(value: &str) -> Result<()> {
    anyhow::ensure!(
        !value.is_empty()
            && value.len() <= 64
            && value.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || matches!(character, '-' | '_')
            })
            && value.chars().next().is_some_and(
                |character| character.is_ascii_lowercase() || character.is_ascii_digit()
            ),
        "source name is invalid"
    );
    Ok(())
}

/// Find the configured source `selected` of kind accepted by `is_kind`.
pub fn configured_source<'a>(
    config: &'a Config,
    selected: &str,
    provider: &str,
    is_kind: impl Fn(&str) -> bool,
) -> Result<&'a SourceConfig> {
    validate_source_name(selected)?;
    let source = config
        .sources
        .iter()
        .find(|source| source.name == selected)
        .with_context(|| format!("configured source {selected} was not found"))?;
    anyhow::ensure!(
        is_kind(&source.kind),
        "source {} is not a {provider} connector",
        source.name
    );
    Ok(source)
}

/// A credential path must be absolute, at least two levels below the
/// filesystem root, and free of `.`/`..` components.
pub fn is_secure_path_shape(path: &Path) -> bool {
    path.is_absolute()
        && path
            .parent()
            .is_some_and(|parent| parent.parent().is_some())
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
}

/// Return the configured credential path or explain what is missing.
pub fn required_secure_path<'a>(
    provider: &str,
    source: &SourceConfig,
    value: Option<&'a PathBuf>,
    label: &str,
) -> Result<&'a Path> {
    let path = value
        .map(PathBuf::as_path)
        .with_context(|| format!("{provider} source {} requires {label} path", source.name))?;
    anyhow::ensure!(
        is_secure_path_shape(path),
        "{provider} source {} {label} path must be absolute and outside the filesystem root",
        source.name
    );
    Ok(path)
}

/// The explicit `token` destination for providers whose token is never
/// sourced from an environment variable (Slack, Discord, GitHub OAuth).
pub fn explicit_token_path(provider: &str, source: &SourceConfig) -> Result<PathBuf> {
    let path = source.token.as_ref().with_context(|| {
        format!(
            "{provider} source {} requires a token file for browser authorization; configure a private token path first",
            source.name
        )
    })?;
    Ok(required_secure_path(provider, source, Some(path), "token")?.to_path_buf())
}

/// Validate that `path` is a private regular file reachable without any
/// symlink, returning its metadata. Does not read the file.
pub fn private_file_metadata(path: &Path, label: &str) -> Result<fs::Metadata> {
    reject_symlink(path)?;
    reject_symlink_components(path)?;
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    anyhow::ensure!(metadata.is_file(), "{label} must be a regular file");
    ensure_owner_only(&metadata, label)?;
    Ok(metadata)
}

/// Read a private credential file: no symlinked component, a regular
/// owner-only file, at most `max_bytes`. The size and type are rechecked on
/// the opened handle and the read itself is bounded, so a file swapped or
/// grown after the path checks cannot bypass the limits.
pub fn read_private_file(path: &Path, label: &str, max_bytes: u64) -> Result<Vec<u8>> {
    private_file_metadata(path, label)?;
    let file = File::open(path).with_context(|| format!("read {label} {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    anyhow::ensure!(metadata.is_file(), "{label} must be a regular file");
    ensure_owner_only(&metadata, label)?;
    anyhow::ensure!(
        metadata.len() <= max_bytes,
        "{label} file exceeds {} KiB",
        max_bytes / 1024
    );
    let mut body = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut body)
        .with_context(|| format!("read {label} {}", path.display()))?;
    anyhow::ensure!(
        body.len() as u64 <= max_bytes,
        "{label} file exceeds {} KiB",
        max_bytes / 1024
    );
    Ok(body)
}

/// True when the error chain bottoms out in a "file not found" I/O error.
pub fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

/// A provider OAuth client file holding a `client_id` and an optional
/// `client_secret` (Slack, Discord).
#[derive(Debug, Deserialize)]
pub struct ClientCredentials {
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
}

pub fn read_client_credentials(path: &Path, provider: &str) -> Result<ClientCredentials> {
    let body = read_private_file(
        path,
        &format!("{provider} OAuth client"),
        MAX_CLIENT_FILE_BYTES,
    )?;
    let client: ClientCredentials = serde_json::from_slice(&body).with_context(|| {
        format!(
            "{provider} OAuth client JSON must contain `client_id` and optionally `client_secret`"
        )
    })?;
    validate_credential(
        &format!("{provider} client ID"),
        &client.client_id,
        MAX_CLIENT_ID_BYTES,
    )?;
    if let Some(secret) = client.client_secret.as_deref() {
        validate_credential(
            &format!("{provider} client secret"),
            secret,
            MAX_CLIENT_SECRET_BYTES,
        )?;
    }
    Ok(client)
}

/// POST a form to a provider token endpoint without following redirects and
/// decode the byte-bounded JSON answer. `action` names the request in errors
/// (for example "token exchange" or "token refresh").
pub async fn post_token_form<T: DeserializeOwned>(
    endpoint: &str,
    form: &[(&str, &str)],
    provider: &str,
    action: &str,
) -> Result<T> {
    let http = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(TOKEN_HTTP_TIMEOUT)
        .redirect(Policy::none())
        .build()
        .with_context(|| format!("build {provider} OAuth client"))?;
    let response = http
        .post(endpoint)
        .form(form)
        .send()
        .await
        .with_context(|| format!("{provider} {action} request"))?;
    anyhow::ensure!(
        response.status().is_success(),
        "{provider} {action} failed with status {}",
        response.status().as_u16()
    );
    bounded_json(response, MAX_TOKEN_RESPONSE_BYTES, provider).await
}

/// Exchange an Authorization Code + PKCE grant (Google, Slack).
pub async fn exchange_pkce_code<T: DeserializeOwned>(
    endpoint: &str,
    client_id: &str,
    client_secret: Option<&str>,
    redirect_uri: &str,
    verifier: &str,
    code: &str,
    provider: &str,
) -> Result<T> {
    let mut form = vec![
        ("client_id", client_id),
        ("code", code),
        ("code_verifier", verifier),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri),
    ];
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }
    post_token_form(endpoint, &form, provider, "token exchange").await
}

/// Wait for the OAuth loopback callback and return the authorization code.
/// Only the exact expected state is accepted; every other connection is
/// answered with a 400 and skipped.
pub async fn wait_for_callback(
    listener: TcpListener,
    expected_state: &str,
    provider: &str,
) -> Result<String> {
    wait_for_callback_with_timeouts(
        listener,
        expected_state,
        provider,
        CALLBACK_TIMEOUT,
        CALLBACK_READ_TIMEOUT,
    )
    .await
}

/// Callback loop with injectable deadlines so tests can exercise the
/// per-connection read timeout without waiting for production values.
///
/// Browsers open speculative preconnects, favicon probes, and keep-alive
/// sockets to the loopback listener. A connection that is idle, closes
/// early, sends garbage, or cannot be answered must not abort the whole
/// authorization, so per-connection failures are skipped (bounded by
/// `MAX_CALLBACK_CONNECTIONS`). Only a state-verified callback that carries
/// a provider error ends the flow with an error.
async fn wait_for_callback_with_timeouts(
    listener: TcpListener,
    expected_state: &str,
    provider: &str,
    overall_timeout: Duration,
    read_timeout: Duration,
) -> Result<String> {
    timeout(overall_timeout, async {
        for _ in 0..MAX_CALLBACK_CONNECTIONS {
            let (mut stream, peer) = listener
                .accept()
                .await
                .with_context(|| format!("accept {provider} OAuth callback"))?;
            if !peer.ip().is_loopback() {
                continue;
            }
            let target =
                match timeout(read_timeout, read_request_target(&mut stream, provider)).await {
                    Ok(Ok(target)) => target,
                    // Malformed, truncated, or idle connections are skipped
                    // instead of aborting the flow.
                    Ok(Err(_)) | Err(_) => continue,
                };
            match parse_callback_target(&target, expected_state, provider) {
                Ok(Some(code)) => {
                    // The code is already in hand; a browser that closed the
                    // tab before reading the response must not discard it.
                    let _ = respond(
                        &mut stream,
                        "200 OK",
                        "Authorization received. Return to Cortana while setup completes.",
                    )
                    .await;
                    return Ok(code);
                }
                Ok(None) => {
                    let _ = respond(
                        &mut stream,
                        "400 Bad Request",
                        "Invalid authorization callback.",
                    )
                    .await;
                }
                Err(error) => {
                    let _ = respond(
                        &mut stream,
                        "400 Bad Request",
                        "Authorization was not completed.",
                    )
                    .await;
                    return Err(error);
                }
            }
        }
        bail!("too many invalid {provider} OAuth callbacks")
    })
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "{provider} authorization timed out after {} seconds",
            overall_timeout.as_secs()
        )
    })?
}

pub async fn read_request_target(stream: &mut TcpStream, provider: &str) -> Result<String> {
    let mut request = Vec::with_capacity(1024);
    let mut buffer = [0_u8; 1024];
    loop {
        let read = stream
            .read(&mut buffer)
            .await
            .with_context(|| format!("read {provider} OAuth callback"))?;
        anyhow::ensure!(read > 0, "{provider} OAuth callback closed early");
        request.extend_from_slice(&buffer[..read]);
        anyhow::ensure!(
            request.len() <= MAX_CALLBACK_BYTES,
            "{provider} OAuth callback exceeded 8 KiB"
        );
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let request = std::str::from_utf8(&request).context("OAuth callback was not UTF-8")?;
    let line = request.lines().next().context("OAuth callback was empty")?;
    let mut parts = line.split_ascii_whitespace();
    anyhow::ensure!(
        parts.next() == Some("GET"),
        "{provider} OAuth callback must use GET"
    );
    let target = parts.next().context("OAuth callback target is missing")?;
    anyhow::ensure!(
        parts
            .next()
            .is_some_and(|version| version.starts_with("HTTP/1.")),
        "OAuth callback has an invalid HTTP version"
    );
    anyhow::ensure!(target.len() <= 4096, "OAuth callback target is too long");
    Ok(target.to_string())
}

/// Parse the loopback callback target. Returns `Ok(None)` for any request
/// that is not the provider callback (e.g. favicon probes) so the listener
/// can keep waiting, and an error for a matching callback with a rejected
/// state, repeated parameter, or missing code.
pub fn parse_callback_target(
    target: &str,
    expected_state: &str,
    provider: &str,
) -> Result<Option<String>> {
    // A target that does not even parse is a probe, not the provider
    // callback; skip it like any other unrelated request.
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Ok(None);
    };
    if url.path() != "/callback" {
        return Ok(None);
    }
    let mut state = None;
    let mut code = None;
    let mut error = None;
    for (name, value) in url.query_pairs() {
        match name.as_ref() {
            "state" => {
                anyhow::ensure!(state.is_none(), "{provider} OAuth callback repeated state");
                state = Some(value.into_owned());
            }
            "code" => {
                anyhow::ensure!(code.is_none(), "{provider} OAuth callback repeated code");
                code = Some(value.into_owned());
            }
            "error" => {
                anyhow::ensure!(error.is_none(), "{provider} OAuth callback repeated error");
                error = Some(value.into_owned());
            }
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        return Ok(None);
    }
    if let Some(error) = error {
        validate_credential(&format!("{provider} OAuth error"), &error, 256)?;
        bail!("{provider} authorization was not granted ({error})");
    }
    let code = code.context("OAuth callback did not contain a code")?;
    validate_credential(&format!("{provider} authorization code"), &code, 4096)?;
    Ok(Some(code))
}

pub async fn respond(stream: &mut TcpStream, status: &str, message: &str) -> Result<()> {
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'><title>Cortana</title><style>body{{font:16px system-ui;background:#1b1c1a;color:#efeee8;display:grid;min-height:90vh;place-items:center}}main{{max-width:34rem;padding:2rem;border:1px solid #454640;background:#242521}}</style><main><h1>Cortana</h1><p>{message}</p></main>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .await
        .context("respond to OAuth callback")
}

/// Read a JSON body with a hard byte ceiling, checking the declared content
/// length first and then the streamed size so a lying server cannot bypass
/// the bound.
pub async fn bounded_json<T: DeserializeOwned>(
    response: Response,
    max_bytes: usize,
    provider: &str,
) -> Result<T> {
    anyhow::ensure!(max_bytes > 0, "JSON response safety limit must be positive");
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        bail!("{provider} response exceeded {max_bytes} bytes");
    }
    let mut body = Vec::new();
    let mut response = response;
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            body.len().saturating_add(chunk.len()) <= max_bytes,
            "{provider} response exceeded {max_bytes} bytes"
        );
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).context("JSON response body was invalid")
}

/// Atomically write an owner-only credential file: reject symlinks, create
/// the parent directory privately, back up an existing file, write through a
/// unique temporary file, fsync, rename, and force mode `0600` on Unix.
/// `label` names the credential in error messages (for example "Google
/// token") and `temp_prefix` names the temporary file so stale files from
/// crashed runs remain identifiable.
pub fn write_owner_only_file(
    path: &Path,
    body: &[u8],
    label: &str,
    temp_prefix: &str,
) -> Result<()> {
    reject_symlink(path)?;
    reject_symlink_components(path)?;
    let parent = path
        .parent()
        .with_context(|| format!("{label} path has no parent"))?;
    let created_parent = !parent.exists();
    fs::create_dir_all(parent)
        .with_context(|| format!("create {label} directory {}", parent.display()))?;
    if created_parent {
        set_directory_owner_only(parent)?;
    }
    if path.exists() {
        let backup = path.with_extension("json.backup");
        reject_symlink(&backup)?;
        fs::copy(path, &backup).with_context(|| format!("back up {label} {}", path.display()))?;
        set_owner_only(&backup)?;
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = parent.join(format!(".{temp_prefix}-{}-{nonce}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("create {label} {}", temporary.display()))?;
    let result = (|| -> Result<()> {
        file.write_all(body)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
            .with_context(|| format!("replace {label} {}", path.display()))?;
        set_owner_only(path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Credential and state files must never live inside a configured
/// filesystem source root, or ingestion could read (and publish) them.
/// Only absolute roots are considered: a relative root cannot match an
/// absolute credential path anyway.
pub fn ensure_outside_filesystem_roots(
    provider: &str,
    config: &Config,
    path: &Path,
    label: &str,
) -> Result<()> {
    for source in config.sources.iter().filter(|source| {
        source.kind == "filesystem" && source.root.as_deref().is_some_and(Path::is_absolute)
    }) {
        let Some(root) = source.root.as_deref() else {
            continue;
        };
        anyhow::ensure!(
            !path.starts_with(root),
            "{provider} {label} path must be outside filesystem source {}",
            source.name
        );
    }
    Ok(())
}

pub fn reject_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => anyhow::ensure!(
            !metadata.file_type().is_symlink(),
            "refusing to use symlinked file {}",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn reject_symlink_components(path: &Path) -> Result<()> {
    let mut current = path.to_path_buf();
    loop {
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                anyhow::ensure!(
                    is_allowed_system_alias(&current),
                    "refusing to use symlinked path component {}",
                    current.display()
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent.to_path_buf();
    }
    Ok(())
}

pub fn is_allowed_system_alias(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        // macOS exposes these standard locations as symlinks into /private.
        path == Path::new("/tmp") || path == Path::new("/var") || path == Path::new("/etc")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

#[cfg(unix)]
pub fn set_owner_only(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
pub fn set_owner_only(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
pub fn set_directory_owner_only(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
pub fn set_directory_owner_only(_path: &Path) -> Result<()> {
    Ok(())
}

pub fn ensure_owner_only(metadata: &fs::Metadata, label: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        anyhow::ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "{label} file must not be accessible by group or others"
        );
    }
    let _ = (metadata, label);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_requires_exact_state_and_path_for_every_provider() {
        for provider in ["Google", "Discord"] {
            assert_eq!(
                parse_callback_target("/callback?state=state&code=code", "state", provider)
                    .unwrap(),
                Some("code".into())
            );
            assert!(
                parse_callback_target("/callback?state=wrong&code=code", "state", provider)
                    .unwrap()
                    .is_none()
            );
            assert!(
                parse_callback_target("/favicon.ico", "state", provider)
                    .unwrap()
                    .is_none()
            );
            assert!(
                parse_callback_target(
                    "/callback?state=state&error=access_denied",
                    "state",
                    provider
                )
                .is_err()
            );
            assert!(
                parse_callback_target(
                    "/callback?state=state&state=state&code=code",
                    "state",
                    provider
                )
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn callback_survives_idle_closed_and_malformed_connections() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let waiter = tokio::spawn(async move {
            wait_for_callback_with_timeouts(
                listener,
                "state",
                "Test",
                Duration::from_secs(20),
                Duration::from_millis(200),
            )
            .await
        });

        // A browser preconnect that never sends a request line.
        let idle = TcpStream::connect(address).await.unwrap();
        // A probe that closes before sending anything.
        drop(TcpStream::connect(address).await.unwrap());
        // A garbage request that is not HTTP at all.
        let mut garbage = TcpStream::connect(address).await.unwrap();
        garbage
            .write_all(b"\x16\x03\x01garbage\r\n\r\n")
            .await
            .unwrap();
        drop(garbage);
        // The real callback.
        let mut callback = TcpStream::connect(address).await.unwrap();
        callback
            .write_all(b"GET /callback?state=state&code=the-code HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        let _ = callback.read_to_end(&mut response).await;

        let code = waiter
            .await
            .unwrap()
            .expect("callback must survive bad peers");
        assert_eq!(code, "the-code");
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK"));
        drop(idle);
    }

    #[test]
    fn unparsable_callback_targets_are_skipped_not_fatal() {
        assert!(
            parse_callback_target("not a target", "state", "Test")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn token_expiry_rejects_out_of_range_lifetimes_without_panicking() {
        let now = chrono::Utc::now();
        assert!(expiry_from(now, 3600, "Test").is_ok());
        assert!(expiry_from(now, MAX_TOKEN_LIFETIME_SECONDS, "Test").is_ok());
        for bogus in [
            MAX_TOKEN_LIFETIME_SECONDS + 1,
            i64::MAX as u64 / 1000 + 1,
            i64::MAX as u64,
            u64::MAX,
        ] {
            let error = expiry_from(now, bogus, "Test").expect_err("out of range");
            assert!(error.to_string().contains("out of range"));
        }
        // Near the end of chrono's range the addition itself must not panic.
        assert!(expiry_from(chrono::DateTime::<chrono::Utc>::MAX_UTC, 3600, "Test").is_err());
    }

    #[test]
    fn source_names_follow_the_strict_config_contract_for_every_provider() {
        for valid in ["community", "a", "work-mail_2", "9lives"] {
            assert!(validate_source_name(valid).is_ok(), "{valid}");
        }
        // Discord previously accepted any 1-64 byte name and Slack/GitHub
        // accepted uppercase; all providers now share the config rule.
        for invalid in [
            "",
            "Community",
            "-lead",
            "_lead",
            "a b",
            "a/b",
            &"a".repeat(65),
        ] {
            assert!(validate_source_name(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn bearer_tokens_reject_internal_whitespace_and_controls() {
        let token = ["gho", "abc123"].join("_");
        assert!(validate_bearer_token("token", &token, 64).is_ok());
        for invalid in ["a b", "a\tb", "a\u{7f}b", " a"] {
            assert!(
                validate_bearer_token("token", invalid, 64).is_err(),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn credential_paths_must_be_absolute_nested_and_normalized() {
        let directory = tempfile::tempdir().unwrap();
        let nested = directory.path().join("user/token.json");
        let root = directory.path().ancestors().last().unwrap();
        assert!(is_secure_path_shape(&nested));
        for invalid in [
            PathBuf::from("relative.json"),
            root.join("token.json"),
            directory.path().join("user/../token.json"),
        ] {
            assert!(!is_secure_path_shape(&invalid), "{invalid:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_file_reads_are_bounded_private_and_symlink_free() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("token.json");
        fs::write(&file, b"{}").unwrap();
        set_owner_only(&file).unwrap();
        assert_eq!(read_private_file(&file, "token", 16).unwrap(), b"{}");

        fs::write(&file, vec![b'x'; 17]).unwrap();
        let error = read_private_file(&file, "token", 16).expect_err("oversized");
        assert!(error.to_string().contains("exceeds"));

        fs::write(&file, b"{}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let error = read_private_file(&file, "token", 16).expect_err("group readable");
        assert!(error.to_string().contains("must not be accessible"));

        set_owner_only(&file).unwrap();
        let alias = directory.path().join("alias.json");
        symlink(&file, &alias).unwrap();
        assert!(read_private_file(&alias, "token", 16).is_err());

        let missing = directory.path().join("missing.json");
        let error = read_private_file(&missing, "token", 16).expect_err("missing");
        assert!(is_not_found(&error));
    }

    #[cfg(unix)]
    #[test]
    fn client_credentials_require_client_id_and_bound_the_secret() {
        let directory = tempfile::tempdir().unwrap();
        let client = directory.path().join("client.json");
        fs::write(&client, r#"{"client_id":"id","client_secret":"secret"}"#).unwrap();
        set_owner_only(&client).unwrap();
        let parsed = read_client_credentials(&client, "Test").unwrap();
        assert_eq!(parsed.client_id, "id");
        assert_eq!(parsed.client_secret.as_deref(), Some("secret"));

        fs::write(&client, r#"{"client_secret":"secret"}"#).unwrap();
        let error = read_client_credentials(&client, "Test").expect_err("missing id");
        assert!(error.to_string().contains("client_id"));
    }

    #[test]
    fn credentials_reject_empty_line_breaks_and_surrounding_whitespace() {
        assert!(validate_credential("token", "abc-123", 1024).is_ok());
        for invalid in ["", " a", "a ", "a\nb", "a\rb", "a\0b", &"x".repeat(1025)] {
            assert!(
                validate_credential("token", invalid, 1024).is_err(),
                "credential {invalid:?} must be rejected"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn owner_only_writes_force_mode_0600_and_replace_atomically() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let token = directory.path().join("nested/token.json");

        write_owner_only_file(
            &token,
            b"{\"access_token\":\"one\"}",
            "token",
            "cortana-test-token",
        )
        .expect("write token");
        let metadata = fs::metadata(&token).expect("token metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        let parent = fs::metadata(token.parent().expect("token parent")).expect("parent metadata");
        assert_eq!(parent.permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::read(&token).unwrap(), b"{\"access_token\":\"one\"}\n");

        write_owner_only_file(
            &token,
            b"{\"access_token\":\"two\"}",
            "token",
            "cortana-test-token",
        )
        .expect("rewrite token");
        assert_eq!(fs::read(&token).unwrap(), b"{\"access_token\":\"two\"}\n");
        let backup = token.with_extension("json.backup");
        assert_eq!(
            fs::read(&backup).unwrap(),
            b"{\"access_token\":\"one\"}\n",
            "the previous token must be backed up before replacement"
        );
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            !fs::read_dir(directory.path())
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().contains(".tmp")),
            "no temporary files may remain after a successful write"
        );
    }

    #[cfg(unix)]
    #[test]
    fn owner_only_writes_reject_symlinked_targets_and_parents() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let real = directory.path().join("real");
        fs::create_dir(&real).unwrap();
        let linked = directory.path().join("linked");
        symlink(&real, &linked).unwrap();

        let error = write_owner_only_file(
            &linked.join("token.json"),
            b"{}",
            "token",
            "cortana-test-token",
        )
        .expect_err("symlinked token parent must be rejected");
        assert!(error.to_string().contains("symlinked path component"));

        let target = real.join("token.json");
        fs::write(&target, "{}").unwrap();
        let alias = directory.path().join("alias.json");
        symlink(&target, &alias).unwrap();
        let error = write_owner_only_file(&alias, b"{}", "token", "cortana-test-token")
            .expect_err("symlinked token target must be rejected");
        assert!(error.to_string().contains("symlinked file"));
    }
}
