use super::*;
use cortana::runtime_install::{
    RuntimeArchitecture, RuntimeInstallPlan, RuntimeOperatingSystem, find_installed_runtime,
    install_runtime, uninstall_runtime,
};
use serde_json::{Value, json};
use std::path::{Component, Path};

pub(super) fn bootstrap_plan(
    data_dir: &Path,
    operation: RuntimeOperation,
) -> Result<(RuntimeInstallPlan, Value)> {
    anyhow::ensure!(
        data_dir.is_absolute()
            && data_dir.file_name().is_some()
            && !data_dir
                .components()
                .any(|part| matches!(part, Component::ParentDir | Component::CurDir)),
        "runtime_bootstrap_destination_invalid"
    );
    let os = match std::env::consts::OS {
        "macos" => RuntimeOperatingSystem::Macos,
        "linux" => RuntimeOperatingSystem::Linux,
        "windows" => RuntimeOperatingSystem::Windows,
        _ => anyhow::bail!("runtime_bootstrap_platform_unsupported"),
    };
    let architecture = match std::env::consts::ARCH {
        "aarch64" => RuntimeArchitecture::Aarch64,
        "x86_64" => RuntimeArchitecture::X86_64,
        _ => anyhow::bail!("runtime_bootstrap_platform_unsupported"),
    };
    let plan = RuntimeInstallPlan::python_bootstrap(os, architecture)
        .context("runtime_bootstrap_plan_unavailable")?;
    let archives = plan
        .archives()
        .map(|pin| json!({"name": pin.name, "url": pin.url, "size_bytes": pin.size_bytes, "sha256": pin.sha256}))
        .collect::<Vec<_>>();
    let mut report = json!({
        "contract_version": "cortana.runtime-bootstrap.v1",
        "kind": "plan",
        "operation": match operation { RuntimeOperation::Install => "install", RuntimeOperation::Uninstall => "uninstall" },
        "data_directory_must_exist_before_install": true,
        "os": std::env::consts::OS,
        "architecture": std::env::consts::ARCH,
        "package_id": plan.id(),
        "version": plan.version(),
        "python_version": plan.version().split('-').next().context("runtime_bootstrap_version_invalid")?,
        "data_directory": data_dir,
        "required_executable": plan.required_executable().context("runtime_bootstrap_entrypoint_missing")?,
        "archive_download_bytes": plan.archives().map(|pin| pin.size_bytes).sum::<u64>(),
        "archives": archives,
    });
    report["plan_digest"] = cortana::util::sha256_hex(serde_json::to_vec(&report)?).into();
    Ok((plan, report))
}

pub(crate) async fn manage_runtime(action: &RuntimeAction) -> Result<()> {
    let (data_dir, operation) = match action {
        RuntimeAction::NativePlan { .. }
        | RuntimeAction::NativeStatus { .. }
        | RuntimeAction::NativeInstall { .. }
        | RuntimeAction::NativeUninstall { .. } => {
            return super::runtime_native::manage(action).await;
        }
        RuntimeAction::EnvironmentList { data_dir } => {
            let report = super::runtime_environment_inventory::list(data_dir).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }
        RuntimeAction::EnvironmentUninstallPlan {
            data_dir,
            environment,
        } => {
            let report = super::runtime_environment_remove::plan(data_dir, environment).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }
        RuntimeAction::EnvironmentUninstall {
            data_dir,
            environment,
            accept_plan,
        } => {
            let report =
                super::runtime_environment_remove::uninstall(data_dir, environment, accept_plan)
                    .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }
        RuntimeAction::EnvironmentInstall {
            data_dir,
            resources,
            backend,
            accept_plan,
            cancel_file,
        } => {
            let report = super::runtime_environment::install(
                data_dir,
                resources,
                *backend,
                accept_plan,
                cancel_file.as_deref(),
            )
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }
        RuntimeAction::EnvironmentPlan {
            data_dir,
            resources,
            backend,
        } => {
            let report = super::runtime_environment::prepare(data_dir, resources, *backend).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }
        RuntimeAction::Plan {
            data_dir,
            operation,
        } => (data_dir, *operation),
        RuntimeAction::Install { data_dir, .. } | RuntimeAction::Status { data_dir } => {
            (data_dir, RuntimeOperation::Install)
        }
        RuntimeAction::Uninstall { data_dir, .. } => (data_dir, RuntimeOperation::Uninstall),
    };
    let (plan, report) = bootstrap_plan(data_dir, operation)?;
    let accepted = match action {
        RuntimeAction::Status { .. } => {
            let installed = find_installed_runtime(&plan, data_dir)?;
            let directory = installed.as_ref().map(|value| &value.path);
            let python = directory
                .map(|path| path.join(plan.required_executable().expect("bootstrap entry point")));
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "contract_version": "cortana.runtime-bootstrap.v1",
                    "kind": "status",
                    "state": if installed.is_some() { "installed" } else { "not_installed" },
                    "package_id": plan.id(),
                    "version": plan.version(),
                    "directory": directory,
                    "python": python,
                }))?
            );
            return Ok(());
        }
        RuntimeAction::Plan { .. } => {
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }
        RuntimeAction::Install { accept_plan, .. }
        | RuntimeAction::Uninstall { accept_plan, .. } => accept_plan,
        RuntimeAction::EnvironmentList { .. }
        | RuntimeAction::EnvironmentPlan { .. }
        | RuntimeAction::EnvironmentInstall { .. }
        | RuntimeAction::EnvironmentUninstallPlan { .. }
        | RuntimeAction::EnvironmentUninstall { .. }
        | RuntimeAction::NativePlan { .. }
        | RuntimeAction::NativeStatus { .. }
        | RuntimeAction::NativeInstall { .. }
        | RuntimeAction::NativeUninstall { .. } => {
            unreachable!()
        }
    };
    anyhow::ensure!(
        Some(accepted.as_str()) == report["plan_digest"].as_str(),
        "runtime_bootstrap_approval_required"
    );
    match action {
        RuntimeAction::Install {
            archive,
            data_dir,
            cancel_file,
            ..
        } => {
            if let Some(path) = cancel_file {
                let nonce = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix(".bootstrap-cancel-"));
                anyhow::ensure!(
                    path.parent() == Some(data_dir.as_path())
                        && nonce.is_some_and(|value| value.len() == 32
                            && value.bytes().all(|byte| byte.is_ascii_hexdigit())),
                    "runtime_bootstrap_cancel_file_invalid"
                );
            }
            let cancelled = Arc::new(AtomicBool::new(false));
            let flag = cancelled.clone();
            let install_plan = plan.clone();
            let archive = archive.clone();
            let data_dir = data_dir.clone();
            let cancel_file = cancel_file.clone();
            let mut installation = tokio::task::spawn_blocking(move || {
                install_runtime(&install_plan, &[archive], &data_dir, || {
                    flag.load(Ordering::Acquire)
                        || cancel_file.as_ref().is_some_and(|path| {
                            std::fs::symlink_metadata(path).map_or_else(
                                |error| error.kind() != std::io::ErrorKind::NotFound,
                                |_| true,
                            )
                        })
                })
            });
            let installed = tokio::select! {
                result = &mut installation => result,
                () = super::connector_supervisor::wait_for_shutdown_signal() => {
                    cancelled.store(true, Ordering::Release);
                    installation.await
                }
            }
            .context("runtime_bootstrap_worker_failed")??;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "contract_version": "cortana.runtime-bootstrap.v1",
                    "kind": "installed",
                    "plan_digest": report["plan_digest"],
                    "directory": installed.path,
                    "python": installed.path.join(plan.required_executable().context("runtime_bootstrap_entrypoint_missing")?),
                }))?
            );
        }
        RuntimeAction::Uninstall { data_dir, .. } => {
            uninstall_runtime(data_dir, plan.id(), plan.version())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "contract_version": "cortana.runtime-bootstrap.v1",
                    "kind": "removed",
                    "plan_digest": report["plan_digest"],
                }))?
            );
        }
        RuntimeAction::Plan { .. }
        | RuntimeAction::Status { .. }
        | RuntimeAction::EnvironmentPlan { .. }
        | RuntimeAction::EnvironmentInstall { .. }
        | RuntimeAction::EnvironmentUninstallPlan { .. }
        | RuntimeAction::EnvironmentUninstall { .. }
        | RuntimeAction::EnvironmentList { .. }
        | RuntimeAction::NativePlan { .. }
        | RuntimeAction::NativeStatus { .. }
        | RuntimeAction::NativeInstall { .. }
        | RuntimeAction::NativeUninstall { .. } => unreachable!(),
    }
    Ok(())
}
