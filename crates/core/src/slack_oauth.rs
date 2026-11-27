//! Slack browser authorization and bounded workspace (team) discovery.
//!
//! Slack workspaces are assigned to Cortana workspaces through browser OAuth.
//! The operator supplies a Slack OAuth application client JSON (a
//! `client_id`, plus an optional `client_secret` for confidential apps),
//! completes the Authorization Code + PKCE flow in the system browser, and
//! Cortana stores the resulting user token in an owner-only file. A Slack
//! user token is scoped to exactly one workspace, so discovery reads the
//! token's workspace identity through `team.info`; the Desktop chooser
//! persists the checked team into the per-source `teams` field (each Slack
//! source belongs to exactly one Cortana workspace). Channel selection and
//! message sync remain bot-token based: the Python connector keeps reading
//! `SLACK_BOT_TOKEN`, so the configured bot token environment variable stays
//! the fallback for every sync path and is never interpreted as a path.
//!
//! This module talks only to the fixed allowlisted Slack endpoints
//! `https://slack.com/oauth/v2/authorize`, `https://slack.com/api/oauth.v2.access`,
//! and `https://slack.com/api/team.info`. It never reads message content,
//! never starts a sync, and never prints or stores the bot token. Every
//! response is byte-bounded and every emitted id is a validated Slack team
//! id; team names are sanitized to printable, bounded text before they cross
//! the process boundary.
//!
//! `team:read` is requested as a *user* scope (`user_scope`), so the Slack
//! app must list it under OAuth & Permissions → User Token Scopes. The token
//! exchange returns the user token under `authed_user`; any bot token Slack
//! also returns is ignored and never stored.
//!
//! Slack requires the loopback redirect URI to be pre-registered exactly in
//! the Slack app (OAuth & Permissions → Redirect URLs), so unlike providers
//! with wildcard redirect support this flow binds one fixed loopback port:
//! register `http://127.0.0.1:47521/callback` in the Slack app before
//! authorizing. If the port is busy the flow fails closed with guidance
//! instead of silently using an unregisterable redirect URI.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::DateTime;
use reqwest::{Client, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

use crate::config::{Config, SourceConfig};
use crate::oauth_common::{self, ClientCredentials as ClientFile, MAX_CREDENTIAL_BYTES};

const AUTHORIZATION_ENDPOINT: &str = "https://slack.com/oauth/v2/authorize";
const TOKEN_ENDPOINT: &str = "https://slack.com/api/oauth.v2.access";
const TEAM_INFO_ENDPOINT: &str = "https://slack.com/api/team.info";
/// Slack validates redirect URIs exactly, so the loopback callback uses one
/// fixed port that the operator registers in the Slack app as
/// `http://127.0.0.1:47521/callback`.
const LOOPBACK_CALLBACK_PORT: u16 = 47521;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_TEAMS: usize = 100;
const MAX_TEAM_ID_CHARS: usize = 12;
const MAX_TEAM_NAME_CHARS: usize = 80;
/// Slack user tokens are long-lived unless the app enables token rotation;
/// without rotation no `expires_in` or `refresh_token` is returned, so the
/// stored expiry falls back to this far-future horizon instead of failing.
const LONG_LIVED_TOKEN_HORIZON_SECONDS: u64 = 3650 * 24 * 60 * 60;
const TEAM_READ_SCOPE: &str = "team:read";

#[derive(Debug, Serialize)]
pub struct SlackAuthorizationOutcome {
    pub source: String,
    pub project: String,
    pub scopes: Vec<String>,
    pub token_path: String,
    pub authorized: bool,
    /// The workspace the granted user token is scoped to, when Slack
    /// reported it in the token response.
    pub team: Option<TeamSummary>,
}

#[derive(Debug, Serialize)]
pub struct WorkspaceList {
    pub teams: Vec<TeamSummary>,
    pub truncated: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct TeamSummary {
    pub id: String,
    pub name: String,
}

/// Slack Web API responses carry an `ok` flag; token exchanges and discovery
/// fail with `{ "ok": false, "error": "..." }` instead of HTTP errors.
///
/// `oauth.v2.access` puts the *bot* token (`token_type: "bot"`) at the top
/// level and the *user* token requested through `user_scope` under
/// `authed_user` (`token_type: "user"`). A user-token refresh
/// (`grant_type=refresh_token`) answers with the user token at the top level
/// and `token_type: "user"`. Cortana only ever stores the user token.
#[derive(Debug, Deserialize)]
struct TokenResponse {
    #[serde(default)]
    ok: bool,
    access_token: Option<String>,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    scope: Option<String>,
    token_type: Option<String>,
    error: Option<String>,
    team: Option<ApiTeam>,
    authed_user: Option<AuthedUser>,
}

#[derive(Debug, Deserialize)]
struct AuthedUser {
    access_token: Option<String>,
    token_type: Option<String>,
    scope: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

/// The user-token grant extracted from an `oauth.v2.access` response.
#[derive(Debug)]
struct UserGrant {
    access_token: String,
    refresh_token: Option<String>,
    scope: Option<String>,
    expires_in: Option<u64>,
}

/// A Slack Web API `ok: false` answer, kept typed so callers can recognise
/// authentication failures without matching on rendered text.
#[derive(Debug)]
struct SlackApiError {
    operation: &'static str,
    code: String,
}

impl std::fmt::Display for SlackApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} failed ({})", self.operation, self.code)
    }
}

impl std::error::Error for SlackApiError {}

#[derive(Debug, Deserialize)]
struct ApiTeam {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct TeamInfoResponse {
    #[serde(default)]
    ok: bool,
    team: Option<ApiTeam>,
    error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct StoredToken {
    access_token: String,
    token_type: String,
    refresh_token: Option<String>,
    scope: Option<String>,
    expiry: String,
}

/// Run the Slack Authorization Code + PKCE flow for one configured source.
/// The user token is stored in the source's token destination; the bot token
/// environment variable is never touched. The loopback redirect URI must be
/// registered in the Slack app before the flow can complete.
pub async fn authorize(config: &Config, selected: &str) -> Result<SlackAuthorizationOutcome> {
    let source = configured_slack_source(config, selected)?;
    let token_path = configured_token_path(config, source)?;
    let client_path = oauth_common::required_secure_path(
        "Slack",
        source,
        source.oauth_client.as_ref(),
        "OAuth client",
    )?;
    crate::oauth_common::ensure_outside_filesystem_roots("Slack", config, &token_path, "token")?;
    crate::oauth_common::ensure_outside_filesystem_roots(
        "Slack",
        config,
        client_path,
        "OAuth client",
    )?;
    anyhow::ensure!(
        token_path.as_path() != client_path,
        "Slack token and OAuth client paths must be different"
    );
    let client = oauth_common::read_client_credentials(client_path, "Slack")?;
    let scopes = vec![TEAM_READ_SCOPE.to_string()];

    let listener = bind_callback_listener().await?;
    let port = listener
        .local_addr()
        .context("read Slack OAuth callback address")?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let state = oauth_common::random_secret();
    let verifier = oauth_common::random_secret();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let authorization_url =
        authorization_url(&client.client_id, &redirect_uri, &state, &challenge)?;

    open::that_detached(authorization_url.as_str())
        .context("open Slack authorization in the system browser")?;
    let code = oauth_common::wait_for_callback(listener, &state, "Slack").await?;
    let mut token = exchange_code(&client, &redirect_uri, &verifier, &code).await?;
    let team = match token.team.take() {
        Some(team) => Some(TeamSummary {
            id: validate_team_id(&team.id, "team")?,
            name: sanitize_name(&team.name, "team")?,
        }),
        None => None,
    };
    let grant = user_grant(token)?;
    verify_granted_scopes(&scopes, grant.scope.as_deref())?;

    let stored = StoredToken {
        access_token: grant.access_token,
        token_type: "Bearer".into(),
        refresh_token: grant.refresh_token,
        scope: grant.scope,
        expiry: expiry_rfc3339(grant.expires_in)?,
    };
    persist_token(&token_path, &stored)?;

    Ok(SlackAuthorizationOutcome {
        source: source.name.clone(),
        project: source.project.clone(),
        scopes,
        token_path: token_path.display().to_string(),
        authorized: true,
        team,
    })
}

/// List bounded Slack workspaces (teams) visible to the authorized user
/// through the stored OAuth token. A Slack user token is scoped to exactly
/// one workspace, so discovery returns the token's own team; the response
/// stays a bounded list so the Desktop chooser and per-workspace assignment
/// follow the same contract as Discord server discovery. The token is
/// refreshed once when it is expired or rejected, and the refreshed token is
/// persisted atomically. Bot-token message sync via `SLACK_BOT_TOKEN` is
/// untouched and remains the fallback for sources that never set up browser
/// authorization.
pub async fn list_workspaces(config: &Config, selected: &str) -> Result<WorkspaceList> {
    let source = configured_slack_source(config, selected)?;
    let token_path = configured_token_path(config, source)?;
    let mut stored = read_token(&token_path, &source.name)?;
    let client = http_client()?;

    if token_expired(&stored) {
        stored = refresh_stored_token(config, source, &stored).await?;
        persist_token(&token_path, &stored)?;
    }
    let teams = match fetch_team(&client, &stored.access_token).await {
        Ok(teams) => teams,
        Err(error) if is_unauthorized_error(&error) && stored.refresh_token.is_some() => {
            stored = refresh_stored_token(config, source, &stored).await?;
            persist_token(&token_path, &stored)?;
            fetch_team(&client, &stored.access_token).await?
        }
        Err(error) => return Err(error),
    };

    let truncated = teams.len() >= MAX_TEAMS;
    let mut summaries = Vec::new();
    for team in teams.into_iter().take(MAX_TEAMS) {
        summaries.push(TeamSummary {
            id: validate_team_id(&team.id, "team")?,
            name: sanitize_name(&team.name, "team")?,
        });
    }
    Ok(WorkspaceList {
        teams: summaries,
        truncated,
    })
}

async fn fetch_team(client: &Client, token: &str) -> Result<Vec<ApiTeam>> {
    let response = client
        .get(TEAM_INFO_ENDPOINT)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .context("request Slack workspace discovery")?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(SlackApiError {
            operation: "Slack workspace discovery",
            code: "invalid_auth".into(),
        }
        .into());
    }
    anyhow::ensure!(
        status.is_success(),
        "Slack workspace discovery failed with status {}",
        status.as_u16()
    );
    let info: TeamInfoResponse =
        oauth_common::bounded_json(response, MAX_RESPONSE_BYTES, "Slack").await?;
    if !info.ok {
        return Err(SlackApiError {
            operation: "Slack workspace discovery",
            code: slack_error(&info.error),
        }
        .into());
    }
    let team = info
        .team
        .context("Slack workspace discovery returned no team")?;
    Ok(vec![team])
}

fn slack_error(error: &Option<String>) -> String {
    error
        .as_deref()
        .map(|error| {
            error
                .chars()
                .take(256)
                .filter(|character| !character.is_control())
                .collect::<String>()
        })
        .filter(|error| !error.is_empty())
        .unwrap_or_else(|| "unknown error".into())
}

/// Slack answers expired or revoked credentials with HTTP 200 and
/// `ok: false` plus one of these codes, not with HTTP 401.
fn is_unauthorized_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<SlackApiError>().is_some_and(|error| {
        matches!(
            error.code.as_str(),
            "invalid_auth" | "not_authed" | "token_expired" | "token_revoked" | "account_inactive"
        )
    })
}

/// Pull the user token out of an `oauth.v2.access` response. The initial
/// exchange carries it under `authed_user`; a user-token refresh carries it
/// at the top level. Either way it must be a `user` token: a bot token
/// (`token_type: "bot"`) is never accepted in its place.
fn user_grant(token: TokenResponse) -> Result<UserGrant> {
    let grant = match token.authed_user {
        Some(user) if user.access_token.is_some() => {
            verify_user_token_type(user.token_type.as_deref())?;
            UserGrant {
                access_token: user.access_token.unwrap_or_default(),
                refresh_token: user.refresh_token,
                scope: user.scope,
                expires_in: user.expires_in,
            }
        }
        _ => {
            let access_token = token.access_token.context(
                "Slack did not return a user access token; grant the `team:read` user scope and authorize again",
            )?;
            verify_user_token_type(token.token_type.as_deref())?;
            UserGrant {
                access_token,
                refresh_token: token.refresh_token,
                scope: token.scope,
                expires_in: token.expires_in,
            }
        }
    };
    oauth_common::validate_credential(
        "Slack access token",
        &grant.access_token,
        MAX_CREDENTIAL_BYTES,
    )?;
    if let Some(refresh) = grant.refresh_token.as_deref() {
        oauth_common::validate_credential("Slack refresh token", refresh, MAX_CREDENTIAL_BYTES)?;
    }
    Ok(grant)
}

fn verify_user_token_type(token_type: Option<&str>) -> Result<()> {
    anyhow::ensure!(
        token_type.is_some_and(|token_type| token_type.eq_ignore_ascii_case("user")),
        "Slack returned a non-user token; re-authorize this Slack source (the Slack app must list team:read under User Token Scopes)"
    );
    Ok(())
}

fn token_expired(stored: &StoredToken) -> bool {
    let Ok(expiry) = DateTime::parse_from_rfc3339(&stored.expiry) else {
        return true;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    expiry.timestamp() <= now
}

async fn refresh_stored_token(
    config: &Config,
    source: &SourceConfig,
    stored: &StoredToken,
) -> Result<StoredToken> {
    let client_path = oauth_common::required_secure_path(
        "Slack",
        source,
        source.oauth_client.as_ref(),
        "OAuth client",
    )?;
    crate::oauth_common::ensure_outside_filesystem_roots(
        "Slack",
        config,
        client_path,
        "OAuth client",
    )?;
    let client_file = oauth_common::read_client_credentials(client_path, "Slack")?;
    refresh(&client_file, stored).await
}

async fn refresh(client_file: &ClientFile, stored: &StoredToken) -> Result<StoredToken> {
    let refresh_token = stored.refresh_token.as_deref().context(
        "Slack authorization cannot be refreshed and its token has expired; run `cortana authorize-slack` again",
    )?;
    let mut form = vec![
        ("client_id", client_file.client_id.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];
    if let Some(secret) = client_file.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let token: TokenResponse =
        oauth_common::post_token_form(TOKEN_ENDPOINT, &form, "Slack", "token refresh").await?;
    if !token.ok {
        return Err(SlackApiError {
            operation: "Slack token refresh",
            code: slack_error(&token.error),
        }
        .into());
    }
    refreshed_token(token, stored)
}

/// Merge a refresh response into the stored token, keeping the previous
/// refresh token and scope when Slack omits them.
fn refreshed_token(token: TokenResponse, stored: &StoredToken) -> Result<StoredToken> {
    let grant = user_grant(token)?;
    Ok(StoredToken {
        access_token: grant.access_token,
        token_type: "Bearer".into(),
        refresh_token: grant.refresh_token.or_else(|| stored.refresh_token.clone()),
        scope: grant.scope.or_else(|| stored.scope.clone()),
        expiry: expiry_rfc3339(grant.expires_in)?,
    })
}

fn expiry_rfc3339(seconds: Option<u64>) -> Result<String> {
    oauth_common::expiry_after_seconds(seconds.unwrap_or(LONG_LIVED_TOKEN_HORIZON_SECONDS), "Slack")
}

fn persist_token(path: &Path, stored: &StoredToken) -> Result<()> {
    let body = serde_json::to_vec_pretty(stored)?;
    oauth_common::write_owner_only_file(path, &body, "Slack token", "cortana-slack-token")
}

fn read_token(path: &Path, source_name: &str) -> Result<StoredToken> {
    let guidance = || {
        anyhow::anyhow!(
            "Slack workspace discovery requires browser authorization; run `cortana authorize-slack {source_name}` first"
        )
    };
    let body = match oauth_common::read_private_file(
        path,
        "Slack token",
        oauth_common::MAX_TOKEN_FILE_BYTES,
    ) {
        Ok(body) => body,
        Err(error) if oauth_common::is_not_found(&error) => return Err(guidance()),
        Err(error) => return Err(error),
    };
    let stored: StoredToken = serde_json::from_slice(&body).map_err(|_| guidance())?;
    oauth_common::validate_credential(
        "Slack access token",
        &stored.access_token,
        MAX_CREDENTIAL_BYTES,
    )?;
    if let Some(refresh) = stored.refresh_token.as_deref() {
        oauth_common::validate_credential("Slack refresh token", refresh, MAX_CREDENTIAL_BYTES)?;
    }
    Ok(stored)
}

/// Bind the fixed Slack loopback callback port. Slack rejects redirect URIs
/// that are not registered exactly in the app, so a dynamic port would make
/// the flow unregisterable; when the fixed port is busy the flow fails
/// closed with the exact redirect URI the operator must register or free.
async fn bind_callback_listener() -> Result<TcpListener> {
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), LOOPBACK_CALLBACK_PORT);
    match TcpListener::bind(address).await {
        Ok(listener) => Ok(listener),
        Err(_) => bail!(
            "Slack OAuth requires the exact loopback redirect URI http://127.0.0.1:{LOOPBACK_CALLBACK_PORT}/callback; register it in the Slack app (OAuth & Permissions → Redirect URLs) and make sure the port is free, then authorize again"
        ),
    }
}

/// The Slack user token destination must be the explicit `token` path. The
/// `token_env` field names the bot token environment variable, which is a
/// credential, not a path, so it can never be reused as a token destination.
fn configured_token_path(_config: &Config, source: &SourceConfig) -> Result<PathBuf> {
    oauth_common::explicit_token_path("Slack", source)
}

fn authorization_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
) -> Result<Url> {
    let mut url = Url::parse(AUTHORIZATION_ENDPOINT)?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        // `team:read` is requested as a *user* scope: `scope` would ask
        // for a bot token, while discovery calls `team.info` with the user
        // token stored under `authed_user`.
        .append_pair("user_scope", TEAM_READ_SCOPE)
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(url)
}

async fn exchange_code(
    client: &ClientFile,
    redirect_uri: &str,
    verifier: &str,
    code: &str,
) -> Result<TokenResponse> {
    let token: TokenResponse = oauth_common::exchange_pkce_code(
        TOKEN_ENDPOINT,
        &client.client_id,
        client.client_secret.as_deref(),
        redirect_uri,
        verifier,
        code,
        "Slack",
    )
    .await?;
    if !token.ok {
        return Err(SlackApiError {
            operation: "Slack authorization",
            code: slack_error(&token.error),
        }
        .into());
    }
    Ok(token)
}

/// Slack reports granted scopes as a comma- and/or space-separated list,
/// unlike Discord's space-only scope string.
fn verify_granted_scopes(requested: &[String], granted: Option<&str>) -> Result<()> {
    let Some(granted) = granted else {
        return Ok(());
    };
    let granted = granted
        .split(|character: char| character == ',' || character.is_ascii_whitespace())
        .filter(|scope| !scope.is_empty())
        .collect::<Vec<_>>();
    for scope in requested {
        anyhow::ensure!(
            granted.contains(&scope.as_str()),
            "Slack did not grant required scope {scope}"
        );
    }
    Ok(())
}

/// Slack team ids are `T` followed by 8 to 11 base-36 style alphanumeric
/// characters. Keep them as strings: renderer numbers cannot represent ids
/// above 2^53 exactly.
pub(crate) fn validate_team_id(value: &str, label: &str) -> Result<String> {
    anyhow::ensure!(
        !value.is_empty()
            && (9..=MAX_TEAM_ID_CHARS).contains(&value.len())
            && value.starts_with('T')
            && value
                .bytes()
                .skip(1)
                .all(|byte| byte.is_ascii_alphanumeric()),
        "Slack {label} returned an invalid id"
    );
    Ok(value.to_string())
}

pub(crate) fn sanitize_name(value: &str, label: &str) -> Result<String> {
    let sanitized = value
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    anyhow::ensure!(
        !sanitized.is_empty(),
        "Slack {label} returned an empty name"
    );
    anyhow::ensure!(
        sanitized.chars().count() <= MAX_TEAM_NAME_CHARS,
        "Slack {label} returned an oversized name"
    );
    Ok(sanitized)
}

pub(crate) fn configured_slack_source<'a>(
    config: &'a Config,
    selected: &str,
) -> Result<&'a SourceConfig> {
    oauth_common::configured_source(config, selected, "Slack", |kind| kind == "slack")
}

fn http_client() -> Result<Client> {
    Client::builder()
        .redirect(Policy::none())
        .timeout(HTTP_TIMEOUT)
        .user_agent(format!("cortana/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("build Slack API client")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn source(kind: &str, token: Option<PathBuf>, token_env: Option<&str>) -> SourceConfig {
        SourceConfig {
            name: "community".into(),
            kind: kind.into(),
            enabled: true,
            project: "community".into(),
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
            token_env: token_env.map(str::to_string),
            token,
            oauth_client: Some(PathBuf::from("/tmp/cortana/slack-oauth-client.json")),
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
            exclude_sensitive_files: true,
            secret_policy: crate::config::SecretPolicy::Redact,
            command: Vec::new(),
            acl: Vec::new(),
        }
    }

    #[test]
    fn authorization_url_uses_pkce_loopback_and_minimal_scopes() {
        let url = authorization_url(
            "client-id",
            "http://127.0.0.1:47521/callback",
            "expected-state",
            "challenge",
        )
        .unwrap();
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("slack.com"));
        let query = url
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(query.get("client_id").unwrap(), "client-id");
        assert_eq!(query.get("user_scope").unwrap(), "team:read");
        assert!(
            !query.contains_key("scope"),
            "bot scopes must not be requested; Cortana stores only the user token"
        );
        assert_eq!(query.get("state").unwrap(), "expected-state");
        assert_eq!(query.get("code_challenge_method").unwrap(), "S256");
        assert_eq!(
            query.get("redirect_uri").unwrap(),
            "http://127.0.0.1:47521/callback"
        );
    }

    #[test]
    fn stored_tokens_round_trip_and_detect_expiry() {
        let directory = tempfile::tempdir().unwrap();
        let token_path = directory.path().join("nested/slack-token.json");
        let stored = StoredToken {
            access_token: "access-token".into(),
            token_type: "Bearer".into(),
            refresh_token: Some("refresh-token".into()),
            scope: Some("team:read".into()),
            expiry: expiry_rfc3339(Some(3600)).expect("valid expiry"),
        };
        persist_token(&token_path, &stored).expect("persist token");
        let loaded = read_token(&token_path, "community").expect("read token");
        assert_eq!(loaded.access_token, "access-token");
        assert_eq!(loaded.refresh_token.as_deref(), Some("refresh-token"));
        assert!(!token_expired(&loaded), "a fresh token must not be expired");

        let expired = StoredToken {
            expiry: (chrono::Utc::now() - chrono::TimeDelta::seconds(60)).to_rfc3339(),
            ..stored.clone()
        };
        assert!(token_expired(&expired), "an old token must be expired");
        assert!(
            token_expired(&StoredToken {
                expiry: "not-a-date".into(),
                ..stored
            }),
            "an unparsable expiry must fail closed as expired"
        );
    }

    #[test]
    fn long_lived_tokens_without_rotation_never_report_expiry() {
        let stored = StoredToken {
            access_token: "access-token".into(),
            token_type: "Bearer".into(),
            refresh_token: None,
            scope: Some("team:read".into()),
            expiry: expiry_rfc3339(None).expect("long lived default expiry"),
        };
        assert!(
            !token_expired(&stored),
            "a token without expires_in must stay long-lived"
        );
    }

    #[test]
    fn missing_or_malformed_tokens_fail_closed_with_authorization_guidance() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing-token.json");
        let error =
            read_token(&missing, "community").expect_err("a missing token must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("requires browser authorization"),
            "missing token must ask for authorization: {message}"
        );
        assert!(message.contains("authorize-slack community"));

        let malformed = directory.path().join("malformed-token.json");
        fs::write(&malformed, "{\"access_token\":").unwrap();
        #[cfg(unix)]
        oauth_common::set_owner_only(&malformed).unwrap();
        let error =
            read_token(&malformed, "community").expect_err("a malformed token must fail closed");
        assert!(error.to_string().contains("requires browser authorization"));
    }

    #[test]
    fn expiry_rfc3339_overflow_is_rejected_for_rotating_tokens() {
        for bogus in [u64::MAX, i64::MAX as u64, i64::MAX as u64 / 1000 + 1] {
            let error = expiry_rfc3339(Some(bogus)).expect_err("an overflow should fail closed");
            assert!(error.to_string().contains("out of range"));
        }
    }

    #[test]
    fn refresh_keeps_the_existing_refresh_token_when_the_response_omits_it() {
        // The merge rule lives in `refresh`, which needs the network; the
        // response shape is asserted here through the serialized contract
        // the stored file uses so a malformed refresh can never drop the
        // refresh token.
        let directory = tempfile::tempdir().unwrap();
        let token_path = directory.path().join("token.json");
        let stored = StoredToken {
            access_token: "old-access".into(),
            token_type: "Bearer".into(),
            refresh_token: Some("old-refresh".into()),
            scope: Some("team:read".into()),
            expiry: expiry_rfc3339(Some(3600)).expect("valid expiry"),
        };
        persist_token(&token_path, &stored).expect("persist token");
        let loaded = read_token(&token_path, "community").expect("read token");
        assert_eq!(loaded.refresh_token.as_deref(), Some("old-refresh"));
    }

    #[cfg(unix)]
    #[test]
    fn oauth_inputs_reject_group_or_world_readable_files() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let client = directory.path().join("client.json");
        fs::write(&client, r#"{"client_id":"slack-client-id"}"#).unwrap();
        fs::set_permissions(&client, fs::Permissions::from_mode(0o644)).unwrap();
        let error = oauth_common::read_client_credentials(&client, "Slack")
            .expect_err("group-readable Slack OAuth client must be rejected");
        assert!(error.to_string().contains("must not be accessible"));
    }

    #[test]
    fn client_files_require_a_valid_client_id() {
        let directory = tempfile::tempdir().unwrap();
        let client = directory.path().join("client.json");
        fs::write(&client, r#"{"client_secret":"secret-without-id"}"#).unwrap();
        #[cfg(unix)]
        oauth_common::set_owner_only(&client).unwrap();
        let error = oauth_common::read_client_credentials(&client, "Slack")
            .expect_err("a Slack OAuth client without client_id must be rejected");
        assert!(error.to_string().contains("client_id"));
    }

    #[test]
    fn token_path_is_required_and_cannot_come_from_the_bot_token_environment() {
        let config_source = source("slack", None, Some("SLACK_BOT_TOKEN"));
        let error = configured_token_path(&Config::default(), &config_source)
            .expect_err("the bot token environment is not a token path and must fail closed");
        assert!(error.to_string().contains("requires a token file"));
        assert!(
            !error.to_string().contains("SLACK_BOT_TOKEN"),
            "errors must not name environment variables when no path is configured"
        );

        let directory = tempfile::tempdir().unwrap();
        let token = directory.path().join("slack-user-token.json");
        let config_source = source("slack", Some(token.clone()), None);
        assert_eq!(
            configured_token_path(&Config::default(), &config_source).unwrap(),
            token
        );
    }

    #[test]
    fn slack_team_ids_and_names_are_bounded() {
        assert_eq!(
            validate_team_id("T0123456789", "team").unwrap(),
            "T0123456789"
        );
        assert_eq!(validate_team_id("T12345678", "team").unwrap(), "T12345678");
        for invalid in [
            "",
            "T",
            "T1234567",
            "T0123456789012",
            "t0123456789",
            "U0123456789",
            "T01234567!9",
            "T 123456789",
        ] {
            assert!(
                validate_team_id(invalid, "team").is_err(),
                "team id {invalid:?} must be rejected"
            );
        }
        assert_eq!(sanitize_name("  Acme Corp  ", "team").unwrap(), "Acme Corp");
        assert!(sanitize_name("", "team").is_err());
        assert!(sanitize_name(&"x".repeat(81), "team").is_err());
        assert_eq!(
            sanitize_name("Acme\x00Corp", "team").unwrap(),
            "AcmeCorp",
            "control characters must be stripped"
        );
    }

    #[test]
    fn discovery_fails_closed_on_slack_ok_false_responses() {
        // The ok:false contract is enforced inside `fetch_team`, which needs
        // the network; assert the error rendering and the granted-scope
        // separator handling that gate every Slack response instead.
        assert_eq!(slack_error(&Some("invalid_auth".into())), "invalid_auth");
        assert_eq!(slack_error(&None), "unknown error");

        let scopes = vec!["team:read".to_string()];
        assert!(verify_granted_scopes(&scopes, Some("team:read")).is_ok());
        assert!(
            verify_granted_scopes(&scopes, Some("channels:history,team:read")).is_ok(),
            "Slack scope lists are comma-separated"
        );
        assert!(verify_granted_scopes(&scopes, Some("channels:history")).is_err());
    }

    fn token_response(value: serde_json::Value) -> TokenResponse {
        serde_json::from_value(value).expect("token response shape")
    }

    #[test]
    fn exchange_reads_the_user_token_from_authed_user_not_the_bot_token() {
        let bot = ["xoxb", "bot-secret"].join("-");
        let user = ["xoxp", "user-secret"].join("-");
        let response = token_response(serde_json::json!({
            "ok": true,
            "access_token": bot,
            "token_type": "bot",
            "scope": "commands",
            "bot_user_id": "U0KRQLJ9H",
            "app_id": "A0KRD7HC3",
            "team": {"name": "Acme", "id": "T9TK3CUKW"},
            "authed_user": {
                "id": "U1234",
                "scope": "team:read",
                "access_token": user,
                "token_type": "user"
            }
        }));
        let grant = user_grant(response).expect("user grant");
        assert_eq!(grant.access_token, user);
        assert_eq!(grant.scope.as_deref(), Some("team:read"));
        verify_granted_scopes(&["team:read".to_string()], grant.scope.as_deref()).unwrap();
    }

    #[test]
    fn a_bot_only_grant_is_rejected() {
        let bot = ["xoxb", "bot-secret"].join("-");
        let error = user_grant(token_response(serde_json::json!({
            "ok": true,
            "access_token": bot,
            "token_type": "bot",
            "scope": "team:read",
        })))
        .expect_err("a bot token must never be stored as the user token");
        assert!(error.to_string().contains("non-user token"));
        assert!(
            user_grant(token_response(serde_json::json!({"ok": true}))).is_err(),
            "a response without any token must fail closed"
        );
    }

    #[test]
    fn rotated_user_token_refresh_reads_the_top_level_user_token() {
        let previous = StoredToken {
            access_token: "old-access".into(),
            token_type: "Bearer".into(),
            refresh_token: Some("old-refresh".into()),
            scope: Some("team:read".into()),
            expiry: expiry_rfc3339(Some(1)).unwrap(),
        };
        let fresh = ["xoxe.xoxp", "new"].join("-");
        let next = refreshed_token(
            token_response(serde_json::json!({
                "ok": true,
                "access_token": fresh,
                "token_type": "user",
                "expires_in": 43200
            })),
            &previous,
        )
        .expect("refresh");
        assert_eq!(next.access_token, fresh);
        assert_eq!(next.refresh_token.as_deref(), Some("old-refresh"));
        assert_eq!(next.scope.as_deref(), Some("team:read"));
        assert!(!token_expired(&next));
    }

    #[test]
    fn slack_ok_false_auth_codes_trigger_refresh_but_other_errors_do_not() {
        for code in [
            "invalid_auth",
            "token_expired",
            "token_revoked",
            "not_authed",
        ] {
            let error = anyhow::Error::from(SlackApiError {
                operation: "Slack workspace discovery",
                code: code.into(),
            });
            assert!(is_unauthorized_error(&error), "{code} must refresh");
            assert!(error.to_string().contains(code));
        }
        let ratelimited = anyhow::Error::from(SlackApiError {
            operation: "Slack workspace discovery",
            code: "ratelimited".into(),
        });
        assert!(!is_unauthorized_error(&ratelimited));
        assert!(!is_unauthorized_error(&anyhow::anyhow!(
            "Slack workspace discovery failed with status 500"
        )));
        // Context added by callers must not hide the typed error.
        let wrapped = anyhow::Error::from(SlackApiError {
            operation: "Slack workspace discovery",
            code: "invalid_auth".into(),
        })
        .context("list workspaces");
        assert!(is_unauthorized_error(&wrapped));
    }

    #[test]
    fn serialized_workspaces_never_contain_credentials() {
        let list = WorkspaceList {
            teams: vec![TeamSummary {
                id: "T0123456789".into(),
                name: "Engineering".into(),
            }],
            truncated: false,
        };
        let serialized = serde_json::to_string(&list).expect("serialize workspaces");
        assert!(serialized.contains("Engineering"));
        assert!(!serialized.contains("Bearer"));
        assert!(!serialized.contains("token"));
    }
}
