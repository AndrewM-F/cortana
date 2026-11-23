use std::{net::SocketAddr, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use cortana::{
    auth::{ManagedPrincipalEdit, local_owner_token},
    config::{Config, GITLAB_ISSUER, GitLabUserIdentity},
};

#[derive(Debug, Subcommand)]
pub(crate) enum PrincipalAction {
    /// Show managed principals without credentials.
    List {
        #[arg(long)]
        user: Option<String>,
    },
    /// Create a principal and print its token once.
    Mint {
        principal: String,
        #[arg(long)]
        user: Option<String>,
        #[arg(long, requires = "user")]
        gitlab_user_id: Option<i64>,
        #[arg(long, requires = "gitlab_user_id")]
        gitlab_issuer: Option<String>,
        #[arg(long = "scope", value_delimiter = ',', default_values = ["query", "status"])]
        scopes: Vec<String>,
        #[arg(long = "acl", value_delimiter = ',')]
        acl: Vec<String>,
    },
    /// Replace an active principal's token and print its replacement once.
    Rotate { principal: String },
    /// Revoke an active token immediately.
    Revoke { principal: String },
    /// Revoke all of a user's managed tokens in one change.
    RevokeUser { user: String },
}

pub(crate) async fn manage(
    config_path: Option<&Path>,
    address: SocketAddr,
    action: &PrincipalAction,
) -> Result<()> {
    let edit = match action {
        PrincipalAction::List { .. } => None,
        PrincipalAction::Mint {
            principal,
            user,
            gitlab_user_id,
            gitlab_issuer,
            scopes,
            acl,
        } => Some(ManagedPrincipalEdit::Mint {
            principal: principal.clone(),
            user: user.clone(),
            gitlab_user: gitlab_user_id.map(|user_id| GitLabUserIdentity {
                issuer: gitlab_issuer
                    .clone()
                    .unwrap_or_else(|| GITLAB_ISSUER.into()),
                user_id,
            }),
            scopes: scopes.clone(),
            acl: acl.clone(),
        }),
        PrincipalAction::Rotate { principal } => Some(ManagedPrincipalEdit::Rotate {
            principal: principal.clone(),
        }),
        PrincipalAction::Revoke { principal } => Some(ManagedPrincipalEdit::Revoke {
            principal: principal.clone(),
        }),
        PrincipalAction::RevokeUser { user } => {
            Some(ManagedPrincipalEdit::RevokeUser { user: user.clone() })
        }
    };
    let user = match action {
        PrincipalAction::List { user } => user.as_deref(),
        _ => None,
    };
    let result = request(config_path, address, edit, user).await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

pub(crate) async fn request(
    config_path: Option<&Path>,
    address: SocketAddr,
    edit: Option<ManagedPrincipalEdit>,
    user: Option<&str>,
) -> Result<serde_json::Value> {
    ensure!(
        address.ip().is_loopback(),
        "principal management requires a loopback address"
    );
    let mut config = Config::load(config_path)?;
    config.load_environment()?;
    let token = local_owner_token(&config)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    let mut endpoint = reqwest::Url::parse(&format!("http://{address}/v1/auth/principals"))?;
    if let Some(user) = user {
        endpoint.query_pairs_mut().append_pair("user", user);
    }
    let response = match edit {
        Some(edit) => client.post(endpoint).json(&edit),
        None => client.get(endpoint),
    }
    .bearer_auth(token)
    .send()
    .await
    .context("contact the running Cortana API")?;
    let status = response.status();
    ensure!(
        status.is_success(),
        "Cortana principal request failed with HTTP {status}"
    );
    response
        .json()
        .await
        .context("read the Cortana principal receipt")
}
