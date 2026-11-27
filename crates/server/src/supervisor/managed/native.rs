use super::{ManagedLaunch, ManagedRequest, VerifiedRuntimeBinding};
use anyhow::Result;

#[cfg(any(unix, windows))]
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
        ffi::OsString,
        path::{Path, PathBuf},
    },
};

#[cfg(any(unix, windows))]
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
        ("windows", "x86_64") => (RuntimeOperatingSystem::Windows, RuntimeArchitecture::X86_64),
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

#[cfg(any(unix, windows))]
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
    let base = lease.runtime().path.as_os_str().to_owned();
    let mut environment = native_environment(&base, &|name| std::env::var_os(name));
    environment.insert("LLAMA_API_KEY".into(), request.token.clone().into());
    let mut arguments: Vec<OsString> = vec!["--model".into()];
    arguments.push(model.path().as_os_str().to_owned());
    arguments.extend(server_arguments(
        request.config.selection.backend,
        binding.model_alias(),
        &request.host,
        request.port,
        binding.identity().max_tokens,
    ));
    let (program, arguments) = wrap(program, arguments);
    Ok(ManagedLaunch {
        program,
        arguments,
        environment,
        _binding: binding,
        _worker: WorkerLease::Native(lease),
    })
}

/// Point every cache and scratch location at the owned runtime directory.
/// Windows additionally needs its system root to load Winsock and the CRT.
#[cfg(any(unix, windows, test))]
fn native_environment(
    base: &std::ffi::OsStr,
    inherited: &dyn Fn(&str) -> Option<OsString>,
) -> std::collections::BTreeMap<OsString, OsString> {
    let mut environment = std::collections::BTreeMap::new();
    if cfg!(windows) {
        for name in ["SYSTEMROOT", "WINDIR"] {
            if let Some(value) = inherited(name) {
                environment.insert(name.into(), value);
            }
        }
        for name in ["TEMP", "TMP", "LLAMA_CACHE"] {
            environment.insert(name.into(), base.to_owned());
        }
    } else {
        for name in ["HOME", "XDG_CACHE_HOME", "TMPDIR", "LLAMA_CACHE"] {
            environment.insert(name.into(), base.to_owned());
        }
    }
    environment
}

#[cfg(any(unix, windows, test))]
fn server_arguments(
    backend: cortana_core::model_catalog::ModelBackend,
    alias: &str,
    host: &str,
    port: u16,
    max_tokens: usize,
) -> Vec<std::ffi::OsString> {
    use cortana_core::model_catalog::ModelBackend;
    let (device, layers) = match backend {
        ModelBackend::Metal => ("MTL0", "all"),
        _ => ("none", "0"),
    };
    [
        "--alias",
        alias,
        "--host",
        host,
        "--port",
        &port.to_string(),
        "--ctx-size",
        &max_tokens.to_string(),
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
    .map(std::ffi::OsString::from)
    .collect()
}

/// Unix workers run under a shell gate that kills their process group when the
/// parent's liveness socket closes.
#[cfg(unix)]
fn wrap(program: PathBuf, server: Vec<OsString>) -> (PathBuf, Vec<OsString>) {
    let mut arguments: Vec<OsString> = ["-c", NATIVE_CONTROL, "cortana-managed-native"]
        .into_iter()
        .map(OsString::from)
        .collect();
    arguments.push(program.into_os_string());
    arguments.extend(server);
    (PathBuf::from("/bin/sh"), arguments)
}

/// Windows workers start suspended inside the supervisor's kill-on-close Job
/// Object, so losing the parent terminates the server without a shell gate.
#[cfg(windows)]
fn wrap(program: PathBuf, server: Vec<OsString>) -> (PathBuf, Vec<OsString>) {
    (program, server)
}

#[cfg(not(any(unix, windows)))]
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn native_environment_owns_scratch_paths_and_forwards_only_the_system_root() {
        let inherited = |name: &str| match name {
            "SYSTEMROOT" => Some(OsString::from("C:\\Windows")),
            "WINDIR" => Some(OsString::from("C:\\Windows")),
            _ => Some(OsString::from("leaked")),
        };
        let base = OsStr::new("owned-runtime");
        let environment = native_environment(base, &inherited);
        let names: Vec<_> = environment
            .keys()
            .map(|name| name.to_string_lossy())
            .collect();
        if cfg!(windows) {
            assert_eq!(
                names,
                ["LLAMA_CACHE", "SYSTEMROOT", "TEMP", "TMP", "WINDIR"]
            );
            assert_eq!(environment[OsStr::new("SYSTEMROOT")], "C:\\Windows");
            assert_eq!(environment[OsStr::new("TEMP")], base);
        } else {
            assert_eq!(names, ["HOME", "LLAMA_CACHE", "TMPDIR", "XDG_CACHE_HOME"]);
        }
        assert!(environment.values().all(|value| value != "leaked"));
    }

    #[test]
    fn cpu_server_arguments_never_offload_and_stay_offline() {
        let arguments = server_arguments(
            cortana_core::model_catalog::ModelBackend::Cpu,
            "cortana-managed/alias",
            "127.0.0.1",
            7001,
            2048,
        );
        let text: Vec<_> = arguments
            .iter()
            .map(|value| value.to_string_lossy())
            .collect();
        let at = |flag: &str| {
            let index = text.iter().position(|value| value == flag).unwrap();
            text[index + 1].clone()
        };
        assert_eq!(at("--device"), "none");
        assert_eq!(at("--gpu-layers"), "0");
        assert_eq!(at("--port"), "7001");
        assert_eq!(at("--ctx-size"), "2048");
        assert!(text.iter().any(|value| value == "--offline"));
        assert!(text.iter().any(|value| value == "--no-webui"));
    }
}
