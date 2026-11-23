use super::{ManagedLaunch, ManagedRequest, VerifiedRuntimeBinding};
use anyhow::Result;

#[cfg(unix)]
use {
    super::WorkerLease,
    anyhow::{Context, ensure},
    cortana_core::{
        config::ManagedRuntimeConfig,
        hardware::{self, Availability},
        model_catalog::{ModelBackend, ModelTask},
        runtime_install::{
            RuntimeArchitecture, RuntimeBackend, RuntimeHostProfile, RuntimeOperatingSystem,
            RuntimeRegistry, RuntimeUseLease,
        },
    },
    std::{
        collections::BTreeMap,
        ffi::OsString,
        path::{Path, PathBuf},
    },
};

#[cfg(unix)]
pub(crate) async fn open(
    config: &ManagedRuntimeConfig,
    data: &Path,
) -> Result<Option<(RuntimeUseLease, PathBuf)>> {
    config.validate()?;
    let native = config
        .native
        .as_ref()
        .context("managed_native_descriptor_missing")?;
    ensure!(
        config.selection.task == ModelTask::Embed,
        "managed_native_runtime_task_unavailable"
    );
    let (os, architecture) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => (RuntimeOperatingSystem::Linux, RuntimeArchitecture::X86_64),
        ("macos", "aarch64") => (RuntimeOperatingSystem::Macos, RuntimeArchitecture::Aarch64),
        _ => anyhow::bail!("managed_native_runtime_platform_unavailable"),
    };
    let (backend, verified_backend_abi) = match config.selection.backend {
        ModelBackend::Cpu => (RuntimeBackend::Cpu, None),
        ModelBackend::Metal if os == RuntimeOperatingSystem::Macos => {
            let report = hardware::probe(data).await;
            ensure!(
                report.backends.iter().any(|entry| {
                    entry.name == "metal" && matches!(entry.availability, Availability::Available)
                }) && matches!(report.gpus.as_slice(), [gpu] if gpu.vendor == "apple" && gpu.unified_memory),
                "managed_native_runtime_metal_unverified"
            );
            (RuntimeBackend::Metal, Some("metal".into()))
        }
        _ => anyhow::bail!("managed_native_runtime_backend_unavailable"),
    };
    let host = RuntimeHostProfile {
        os,
        architecture,
        verified_backend_abi,
        driver_major: None,
    };
    let plan = RuntimeRegistry::bundled()?.resolve(&host, backend)?;
    ensure!(
        plan.id() == native.package_id && plan.version() == native.version,
        "managed_native_runtime_package_mismatch"
    );
    let Some(lease) = RuntimeUseLease::open(&plan, data)? else {
        return Ok(None);
    };
    let program = lease.runtime().path.join(
        plan.required_executable()
            .context("managed_native_executable_missing")?,
    );
    Ok(Some((lease, program)))
}

#[cfg(unix)]
pub(super) async fn launch(
    request: &ManagedRequest,
    binding: VerifiedRuntimeBinding,
) -> Result<ManagedLaunch> {
    let (lease, program) = open(&request.config, &request.data)
        .await?
        .context("managed_native_installation_missing")?;
    let [model] = binding.model().files() else {
        anyhow::bail!("managed_native_runtime_requires_one_gguf");
    };
    ensure!(
        model.path().extension().is_some_and(|ext| ext == "gguf"),
        "managed_native_runtime_requires_one_gguf"
    );
    let mut environment = BTreeMap::new();
    let base = lease.runtime().path.as_os_str();
    for name in ["HOME", "XDG_CACHE_HOME", "TMPDIR", "LLAMA_CACHE"] {
        environment.insert(name.into(), base.to_owned());
    }
    environment.insert("LLAMA_API_KEY".into(), request.token.clone().into());
    let (device, layers) = match request.config.selection.backend {
        ModelBackend::Metal => ("MTL0", "all"),
        _ => ("none", "0"),
    };
    let mut arguments: Vec<OsString> = ["-c", NATIVE_CONTROL, "cortana-managed-native"]
        .into_iter()
        .map(OsString::from)
        .collect();
    arguments.push(program.into_os_string());
    arguments.push("--model".into());
    arguments.push(model.path().as_os_str().to_owned());
    arguments.extend(
        [
            "--alias",
            binding.model_alias(),
            "--host",
            &request.host,
            "--port",
            &request.port.to_string(),
            "--ctx-size",
            &binding.identity().max_tokens.to_string(),
            "--parallel",
            "1",
            "--device",
            device,
            "--gpu-layers",
            layers,
            "--fit",
            "off",
            "--embedding",
            "--offline",
            "--no-webui",
        ]
        .into_iter()
        .map(OsString::from),
    );
    Ok(ManagedLaunch {
        program: PathBuf::from("/bin/sh"),
        arguments,
        environment,
        _binding: binding,
        _worker: WorkerLease::Native(lease),
    })
}

#[cfg(not(unix))]
pub(super) async fn launch(
    _request: &ManagedRequest,
    _binding: VerifiedRuntimeBinding,
) -> Result<ManagedLaunch> {
    anyhow::bail!("managed_native_runtime_platform_unavailable")
}

// The wrapper belongs to its own group. The parent opens the gate after spawn;
// EOF then kills the group even if the parent can no longer run its cleanup.
// Save the socket before spawning the watchdog. Some shells replace fd 0
// before applying redirections to background processes. Scope the duplicate
// to the watchdog so it cannot replace an inherited worker lease.
#[cfg(unix)]
const NATIVE_CONTROL: &str = r#"
IFS= read -r gate && [ "$gate" = start ] || exit 125
"$@" </dev/null &
worker=$!
group=$$
{
    (
        while IFS= read -r line; do :; done
        kill -KILL "-$group"
    ) <&3 &
    watcher=$!
} 3<&0
wait "$worker"
status=$?
kill "$watcher" 2>/dev/null || :
wait "$watcher" 2>/dev/null || :
exit "$status"
"#;
