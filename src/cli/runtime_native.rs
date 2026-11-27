use super::{
    NativeInstallBackend, NativeRuntimeBackend, RuntimeAction, RuntimeOperation,
    connector_supervisor,
};
use anyhow::{Context, Result, ensure};
use cortana_core::{
    hardware,
    runtime_install::{
        RuntimeArchitecture, RuntimeBackend, RuntimeHostProfile, RuntimeInspectionPlan,
        RuntimeInstallPlan, RuntimeOperatingSystem, RuntimeRegistry, RuntimeUseLease,
        install_runtime,
    },
    util::sha256_hex,
};
use serde_json::{Value, json};
use std::{
    path::{Component, Path},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const CONTRACT: &str = "cortana.native-runtime.v1";

pub(super) async fn manage(action: &RuntimeAction) -> Result<()> {
    let report = match action {
        RuntimeAction::NativePlan {
            data_dir,
            backend,
            operation: RuntimeOperation::Install,
        } => installation_plan(data_dir, *backend).await?.1,
        RuntimeAction::NativePlan {
            data_dir,
            backend,
            operation: RuntimeOperation::Uninstall,
        } => {
            let plan = inspection_plan(data_dir, *backend)?;
            inspection_report(data_dir, &plan, "plan")?
        }
        RuntimeAction::NativeStatus { data_dir, backend } => {
            let plan = inspection_plan(data_dir, *backend)?;
            inspection_report(data_dir, &plan, "status")?
        }
        RuntimeAction::NativeInstall {
            data_dir,
            backend,
            archive,
            accept_plan,
            cancel_file,
        } => {
            let (plan, report) = installation_plan(data_dir, *backend).await?;
            approve(&report, accept_plan)?;
            if let Some(path) = cancel_file {
                let nonce = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix(".native-cancel-"));
                ensure!(
                    path.parent() == Some(data_dir.as_path())
                        && nonce.is_some_and(|value| value.len() == 32
                            && value.bytes().all(|byte| byte.is_ascii_hexdigit())),
                    "native_runtime_cancel_file_invalid"
                );
            }
            let data_dir = data_dir.clone();
            let archive = archive.clone();
            let cancel_file = cancel_file.clone();
            let cancelled = Arc::new(AtomicBool::new(false));
            let flag = cancelled.clone();
            let mut installation = tokio::task::spawn_blocking(move || {
                install_runtime(&plan, &archive, &data_dir, || {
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
                () = connector_supervisor::wait_for_shutdown_signal() => {
                    cancelled.store(true, Ordering::Release);
                    installation.await
                }
            }
            .context("native_runtime_install_worker_failed")??;
            json!({
                "contract_version": CONTRACT,
                "kind": "installed",
                "plan_digest": report["plan_digest"],
                "directory": installed.path,
            })
        }
        RuntimeAction::NativeUninstall {
            data_dir,
            backend,
            accept_plan,
        } => {
            let plan = inspection_plan(data_dir, *backend)?;
            let report = inspection_report(data_dir, &plan, "plan")?;
            approve(&report, accept_plan)?;
            let receipt = report["installation"]["receipt_digest"]
                .as_str()
                .context("native_runtime_installation_missing")?;
            plan.remove(data_dir, receipt)?;
            json!({
                "contract_version": CONTRACT,
                "kind": "removed",
                "plan_digest": report["plan_digest"],
            })
        }
        _ => unreachable!("only native runtime commands are routed to this handler"),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

pub(super) async fn installed_package(
    data_dir: &Path,
    backend: NativeRuntimeBackend,
) -> Result<(RuntimeInstallPlan, RuntimeUseLease)> {
    let (plan, _) = installation_plan(data_dir, backend.into()).await?;
    let lease =
        RuntimeUseLease::open(&plan, data_dir)?.context("managed_native_installation_missing")?;
    Ok((plan, lease))
}

async fn installation_plan(
    data_dir: &Path,
    backend: NativeInstallBackend,
) -> Result<(RuntimeInstallPlan, Value)> {
    let (mut host, backend) = destination_host(data_dir, backend)?;
    let registry = RuntimeRegistry::bundled()?;
    let inspection = registry.inspection_plan(host.os, host.architecture, backend)?;
    let installed = inspection.inspect(data_dir)?;
    if backend != RuntimeBackend::Cpu {
        let report = hardware::probe(data_dir).await;
        let verified = registry.verified_host(&report, backend)?;
        ensure!(
            verified.os == host.os
                && verified.architecture == host.architecture
                && verified.verified_backend_abi.is_some(),
            "{}",
            unverified_code(backend)
        );
        host = verified;
    }
    let plan = registry.resolve(&host, backend)?;
    let archives = plan.archives().map(|pin| json!({
        "name": pin.name, "url": pin.url, "size_bytes": pin.size_bytes, "sha256": pin.sha256,
    })).collect::<Vec<_>>();
    let report = with_digest(json!({
        "contract_version": CONTRACT,
        "kind": "plan",
        "operation": "install",
        "data_directory": data_dir,
        "data_directory_must_exist_before_install": true,
        "os": host.os,
        "architecture": host.architecture,
        "backend": backend,
        "package_id": plan.id(),
        "version": plan.version(),
        "package_digest": plan.package_digest()?,
        "required_executable": plan.required_executable(),
        "archive_download_bytes": plan.archives().map(|pin| pin.size_bytes).sum::<u64>(),
        "archives": archives,
        "installation": installed,
    }))?;
    Ok((plan, report))
}

fn unverified_code(backend: RuntimeBackend) -> &'static str {
    match backend {
        RuntimeBackend::Metal => "native_runtime_metal_unverified",
        RuntimeBackend::Vulkan => "native_runtime_vulkan_unverified",
        RuntimeBackend::Rocm => "native_runtime_rocm_unverified",
        RuntimeBackend::Openvino => "native_runtime_openvino_unverified",
        RuntimeBackend::Cpu | RuntimeBackend::Cuda => "native_runtime_backend_unverified",
    }
}

fn inspection_plan(
    data_dir: &Path,
    backend: NativeInstallBackend,
) -> Result<RuntimeInspectionPlan> {
    let (host, backend) = destination_host(data_dir, backend)?;
    RuntimeRegistry::bundled()?.inspection_plan(host.os, host.architecture, backend)
}

fn inspection_report(data_dir: &Path, plan: &RuntimeInspectionPlan, kind: &str) -> Result<Value> {
    let installation = plan.inspect(data_dir)?;
    let report = json!({
        "contract_version": CONTRACT,
        "kind": kind,
        "data_directory": data_dir,
        "package_id": plan.id(),
        "version": plan.version(),
        "package_digest": plan.package_digest()?,
        "installation": installation,
    });
    if kind == "plan" {
        let mut report = report;
        report["operation"] = "uninstall".into();
        return with_digest(report);
    }
    Ok(report)
}

fn destination_host(
    data_dir: &Path,
    backend: NativeInstallBackend,
) -> Result<(RuntimeHostProfile, RuntimeBackend)> {
    ensure!(
        data_dir.is_absolute()
            && data_dir.file_name().is_some()
            && !data_dir
                .components()
                .any(|part| matches!(part, Component::ParentDir | Component::CurDir)),
        "native_runtime_destination_invalid"
    );
    let (os, architecture) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => (RuntimeOperatingSystem::Linux, RuntimeArchitecture::X86_64),
        ("macos", "aarch64") => (RuntimeOperatingSystem::Macos, RuntimeArchitecture::Aarch64),
        ("windows", "x86_64") => (RuntimeOperatingSystem::Windows, RuntimeArchitecture::X86_64),
        _ => anyhow::bail!("native_runtime_platform_unsupported"),
    };
    let backend = match backend {
        NativeInstallBackend::Cpu => RuntimeBackend::Cpu,
        NativeInstallBackend::Metal => RuntimeBackend::Metal,
        NativeInstallBackend::Vulkan => RuntimeBackend::Vulkan,
        NativeInstallBackend::Rocm => RuntimeBackend::Rocm,
        NativeInstallBackend::Openvino => RuntimeBackend::Openvino,
    };
    Ok((
        RuntimeHostProfile {
            os,
            architecture,
            verified_backend_abi: None,
            driver_major: None,
        },
        backend,
    ))
}

fn with_digest(mut report: Value) -> Result<Value> {
    report["plan_digest"] = sha256_hex(serde_json::to_vec(&report)?).into();
    Ok(report)
}

fn approve(report: &Value, accepted: &str) -> Result<()> {
    ensure!(
        report["plan_digest"].as_str() == Some(accepted),
        "native_runtime_approval_required"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_accelerated_backend_reports_its_own_unverified_code() {
        let codes = [
            RuntimeBackend::Metal,
            RuntimeBackend::Vulkan,
            RuntimeBackend::Rocm,
            RuntimeBackend::Openvino,
        ]
        .map(unverified_code);
        assert_eq!(codes[0], "native_runtime_metal_unverified");
        assert_eq!(
            codes
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            codes.len()
        );
    }

    #[test]
    fn approval_binds_the_destination_operation_and_receipt() {
        let plan = |destination, operation, receipt| {
            with_digest(
                json!({"data_directory": destination, "operation": operation, "receipt": receipt}),
            )
            .unwrap()
        };
        let removal = plan("approved", "uninstall", "receipt");
        let digest = removal["plan_digest"].as_str().unwrap();
        assert!(approve(&removal, digest).is_ok());
        assert!(approve(&plan("unapproved", "uninstall", "receipt"), digest).is_err());
        assert!(approve(&plan("approved", "install", "receipt"), digest).is_err());
        assert!(approve(&plan("approved", "uninstall", "changed"), digest).is_err());
    }
}
