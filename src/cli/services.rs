use super::*;

pub(crate) fn manage_service(
    config: &Config,
    config_path: &std::path::Path,
    action: &ServiceAction,
) -> Result<()> {
    match action {
        ServiceAction::Install {
            web_dir,
            no_web,
            working_directory,
            sync_seconds,
            backup_seconds,
            no_embedding_service,
            enable_sync_service,
            enable_vault_service,
            vault_output,
            vault_workspaces,
            vault_seconds,
        } => {
            if *enable_sync_service {
                ensure_recurring_sync_validated(config)?;
            }
            let web_dir = if *no_web {
                None
            } else {
                Some(web_dir.canonicalize().with_context(|| {
                    format!("workspace directory does not exist: {}", web_dir.display())
                })?)
            };
            let working_directory = working_directory
                .clone()
                .unwrap_or(std::env::current_dir()?)
                .canonicalize()?;
            let vault_output = if *enable_vault_service {
                let output = vault_output.as_ref().context("vault output is required")?;
                let name = output
                    .file_name()
                    .context("vault output must be a named directory")?;
                let parent = output
                    .parent()
                    .context("vault output must have a parent directory")?
                    .canonicalize()
                    .with_context(|| {
                        format!("vault output parent does not exist: {}", output.display())
                    })?;
                let selected = vault_workspaces.iter().cloned().collect::<BTreeSet<_>>();
                anyhow::ensure!(
                    selected.len() == vault_workspaces.len(),
                    "scheduled vault workspaces must be unique"
                );
                for workspace in &selected {
                    anyhow::ensure!(
                        config.workspaces.iter().any(|item| item.id == *workspace),
                        "scheduled vault workspace is not configured: {workspace}"
                    );
                }
                Some(parent.join(name))
            } else {
                anyhow::ensure!(
                    vault_output.is_none() && vault_workspaces.is_empty(),
                    "vault scheduling requires explicit approval"
                );
                None
            };
            service::install(
                config,
                service::InstallOptions {
                    config: &config_path.canonicalize()?,
                    web_dir: web_dir.as_deref(),
                    no_web: *no_web,
                    working_directory: &working_directory,
                    sync_seconds: *sync_seconds,
                    backup_seconds: *backup_seconds,
                    install_embedding: !no_embedding_service
                        && supervisor::uses_local_service(config),
                    install_sync: *enable_sync_service,
                    install_vault: *enable_vault_service,
                    vault_output: vault_output.as_deref(),
                    vault_workspaces,
                    vault_seconds: *vault_seconds,
                },
            )
        }
        _ => manage_installed_service(action),
    }
}

/// Service actions that never read the Cortana configuration: status,
/// start, stop, restart and uninstall talk only to the service manager, so
/// they run before the configuration is loaded and still work (for example,
/// to stop services) when the configuration is broken. Only `install` needs
/// it.
pub(crate) fn manage_installed_service(action: &ServiceAction) -> Result<()> {
    match action {
        ServiceAction::Install { .. } => {
            anyhow::bail!("service install requires the Cortana configuration")
        }
        ServiceAction::Status { json } => {
            let report = service::status()?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                for item in report.services {
                    println!(
                        "{}: {}",
                        item.label,
                        item.state.as_deref().unwrap_or(if item.installed {
                            "not loaded"
                        } else {
                            "not installed"
                        })
                    );
                }
            }
            Ok(())
        }
        ServiceAction::Start { service: name } => service::start(name.as_str()),
        ServiceAction::Stop { service: name } => service::stop(name.as_str()),
        ServiceAction::Restart { service: name } => service::restart(name.as_str()),
        ServiceAction::Uninstall => service::uninstall(),
    }
}
