//! Discord Desktop RPC authorization and read-only message discovery.
//!
//! Cortana intentionally uses Discord’s supported local RPC surface instead of
//! scraping a signed-in account through private REST endpoints. The
//! operator authorizes Cortana in the running Discord desktop client with the
//! `rpc`, `identify`, and `messages.read` scopes. RPC exposes only the guilds,
//! channels, and messages the signed-in client can access.
//!
//! The transport is a Unix socket (`discord-ipc-N`) on macOS and Linux and a
//! named pipe (`\\.\pipe\discord-ipc-N`) on Windows. Both carry the same
//! frames: a little-endian opcode and length, then a JSON body.

#[cfg(unix)]
use std::path::PathBuf;
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
#[cfg(any(unix, windows))]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{
    config::{Config, SourceConfig},
    oauth_common::{self, ClientCredentials as ClientFile, MAX_CREDENTIAL_BYTES},
};

#[cfg(any(unix, windows))]
const RPC_VERSION: u32 = 1;
#[cfg(any(unix, windows))]
const OP_HANDSHAKE: u32 = 0;
#[cfg(any(unix, windows))]
const OP_FRAME: u32 = 1;
#[cfg(any(unix, windows))]
const OP_CLOSE: u32 = 2;
#[cfg(any(unix, windows))]
const OP_PING: u32 = 3;
#[cfg(any(unix, windows))]
const OP_PONG: u32 = 4;
#[cfg(any(unix, windows))]
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 100;
const MAX_SNOWFLAKE_CHARS: usize = 20;
const MAX_GUILDS: usize = 100;
const MAX_CHANNELS_PER_GUILD: usize = 100;
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// `AUTHORIZE` waits while the operator reads and accepts Discord's consent
/// prompt, so it gets the same five minute window as browser OAuth instead
/// of the 30 second deadline for machine-answered RPC commands.
const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Discord access tokens last seven days when `expires_in` is omitted.
const DEFAULT_TOKEN_LIFETIME_SECONDS: u64 = 604_800;
const TOKEN_ENDPOINT: &str = "https://discord.com/api/oauth2/token";
/// Discord requires the redirect URI used by the token exchange to match one
/// registered on the application. The desktop RPC flow returns the code over
/// the local socket, so no listener is needed for this loopback placeholder.
/// Register this exact URI in the application's OAuth2 settings.
const REDIRECT_URI: &str = "http://127.0.0.1/callback";
const IDENTIFY_SCOPE: &str = "identify";
const RPC_SCOPE: &str = "rpc";
const MESSAGES_READ_SCOPE: &str = "messages.read";

#[derive(Debug, Serialize)]
pub struct AuthorizationOutcome {
    pub source: String,
    pub project: String,
    pub scopes: Vec<String>,
    pub token_path: String,
    pub authorized: bool,
}

#[derive(Debug, Serialize)]
pub struct ServerList {
    pub guilds: Vec<ServerSummary>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct ServerSummary {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct ChannelList {
    pub guilds: Vec<GuildChannels>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct GuildChannels {
    pub id: String,
    pub name: String,
    pub channels: Vec<ChannelSummary>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct ChannelSummary {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default = "default_token_type")]
    token_type: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredToken {
    access_token: String,
    token_type: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    expiry: String,
}

#[derive(Debug, Deserialize)]
struct RpcResponse {
    #[cfg(any(unix, windows))]
    #[serde(default)]
    cmd: Option<String>,
    #[cfg(any(unix, windows))]
    #[serde(default)]
    evt: Option<String>,
    #[cfg(any(unix, windows))]
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    data: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct RpcGuild {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct RpcChannel {
    id: String,
    name: String,
    #[serde(rename = "type")]
    channel_type: u64,
}

/// Authorize the configured source through Discord Desktop RPC. No browser
/// redirect or pasted credential is involved; Discord displays its own consent
/// prompt in the running desktop client.
pub async fn authorize(config: &Config, selected: &str) -> Result<AuthorizationOutcome> {
    let source = configured_source(config, selected)?;
    let token_path = configured_token_path(source)?;
    let client_path = oauth_common::required_secure_path(
        "Discord",
        source,
        source.oauth_client.as_ref(),
        "OAuth client",
    )?;
    crate::oauth_common::ensure_outside_filesystem_roots("Discord", config, &token_path, "token")?;
    crate::oauth_common::ensure_outside_filesystem_roots(
        "Discord",
        config,
        client_path,
        "OAuth client",
    )?;
    anyhow::ensure!(
        token_path != client_path,
        "Discord token and OAuth client paths must differ"
    );
    let client = oauth_common::read_client_credentials(client_path, "Discord")?;

    let mut rpc = RpcClient::connect(&client.client_id).await?;
    let scopes = vec![
        RPC_SCOPE.to_string(),
        IDENTIFY_SCOPE.to_string(),
        MESSAGES_READ_SCOPE.to_string(),
    ];
    let authorize = rpc
        .command(
            "AUTHORIZE",
            serde_json::json!({
                "client_id": client.client_id,
                "scopes": scopes,
            }),
        )
        .await?;
    let code = authorize
        .data
        .get("code")
        .and_then(serde_json::Value::as_str)
        .context("Discord RPC authorization did not return a code")?;
    let token = exchange_code(&client, code).await?;
    persist_token(&token_path, &token)?;

    Ok(AuthorizationOutcome {
        source: source.name.clone(),
        project: source.project.clone(),
        scopes,
        token_path: token_path.display().to_string(),
        authorized: true,
    })
}

/// List guilds visible to the authorized Discord desktop client.
pub async fn list_servers(config: &Config, selected: &str) -> Result<ServerList> {
    let source = configured_source(config, selected)?;
    let token_path = configured_token_path(source)?;
    let client = read_client_file(source)?;
    let token = read_authorized_token(config, &client, &token_path).await?;
    let mut rpc = RpcClient::connect(&client.client_id).await?;
    rpc.authenticate(&token.access_token).await?;
    let response = rpc.command("GET_GUILDS", serde_json::json!({})).await?;
    parse_guilds(&response.data)
}

/// List bounded guild/channel metadata visible to the authorized desktop
/// client. This does not read message content.
pub async fn list_channels(config: &Config, selected: &str) -> Result<ChannelList> {
    let source = configured_source(config, selected)?;
    let token_path = configured_token_path(source)?;
    let client = read_client_file(source)?;
    let token = read_authorized_token(config, &client, &token_path).await?;
    let mut rpc = RpcClient::connect(&client.client_id).await?;
    rpc.authenticate(&token.access_token).await?;
    let guild_response = rpc.command("GET_GUILDS", serde_json::json!({})).await?;
    let guilds = parse_guilds(&guild_response.data)?;
    let assigned = source
        .servers
        .iter()
        .map(String::as_str)
        .collect::<std::collections::HashSet<_>>();
    let mut result = Vec::new();
    let mut truncated = guilds.truncated;
    for guild in guilds.guilds.into_iter().take(MAX_GUILDS) {
        if !assigned.is_empty() && !assigned.contains(guild.id.as_str()) {
            continue;
        }
        let response = rpc
            .command("GET_CHANNELS", serde_json::json!({"guild_id": guild.id}))
            .await?;
        let channels = response
            .data
            .get("channels")
            .and_then(serde_json::Value::as_array)
            .context("Discord RPC returned invalid channel data")?;
        let channels_truncated = channels.len() >= MAX_CHANNELS_PER_GUILD;
        truncated |= channels_truncated;
        let mut summaries = Vec::new();
        for channel in channels.iter().take(MAX_CHANNELS_PER_GUILD) {
            let channel: RpcChannel = serde_json::from_value(channel.clone())
                .context("Discord RPC returned an invalid channel")?;
            summaries.push(ChannelSummary {
                id: validate_snowflake(&channel.id, "channel")?,
                name: sanitize_name(&channel.name, "channel")?,
                kind: channel_kind(channel.channel_type).to_string(),
            });
        }
        result.push(GuildChannels {
            id: guild.id,
            name: guild.name,
            channels: summaries,
            truncated: channels_truncated,
        });
    }
    Ok(ChannelList {
        guilds: result,
        truncated,
    })
}

fn parse_guilds(value: &serde_json::Value) -> Result<ServerList> {
    let guilds = value
        .get("guilds")
        .and_then(serde_json::Value::as_array)
        .context("Discord RPC returned invalid guild data")?;
    let truncated = guilds.len() >= MAX_GUILDS;
    let mut result = Vec::new();
    for guild in guilds.iter().take(MAX_GUILDS) {
        let guild: RpcGuild = serde_json::from_value(guild.clone())
            .context("Discord RPC returned an invalid guild")?;
        result.push(ServerSummary {
            id: validate_snowflake(&guild.id, "guild")?,
            name: sanitize_name(&guild.name, "guild")?,
        });
    }
    Ok(ServerList {
        guilds: result,
        truncated,
    })
}

async fn exchange_code(client: &ClientFile, code: &str) -> Result<StoredToken> {
    let client_secret = client.client_secret.as_deref().context(
        "Discord OAuth client JSON must include client_secret for the authorization-code exchange",
    )?;
    let form = vec![
        ("client_id", client.client_id.as_str()),
        ("code", code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", REDIRECT_URI),
        ("client_secret", client_secret),
    ];
    let token: TokenResponse =
        oauth_common::post_token_form(TOKEN_ENDPOINT, &form, "Discord", "token exchange").await?;
    oauth_common::validate_credential(
        "Discord access token",
        &token.access_token,
        MAX_CREDENTIAL_BYTES,
    )?;
    if let Some(refresh) = token.refresh_token.as_deref() {
        oauth_common::validate_credential("Discord refresh token", refresh, MAX_CREDENTIAL_BYTES)?;
    }
    let expires = token.expires_in.unwrap_or(DEFAULT_TOKEN_LIFETIME_SECONDS);
    Ok(StoredToken {
        access_token: token.access_token,
        token_type: token.token_type,
        refresh_token: token.refresh_token,
        scope: token.scope,
        expiry: oauth_common::expiry_after_seconds(expires, "Discord")?,
    })
}

async fn read_authorized_token(
    config: &Config,
    client: &ClientFile,
    token_path: &Path,
) -> Result<StoredToken> {
    crate::oauth_common::ensure_outside_filesystem_roots("Discord", config, token_path, "token")?;
    let mut token = read_token(token_path)?;
    if !token_expired(&token) {
        return Ok(token);
    }
    let refresh_token = token.refresh_token.as_deref().context(
        "Discord authorization cannot be refreshed and its token has expired; run `cortana authorize-discord` again",
    )?;
    let mut form = vec![
        ("client_id", client.client_id.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];
    if let Some(secret) = client.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let refreshed: TokenResponse =
        oauth_common::post_token_form(TOKEN_ENDPOINT, &form, "Discord", "token refresh").await?;
    oauth_common::validate_credential(
        "Discord access token",
        &refreshed.access_token,
        MAX_CREDENTIAL_BYTES,
    )?;
    if let Some(refresh) = refreshed.refresh_token.as_deref() {
        oauth_common::validate_credential("Discord refresh token", refresh, MAX_CREDENTIAL_BYTES)?;
    }
    token.access_token = refreshed.access_token;
    token.token_type = refreshed.token_type;
    token.refresh_token = refreshed
        .refresh_token
        .or_else(|| token.refresh_token.clone());
    token.scope = refreshed.scope.or_else(|| token.scope.clone());
    token.expiry = oauth_common::expiry_after_seconds(
        refreshed
            .expires_in
            .unwrap_or(DEFAULT_TOKEN_LIFETIME_SECONDS),
        "Discord",
    )?;
    persist_token(token_path, &token)?;
    Ok(token)
}

fn token_expired(token: &StoredToken) -> bool {
    let Ok(expiry) = DateTime::parse_from_rfc3339(&token.expiry) else {
        return true;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    // Refresh slightly early so a long RPC discovery cannot cross expiry.
    expiry.timestamp() <= now.saturating_add(60)
}

fn persist_token(path: &Path, token: &StoredToken) -> Result<()> {
    let body = serde_json::to_vec_pretty(token)?;
    oauth_common::write_owner_only_file(
        path,
        &body,
        "Discord RPC token",
        "cortana-discord-rpc-token",
    )
}

fn read_token(path: &Path) -> Result<StoredToken> {
    let body = oauth_common::read_private_file(
        path,
        "Discord RPC token",
        oauth_common::MAX_TOKEN_FILE_BYTES,
    )?;
    let token: StoredToken = serde_json::from_slice(&body)
        .context("Discord RPC token JSON is invalid; authorize Discord again")?;
    oauth_common::validate_credential(
        "Discord access token",
        &token.access_token,
        MAX_CREDENTIAL_BYTES,
    )?;
    Ok(token)
}

fn read_client_file(source: &SourceConfig) -> Result<ClientFile> {
    let path = oauth_common::required_secure_path(
        "Discord",
        source,
        source.oauth_client.as_ref(),
        "OAuth client",
    )?;
    oauth_common::read_client_credentials(path, "Discord")
}

fn configured_source<'a>(config: &'a Config, selected: &str) -> Result<&'a SourceConfig> {
    let source =
        oauth_common::configured_source(config, selected, "Discord", |kind| kind == "discord")?;
    anyhow::ensure!(
        source.token.is_some() && source.oauth_client.is_some(),
        "source `{}` requires a Discord RPC token file and OAuth client path",
        source.name
    );
    Ok(source)
}

fn configured_token_path(source: &SourceConfig) -> Result<std::path::PathBuf> {
    oauth_common::explicit_token_path("Discord", source)
}

fn validate_snowflake(value: &str, label: &str) -> Result<String> {
    anyhow::ensure!(
        !value.is_empty()
            && value.len() <= MAX_SNOWFLAKE_CHARS
            && value.bytes().all(|byte| byte.is_ascii_digit()),
        "Discord {label} returned an invalid id"
    );
    anyhow::ensure!(
        value.parse::<u64>().is_ok_and(|value| value > 0),
        "Discord {label} returned an invalid id"
    );
    Ok(value.to_string())
}

fn sanitize_name(value: &str, label: &str) -> Result<String> {
    let value = value
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    anyhow::ensure!(
        !value.is_empty() && value.chars().count() <= MAX_NAME_CHARS,
        "Discord {label} returned an invalid name"
    );
    Ok(value)
}

fn channel_kind(channel_type: u64) -> &'static str {
    match channel_type {
        0 => "text",
        2 => "voice",
        4 => "category",
        5 => "announcement",
        10 => "announcement-thread",
        11 => "public-thread",
        12 => "private-thread",
        13 => "stage",
        14 => "directory",
        15 => "forum",
        16 => "media",
        _ => "other",
    }
}

/// Response deadline for one RPC command: interactive consent gets the long
/// window, everything else the short machine deadline.
#[cfg_attr(not(unix), allow(dead_code))]
fn command_timeout(cmd: &str) -> Duration {
    if cmd == "AUTHORIZE" {
        AUTHORIZE_TIMEOUT
    } else {
        RPC_TIMEOUT
    }
}

fn default_token_type() -> String {
    "Bearer".into()
}

/// The byte stream to the Discord client: a Unix socket or a Windows named pipe.
#[cfg(any(unix, windows))]
trait RpcStream: AsyncRead + AsyncWrite + Unpin + Send {}

#[cfg(any(unix, windows))]
impl<T: AsyncRead + AsyncWrite + Unpin + Send> RpcStream for T {}

#[cfg(any(unix, windows))]
struct RpcClient {
    stream: Box<dyn RpcStream>,
}

#[cfg(any(unix, windows))]
impl RpcClient {
    #[cfg(unix)]
    async fn connect(client_id: &str) -> Result<Self> {
        for path in socket_paths() {
            if let Ok(Ok(stream)) =
                tokio::time::timeout(RPC_TIMEOUT, tokio::net::UnixStream::connect(&path)).await
            {
                return Self::handshake(Box::new(stream), client_id, RPC_TIMEOUT).await;
            }
        }
        bail!("Discord Desktop RPC is unavailable; start Discord and authorize Cortana");
    }

    /// Discord Desktop on Windows serves RPC on `\\.\pipe\discord-ipc-0`
    /// through `-9`, one per running client. Opening a client end does not
    /// block, so no connect deadline is needed; a busy or missing pipe is
    /// skipped like a missing socket.
    #[cfg(windows)]
    async fn connect(client_id: &str) -> Result<Self> {
        for name in pipe_names() {
            if let Ok(pipe) = tokio::net::windows::named_pipe::ClientOptions::new().open(&name) {
                return Self::handshake(Box::new(pipe), client_id, RPC_TIMEOUT).await;
            }
        }
        bail!("Discord Desktop RPC is unavailable; start Discord and authorize Cortana");
    }

    async fn handshake(
        stream: Box<dyn RpcStream>,
        client_id: &str,
        timeout: Duration,
    ) -> Result<Self> {
        let mut client = Self { stream };
        let ready = match tokio::time::timeout(timeout, async {
            client
                .send(
                    OP_HANDSHAKE,
                    serde_json::json!({"v": RPC_VERSION, "client_id": client_id}),
                )
                .await?;
            client.read_response().await
        })
        .await
        {
            Ok(result) => result?,
            Err(_) => bail!(
                "Discord RPC handshake timed out after {} seconds",
                timeout.as_secs_f32()
            ),
        };
        anyhow::ensure!(
            ready.evt.as_deref() == Some("READY"),
            "Discord RPC handshake failed"
        );
        Ok(client)
    }

    async fn authenticate(&mut self, access_token: &str) -> Result<()> {
        let response = self
            .command(
                "AUTHENTICATE",
                serde_json::json!({"access_token": access_token}),
            )
            .await?;
        anyhow::ensure!(
            response.cmd.as_deref() == Some("AUTHENTICATE"),
            "Discord RPC authentication failed"
        );
        Ok(())
    }

    async fn command(&mut self, cmd: &str, args: serde_json::Value) -> Result<RpcResponse> {
        self.command_with_timeout(cmd, args, command_timeout(cmd))
            .await
    }

    async fn command_with_timeout(
        &mut self,
        cmd: &str,
        args: serde_json::Value,
        response_timeout: Duration,
    ) -> Result<RpcResponse> {
        let nonce = uuid::Uuid::new_v4().to_string();
        match tokio::time::timeout(response_timeout, async {
            self.send(
                OP_FRAME,
                serde_json::json!({"cmd": cmd, "args": args, "nonce": nonce}),
            )
            .await?;
            loop {
                let response = self.read_response().await?;
                if response.nonce.as_deref() == Some(nonce.as_str()) {
                    if response.evt.as_deref() == Some("ERROR") {
                        bail!("Discord RPC {cmd} failed{}", refusal_reason(&response.data));
                    }
                    return Ok(response);
                }
            }
        })
        .await
        {
            Ok(result) => result,
            Err(_) => bail!(
                "Discord RPC {cmd} timed out after {} seconds",
                response_timeout.as_secs_f32()
            ),
        }
    }

    async fn send(&mut self, opcode: u32, payload: serde_json::Value) -> Result<()> {
        self.send_body(opcode, &serde_json::to_vec(&payload)?).await
    }

    async fn send_body(&mut self, opcode: u32, body: &[u8]) -> Result<()> {
        anyhow::ensure!(
            body.len() <= MAX_FRAME_BYTES,
            "Discord RPC request exceeded safety limit"
        );
        self.stream.write_u32_le(opcode).await?;
        self.stream.write_u32_le(body.len() as u32).await?;
        self.stream.write_all(body).await?;
        self.stream.flush().await?;
        Ok(())
    }

    async fn read_response(&mut self) -> Result<RpcResponse> {
        loop {
            let opcode = self.stream.read_u32_le().await?;
            let length = self.stream.read_u32_le().await? as usize;
            anyhow::ensure!(
                length <= MAX_FRAME_BYTES,
                "Discord RPC response exceeded safety limit"
            );
            let mut body = vec![0; length];
            self.stream.read_exact(&mut body).await?;
            match opcode {
                OP_FRAME => {
                    return serde_json::from_slice(&body)
                        .context("Discord RPC returned invalid JSON");
                }
                OP_PING => self.send_body(OP_PONG, &body).await?,
                OP_CLOSE => bail!(
                    "Discord closed the RPC connection{}",
                    refusal_reason(&serde_json::from_slice(&body).unwrap_or_default())
                ),
                _ => bail!("Discord RPC returned an unsupported opcode"),
            }
        }
    }
}

/// `: <message>` from a Discord error or close payload, printable and bounded.
#[cfg(any(unix, windows))]
fn refusal_reason(data: &serde_json::Value) -> String {
    let message = data
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .chars()
        .filter(|character| !character.is_control())
        .take(200)
        .collect::<String>();
    if message.trim().is_empty() {
        String::new()
    } else {
        format!(": {}", message.trim())
    }
}

#[cfg(not(any(unix, windows)))]
struct RpcClient;

#[cfg(not(any(unix, windows)))]
impl RpcClient {
    async fn connect(_client_id: &str) -> Result<Self> {
        bail!("Discord Desktop RPC is supported only on macOS, Linux and Windows desktop builds")
    }

    async fn authenticate(&mut self, _access_token: &str) -> Result<()> {
        bail!("Discord Desktop RPC is supported only on macOS, Linux and Windows desktop builds")
    }

    async fn command(&mut self, _cmd: &str, _args: serde_json::Value) -> Result<RpcResponse> {
        bail!("Discord Desktop RPC is supported only on macOS, Linux and Windows desktop builds")
    }
}

/// A native Discord install creates `discord-ipc-N` directly in the runtime
/// or temporary directory. The Flatpak and Snap packages are sandboxed and
/// create it in their own directory under `XDG_RUNTIME_DIR` instead, so those
/// installs were unreachable before these were probed.
#[cfg(unix)]
const SANDBOXED_SOCKET_DIRS: [&str; 2] = ["app/com.discordapp.Discord", "snap.discord"];

#[cfg(unix)]
fn socket_paths() -> Vec<PathBuf> {
    socket_paths_from(|name| std::env::var_os(name))
}

#[cfg(unix)]
fn socket_paths_from(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for name in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(value) = var(name)
            && !value.is_empty()
        {
            roots.push(PathBuf::from(value));
        }
    }
    roots.push(PathBuf::from("/tmp"));
    roots.dedup();
    // Native sockets first, then the sandboxed packages' directories.
    if let Some(runtime) = var("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        let runtime = PathBuf::from(runtime);
        roots.extend(SANDBOXED_SOCKET_DIRS.iter().map(|dir| runtime.join(dir)));
    }
    roots
        .into_iter()
        .flat_map(|root| (0..10).map(move |index| root.join(format!("discord-ipc-{index}"))))
        .collect()
}

/// The named pipes Discord Desktop listens on under Windows, in the order a
/// client tries them.
#[cfg_attr(not(windows), allow(dead_code))]
fn pipe_names() -> Vec<String> {
    (0..10)
        .map(|index| format!(r"\\.\pipe\discord-ipc-{index}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        AUTHORIZE_TIMEOUT, RPC_TIMEOUT, StoredToken, command_timeout, parse_guilds, pipe_names,
        sanitize_name, token_expired, validate_snowflake,
    };

    #[test]
    fn windows_pipe_names_follow_discord_ipc_numbering() {
        let names = pipe_names();
        assert_eq!(names.len(), 10);
        assert_eq!(names[0], r"\\.\pipe\discord-ipc-0");
        assert_eq!(names[9], r"\\.\pipe\discord-ipc-9");
    }

    #[test]
    fn interactive_authorize_waits_for_consent_but_other_commands_stay_short() {
        assert!(AUTHORIZE_TIMEOUT >= Duration::from_secs(5 * 60));
        assert_eq!(command_timeout("AUTHORIZE"), AUTHORIZE_TIMEOUT);
        for cmd in ["AUTHENTICATE", "GET_GUILDS", "GET_CHANNELS"] {
            assert_eq!(command_timeout(cmd), RPC_TIMEOUT);
        }
    }

    #[test]
    fn guild_payloads_are_bounded_and_sanitized() {
        let payload = serde_json::json!({
            "guilds": [
                {"id": "123456789", "name": " Engineering\u{0000} "}
            ]
        });
        let result = parse_guilds(&payload).expect("valid guild payload");
        assert_eq!(result.guilds[0].id, "123456789");
        assert_eq!(result.guilds[0].name, "Engineering");
        assert!(!result.truncated);
    }

    #[test]
    fn malformed_discord_identifiers_fail_closed() {
        assert!(validate_snowflake("0", "guild").is_err());
        assert!(validate_snowflake("guild-id", "guild").is_err());
        assert!(sanitize_name("\n\t", "guild").is_err());
        assert!(sanitize_name(&"x".repeat(101), "guild").is_err());
    }

    #[test]
    fn guild_payloads_accept_only_the_documented_shape() {
        assert!(parse_guilds(&serde_json::json!([])).is_err());
        assert!(parse_guilds(&serde_json::json!({"guilds": "not-a-list"})).is_err());
    }

    #[test]
    fn expired_discord_tokens_are_detected_with_a_small_safety_window() {
        let expired = StoredToken {
            access_token: "access".into(),
            token_type: "Bearer".into(),
            refresh_token: Some("refresh".into()),
            scope: None,
            expiry: "2000-01-01T00:00:00Z".into(),
        };
        assert!(token_expired(&expired));

        let malformed = StoredToken {
            expiry: "not-a-timestamp".into(),
            ..expired
        };
        assert!(token_expired(&malformed));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn silent_rpc_commands_fail_closed_at_the_response_deadline() {
        let (client, _server) = tokio::net::UnixStream::pair().expect("Unix stream pair");
        let mut rpc = super::RpcClient {
            stream: Box::new(client),
        };
        let error = rpc
            .command_with_timeout(
                "GET_GUILDS",
                serde_json::json!({}),
                Duration::from_millis(1),
            )
            .await
            .expect_err("silent Discord RPC must time out");
        assert!(error.to_string().contains("timed out"));
    }

    #[cfg(unix)]
    #[test]
    fn socket_paths_reach_flatpak_and_snap_discord_after_native_sockets() {
        let paths = super::socket_paths_from(|name| match name {
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".into()),
            "TMPDIR" => Some("".into()),
            _ => None,
        });
        let position = |path: &str| {
            paths
                .iter()
                .position(|candidate| candidate == std::path::Path::new(path))
                .unwrap_or_else(|| panic!("{path} is not probed"))
        };
        let native = position("/run/user/1000/discord-ipc-0");
        let tmp = position("/tmp/discord-ipc-9");
        let flatpak = position("/run/user/1000/app/com.discordapp.Discord/discord-ipc-0");
        let snap = position("/run/user/1000/snap.discord/discord-ipc-9");
        assert!(native < flatpak && tmp < flatpak && flatpak < snap);
        assert_eq!(paths.len(), 40);
    }

    #[cfg(unix)]
    #[test]
    fn socket_paths_skip_sandboxed_dirs_without_a_runtime_dir() {
        let paths = super::socket_paths_from(|name| match name {
            "TMPDIR" => Some("/var/folders/x/T".into()),
            _ => None,
        });
        assert_eq!(paths.len(), 20);
        assert!(paths.iter().all(|path| {
            let text = path.to_string_lossy();
            !text.contains("com.discordapp.Discord") && !text.contains("snap.discord")
        }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn silent_rpc_handshakes_fail_closed_at_the_handshake_deadline() {
        let (client, _server) = tokio::net::UnixStream::pair().expect("Unix stream pair");
        let error = match super::RpcClient::handshake(
            Box::new(client),
            "client-id",
            Duration::from_millis(1),
        )
        .await
        {
            Ok(_) => panic!("silent Discord RPC peer must time out during the handshake"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("handshake timed out"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn blocked_rpc_writes_fail_closed_at_the_response_deadline() {
        let (client, _server) = tokio::net::UnixStream::pair().expect("Unix stream pair");
        let mut rpc = super::RpcClient {
            stream: Box::new(client),
        };
        let payload = "x".repeat(super::MAX_FRAME_BYTES - 1024);
        let error = rpc
            .command_with_timeout(
                "GET_CHANNELS",
                serde_json::json!({"payload": payload}),
                Duration::from_millis(1),
            )
            .await
            .expect_err("a non-reading Discord peer must time out during the write");
        assert!(error.to_string().contains("timed out"));
    }

    /// Read one client frame and return its opcode and body.
    #[cfg(unix)]
    async fn read_frame(stream: &mut tokio::net::UnixStream) -> (u32, serde_json::Value) {
        use tokio::io::AsyncReadExt;
        let opcode = stream.read_u32_le().await.expect("opcode");
        let length = stream.read_u32_le().await.expect("length") as usize;
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.expect("body");
        (opcode, serde_json::from_slice(&body).expect("JSON body"))
    }

    #[cfg(unix)]
    async fn write_frame(
        stream: &mut tokio::net::UnixStream,
        opcode: u32,
        body: serde_json::Value,
    ) {
        use tokio::io::AsyncWriteExt;
        let body = serde_json::to_vec(&body).expect("body");
        stream.write_u32_le(opcode).await.expect("opcode");
        stream
            .write_u32_le(body.len() as u32)
            .await
            .expect("length");
        stream.write_all(&body).await.expect("body");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_closed_handshake_says_why_discord_refused() {
        let (client, mut server) = tokio::net::UnixStream::pair().expect("Unix stream pair");
        let peer = tokio::spawn(async move {
            read_frame(&mut server).await;
            write_frame(
                &mut server,
                2,
                serde_json::json!({"code": 4000, "message": "Invalid Client ID"}),
            )
            .await;
        });
        let error =
            super::RpcClient::handshake(Box::new(client), "client-id", Duration::from_secs(5))
                .await
                .err()
                .expect("closed handshake");
        assert!(error.to_string().contains("Invalid Client ID"), "{error}");
        peer.await.expect("peer");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_ping_while_consent_is_open_is_answered_and_a_denial_is_explained() {
        let (client, mut server) = tokio::net::UnixStream::pair().expect("Unix stream pair");
        let peer = tokio::spawn(async move {
            let (_, request) = read_frame(&mut server).await;
            write_frame(&mut server, 3, serde_json::json!({"beat": 1})).await;
            let (opcode, body) = read_frame(&mut server).await;
            assert_eq!((opcode, body["beat"].as_u64()), (4, Some(1)));
            write_frame(
                &mut server,
                1,
                serde_json::json!({
                    "cmd": "AUTHORIZE",
                    "evt": "ERROR",
                    "nonce": request["nonce"],
                    "data": {"code": 5000, "message": "OAuth2 Error: access_denied"},
                }),
            )
            .await;
        });
        let mut rpc = super::RpcClient {
            stream: Box::new(client),
        };
        let error = rpc
            .command("AUTHORIZE", serde_json::json!({}))
            .await
            .expect_err("denied consent");
        assert!(error.to_string().contains("access_denied"), "{error}");
        peer.await.expect("peer");
    }
}
