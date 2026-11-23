use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use cortana::{
    auth::ManagedPrincipalEdit,
    config::default_config_path,
    oauth_common::{reject_symlink_components, write_owner_only_file},
};
use fs2::FileExt;
use serde_json::{Map, Value, json};
use toml_edit::{DocumentMut, Item, Table};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Client {
    ClaudeCode,
    Codex,
    Adea,
}

impl Client {
    fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Adea => "adea",
        }
    }

    fn config_path(self) -> Result<PathBuf> {
        let home = dirs::home_dir().context("could not locate your home directory")?;
        Ok(match self {
            Self::ClaudeCode | Self::Adea => home.join(".claude.json"),
            Self::Codex => std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"))
                .join("config.toml"),
        })
    }
}

#[derive(Debug, Args)]
pub(crate) struct ConnectArgs {
    #[arg(value_enum)]
    client: Client,
    /// Override the destination client configuration file.
    #[arg(long)]
    client_config: Option<PathBuf>,
    /// Print the proposed addition without issuing a token or changing files.
    #[arg(long)]
    dry_run: bool,
    /// Use local stdio instead of HTTP.
    #[arg(long, conflicts_with_all = ["url", "token_stdin"])]
    stdio: bool,
    /// Address of the local Cortana service.
    #[arg(long, default_value = "127.0.0.1:7331")]
    address: SocketAddr,
    /// Remote HTTPS MCP URL. Supply its issued token on stdin.
    #[arg(long, requires = "token_stdin")]
    url: Option<reqwest::Url>,
    /// Read a previously issued token from stdin instead of issuing one here.
    #[arg(long)]
    token_stdin: bool,
    /// Workspace ACL labels for a newly issued read-only principal.
    #[arg(long = "acl", value_delimiter = ',')]
    acl: Vec<String>,
}

pub(crate) async fn configure(config_path: Option<&Path>, args: &ConnectArgs) -> Result<()> {
    let client = args.client;
    let path = args
        .client_config
        .clone()
        .map(Ok)
        .unwrap_or_else(|| client.config_path())?;
    let config_path = config_path
        .map(Path::to_owned)
        .unwrap_or_else(default_config_path);
    let config_path = std::path::absolute(config_path)?;
    let transport = if args.stdio {
        Transport::Stdio {
            command: std::env::current_exe()?,
            arguments: vec![
                "--config".to_owned(),
                config_path
                    .to_str()
                    .context("non-UTF-8 Cortana config path")?
                    .to_owned(),
                "mcp".to_owned(),
                "--token-env".to_owned(),
                "CORTANA_AGENT_TOKEN".to_owned(),
            ],
        }
    } else {
        let url = args
            .url
            .clone()
            .map(Ok)
            .unwrap_or_else(|| format!("http://{}/mcp", args.address).parse())?;
        validate_url(&url)?;
        Transport::Http(url)
    };
    let path = std::path::absolute(path)?;
    reject_symlink_components(&path)?;
    if args.dry_run {
        let before = read_config(&path)?;
        add_entry(client, &before, &transport, "<issued token>")?;
        let addition = add_entry(client, "", &transport, "<issued token>")?;
        println!(
            "{}\n{}",
            path.display(),
            addition
                .lines()
                .map(|line| format!("+ {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        return Ok(());
    }

    let parent = path
        .parent()
        .context("client configuration has no parent")?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("invalid client configuration name")?;
    let lock_path = parent.join(format!(".{file_name}.cortana.lock"));
    reject_symlink_components(&lock_path)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.lock_exclusive()?;
    let before = read_config(&path)?;
    add_entry(client, &before, &transport, "<issued token>")?;
    let (token, issued_principal) = if args.token_stdin {
        let mut value = String::new();
        io::stdin().lock().take(257).read_to_string(&mut value)?;
        let token = value.trim();
        ensure!(
            (43..=256).contains(&token.len())
                && token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
            "stdin must contain one valid Cortana bearer token"
        );
        (token.to_owned(), None)
    } else {
        let principal = format!("{}-{}", args.client.name(), uuid::Uuid::new_v4().simple());
        let edit = ManagedPrincipalEdit::Mint {
            principal: principal.clone(),
            user: None,
            gitlab_user: None,
            scopes: vec!["query".into(), "status".into()],
            acl: args.acl.clone(),
        };
        let receipt =
            super::principals::request(Some(&config_path), args.address, Some(edit), None).await?;
        let token = receipt["token"]
            .as_str()
            .context("missing issued token")?
            .to_owned();
        (token, Some(principal))
    };

    let edit = read_config(&path)
        .and_then(|current| {
            ensure!(
                current == before,
                "client configuration changed while issuing the token"
            );
            add_entry(client, &before, &transport, &token)
        })
        .and_then(|body| {
            write_owner_only_file(
                &path,
                body.as_bytes(),
                "client MCP configuration",
                "cortana-connect",
            )
        });
    if let Err(error) = edit {
        if let Some(principal) = issued_principal {
            let rollback = super::principals::request(
                Some(&config_path),
                args.address,
                Some(ManagedPrincipalEdit::Revoke {
                    principal: principal.clone(),
                }),
                None,
            )
            .await;
            if rollback.is_err() {
                return Err(error.context(format!("could not revoke unused principal {principal}")));
            }
        }
        return Err(error);
    }
    println!("Configured Cortana in {}", path.display());
    if matches!(args.client, Client::Adea) {
        println!(
            "Adea uses this entry when the Claude Code harness has Use my Claude settings enabled."
        );
    }
    if let Some(principal) = issued_principal {
        println!("Read-only principal {principal}");
    }
    Ok(())
}

enum Transport {
    Http(reqwest::Url),
    Stdio {
        command: PathBuf,
        arguments: Vec<String>,
    },
}

fn read_config(path: &Path) -> Result<String> {
    match fs::File::open(path) {
        Ok(file) => {
            let mut contents = String::new();
            file.take(1024 * 1024 + 1).read_to_string(&mut contents)?;
            ensure!(
                contents.len() <= 1024 * 1024,
                "client configuration exceeds one MiB"
            );
            Ok(contents)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).context("read client configuration"),
    }
}

fn validate_url(url: &reqwest::Url) -> Result<()> {
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && loopback))
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "MCP needs an HTTPS URL or a loopback HTTP URL without embedded credentials, query or fragment"
    );
    Ok(())
}

fn add_entry(client: Client, body: &str, transport: &Transport, token: &str) -> Result<String> {
    let authorization = format!("Bearer {token}");
    match client {
        Client::ClaudeCode | Client::Adea => {
            let mut doc: Map<String, Value> = if body.trim().is_empty() {
                Map::new()
            } else {
                serde_json::from_str(body)
                    .map_err(|_| anyhow::anyhow!("invalid Claude Code configuration"))?
            };
            let servers = doc
                .entry("mcpServers")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("Claude Code mcpServers is not a JSON object")?;
            ensure!(
                !servers.contains_key("cortana"),
                "Claude Code already has a Cortana MCP entry"
            );
            let entry = match transport {
                Transport::Http(url) => {
                    json!({"type":"http","url":url.as_str(),"headers":{"Authorization":authorization}})
                }
                Transport::Stdio { command, arguments } => {
                    json!({"type":"stdio","command":command,"args":arguments,"env":{"CORTANA_AGENT_TOKEN":token}})
                }
            };
            servers.insert("cortana".into(), entry);
            Ok(format!("{}\n", serde_json::to_string_pretty(&doc)?))
        }
        Client::Codex => {
            let mut doc: DocumentMut = body
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid Codex configuration"))?;
            let servers = doc
                .entry("mcp_servers")
                .or_insert(Item::Table(Table::new()))
                .as_table_mut()
                .context("Codex mcp_servers must be a TOML table")?;
            ensure!(
                !servers.contains_key("cortana"),
                "Codex already has a Cortana MCP entry"
            );
            let mut entry = Table::new();
            match transport {
                Transport::Http(url) => {
                    entry.insert("url", toml_edit::value(url.as_str()));
                    let mut headers = Table::new();
                    headers.insert("Authorization", toml_edit::value(authorization));
                    entry.insert("http_headers", Item::Table(headers));
                }
                Transport::Stdio { command, arguments } => {
                    entry.insert(
                        "command",
                        toml_edit::value(command.to_str().context("non-UTF-8 Cortana CLI path")?),
                    );
                    let arguments = arguments
                        .iter()
                        .map(String::as_str)
                        .collect::<toml_edit::Array>();
                    entry.insert("args", toml_edit::value(arguments));
                    let mut environment = Table::new();
                    environment.insert("CORTANA_AGENT_TOKEN", toml_edit::value(token));
                    entry.insert("env", Item::Table(environment));
                }
            }
            servers.insert("cortana", Item::Table(entry));
            Ok(doc.to_string())
        }
    }
}
