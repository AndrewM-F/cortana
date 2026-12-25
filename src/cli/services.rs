use super::*;

/// The workspace build to serve: the directory the caller named, or the build
/// of the checkout it runs in, or the one `scripts/ops/install-local.sh` put
/// beside the binary (`bin/cortana`, `share/cortana/web`).
pub(crate) fn workspace_directory(chosen: Option<&std::path::Path>) -> Result<PathBuf> {
    if let Some(chosen) = chosen {
        return Ok(chosen.to_path_buf());
    }
    let executable = std::env::current_exe()?.canonicalize()?;
    let installed = executable
        .ancestors()
        .nth(2)
        .map(|prefix| prefix.join("share/cortana/web"));
    std::iter::once(PathBuf::from("apps/web/dist"))
        .chain(installed)
        .find(|directory| directory.join("index.html").is_file())
        .context(
            "no workspace build found: name one with --web-dir, or use --no-web for the API alone",
        )
}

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
                let web_dir = workspace_directory(web_dir.as_deref())?;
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
        ServiceAction::Refresh {
            sync_seconds,
            backup_seconds,
            json,
        } => {
            let report = service::refresh(
                config,
                &service::RefreshOptions {
                    config: config_path,
                    sync_seconds: *sync_seconds,
                    backup_seconds: *backup_seconds,
                },
            )?;
            if *json {
                println!("{}", serde_json::to_string(&report)?);
                return Ok(());
            }
            for (names, outcome) in [
                (&report.refreshed, "updated"),
                (
                    &report.postponed,
                    "out of date; in use by a running job, so run this again later",
                ),
                (
                    &report.skipped,
                    "left alone; edited, or installed by another copy of Cortana",
                ),
            ] {
                for name in names {
                    println!("{name}: {outcome}");
                }
            }
            if report.refreshed.is_empty() && report.postponed.is_empty() {
                println!("nothing to update");
            }
            Ok(())
        }
        _ => manage_installed_service(action, Some(config_path)),
    }
}

/// Service actions that never read the Cortana configuration: status,
/// start, stop, restart and uninstall talk only to the service manager, so
/// they run before the configuration is loaded and still work (for example,
/// to stop services) when the configuration is broken. Only `install` and
/// `refresh` need it.
pub(crate) fn manage_installed_service(
    action: &ServiceAction,
    config_path: Option<&std::path::Path>,
) -> Result<()> {
    match action {
        ServiceAction::Install { .. } | ServiceAction::Refresh { .. } => {
            anyhow::bail!("this service action requires the Cortana configuration")
        }
        ServiceAction::Status { json } => {
            let report = service::status()?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let outdated = outdated_services(config_path);
                for item in report.services {
                    println!(
                        "{}: {}{}",
                        item.label,
                        item.state.as_deref().unwrap_or(if item.installed {
                            "not loaded"
                        } else {
                            "not installed"
                        }),
                        if outdated.contains(&item.name) {
                            " (definition out of date; run `cortana service refresh`)"
                        } else {
                            ""
                        }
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

/// An addition to the status, so a configuration that cannot be read only
/// leaves it out.
fn outdated_services(config_path: Option<&std::path::Path>) -> Vec<&'static str> {
    let path = config_path.map_or_else(default_config_path, std::path::Path::to_path_buf);
    let load = || -> Result<Vec<&'static str>> {
        let mut config = Config::load(Some(&path))?;
        config.load_environment()?;
        service::outdated(&config, &path)
    };
    load().unwrap_or_default()
}
