use std::{net::SocketAddr, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use cortana::{
    auth::{ManagedPrincipalEdit, local_owner_token},
    config::Config,
};

#[derive(Debug, Subcommand)]
pub(crate) enum PrincipalAction {
    /// Show managed principals without credentials.
    List,
    /// Create a principal and print its token once.
    Mint {
        principal: String,
        #[arg(long = "scope", value_delimiter = ',', default_values = ["query", "status"])]
        scopes: Vec<String>,
        #[arg(long = "acl", value_delimiter = ',')]
        acl: Vec<String>,
    },
    /// Replace an active principal's token and print its replacement once.
    Rotate { principal: String },
    /// Revoke an active token immediately.
    Revoke { principal: String },
}

pub(crate) async fn manage(
    config_path: Option<&Path>,
    address: SocketAddr,
    action: &PrincipalAction,
) -> Result<()> {
    let edit = match action {
        PrincipalAction::List => None,
        PrincipalAction::Mint {
            principal,
            scopes,
            acl,
        } => Some(ManagedPrincipalEdit::Mint {
            principal: principal.clone(),
            scopes: scopes.clone(),
            acl: acl.clone(),
        }),
        PrincipalAction::Rotate { principal } => Some(ManagedPrincipalEdit::Rotate {
            principal: principal.clone(),
        }),
        PrincipalAction::Revoke { principal } => Some(ManagedPrincipalEdit::Revoke {
            principal: principal.clone(),
        }),
    };
    let result = request(config_path, address, edit).await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

pub(crate) async fn request(
    config_path: Option<&Path>,
    address: SocketAddr,
    edit: Option<ManagedPrincipalEdit>,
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
    let endpoint = format!("http://{address}/v1/auth/principals");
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
