use crate::{cli::CortanaCli, installer::Cancellation, settings};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    path::{Component, Path, PathBuf},
    time::Duration,
};

const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// The runtime's own limit of seven hours, which covers a slow download of the
/// accelerated packages, plus time for it to clean up.
const INSTALL_SECONDS: u64 = 7 * 60 * 60 + 60;
const MANIFEST: &[u8] =
    include_bytes!("../../../../packaging/runtimes/python/distributions-v1.json");

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Backend {
    #[default]
    Cpu,
    Cuda,
    Rocm,
}

impl Backend {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
            Self::Rocm => "rocm",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ArchivePin {
    name: String,
    url: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkerPlan {
    kind: String,
    contract_version: String,
    plan_digest: String,
    backend: Backend,
    platform: String,
    python_version: String,
    uv_version: String,
    health_sha256: String,
    adapter_sha256: String,
    archive_download_bytes: u64,
    archives: Vec<ArchivePin>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvironmentPlan {
    contract_version: String,
    kind: String,
    operation: String,
    data_directory: PathBuf,
    runtime_root: PathBuf,
    resources: PathBuf,
    worker: WorkerPlan,
    pub(crate) plan_digest: String,
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn decode_plan(
    bytes: &[u8],
    data: &Path,
    resources: &Path,
    backend: Backend,
    os: &str,
    arch: &str,
) -> Result<EnvironmentPlan, String> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("model environment plan exceeds its limit".into());
    }
    let plan: EnvironmentPlan =
        serde_json::from_slice(bytes).map_err(|_| "invalid model environment plan")?;
    let registry: serde_json::Value =
        serde_json::from_slice(MANIFEST).map_err(|_| "invalid bundled runtime registry")?;
    let platform = format!("{os}-{arch}");
    let archives: Vec<ArchivePin> = serde_json::from_value(serde_json::json!([
        registry["python"]["distributions"][&platform],
        registry["uv"]["distributions"][&platform]
    ]))
    .map_err(|_| "model environment is unavailable for this host")?;
    let total = archives
        .iter()
        .try_fold(0u64, |sum, pin| {
            sum.checked_add(pin.size_bytes)
                .filter(|total| *total <= 256 * 1024 * 1024)
        })
        .ok_or("invalid model environment archive size")?;
    let paths_valid = [data, resources].into_iter().all(|path| {
        path.is_absolute()
            && path.to_str().is_some()
            && path.file_name().is_some()
            && path.components().count() <= 64
            && path.as_os_str().as_encoded_bytes().len() <= 4096
            && !path
                .components()
                .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    });
    if !paths_valid
        || plan.contract_version != "cortana.runtime-environment.v1"
        || plan.kind != "plan"
        || plan.operation != "install"
        || plan.data_directory != data
        || plan.resources != resources
        || plan.runtime_root != data.join("python-environments")
        || !is_sha256(&plan.plan_digest)
        || plan.worker.kind != "plan"
        || plan.worker.contract_version != "cortana.runtime-installer.v1"
        || !is_sha256(&plan.worker.plan_digest)
        || !is_sha256(&plan.worker.health_sha256)
        || !is_sha256(&plan.worker.adapter_sha256)
        || plan.worker.backend != backend
        || plan.worker.platform != platform
        || plan.worker.python_version != registry["python"]["version"]
        || plan.worker.uv_version != registry["uv"]["version"]
        || plan.worker.archives != archives
        || plan.worker.archive_download_bytes != total
        || !registry["profiles"][backend.name()]["platforms"]
            .as_array()
            .is_some_and(|values| values.iter().any(|value| value == &platform))
    {
        return Err(
            "model environment plan does not match this host, backend and destination".into(),
        );
    }
    Ok(plan)
}

impl EnvironmentPlan {
    fn directory(&self) -> PathBuf {
        self.runtime_root.join(&self.worker.plan_digest)
    }

    fn python(&self) -> PathBuf {
        self.directory()
            .join("environment")
            .join(if self.worker.platform == "windows-x86_64" {
                "Scripts/python.exe"
            } else {
                "bin/python"
            })
    }
}

pub(crate) async fn prepare(
    cli: &CortanaCli,
    config: &Path,
    workspace: Option<&Path>,
    backend: Backend,
) -> Result<EnvironmentPlan, String> {
    let resources = workspace.ok_or("bundled runtime resources are unavailable")?;
    let data = PathBuf::from(
        settings::load_without_secret_states_at(config)?
            .runtime
            .data_dir,
    );
    let output = cli
        .run(
            [
                "runtime".as_ref(),
                "environment-plan".as_ref(),
                "--data-dir".as_ref(),
                data.as_os_str(),
                "--resources".as_ref(),
                resources.as_os_str(),
                "--backend".as_ref(),
                backend.name().as_ref(),
            ],
            MAX_RESPONSE_BYTES + 1,
            Duration::from_secs(30),
        )
        .await?;
    if !output.success {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(if error.contains("runtime_bootstrap_required") {
            "Set up bundled Python before installing a local model runtime."
        } else if error.contains("accelerator_unverified")
            || error.contains("cuda_13_driver_required")
            || error.contains("rocm_")
            || error.contains("backend_unavailable")
        {
            "The selected acceleration backend is unavailable or incompatible."
        } else {
            "The local model runtime plan is unavailable."
        }
        .into());
    }
    decode_plan(
        &output.stdout,
        &data,
        resources,
        backend,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentInstalled {
    contract_version: String,
    kind: String,
    backend: Backend,
    plan_digest: String,
    worker_plan_digest: String,
    directory: PathBuf,
    python: PathBuf,
    adapter: PathBuf,
    reused: bool,
}

fn decode_installed(bytes: &[u8], plan: &EnvironmentPlan) -> Result<bool, String> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("model environment response exceeds its limit".into());
    }
    let installed: EnvironmentInstalled = serde_json::from_slice(bytes)
        .map_err(|_| "invalid model environment installation response")?;
    if installed.contract_version != plan.contract_version
        || installed.kind != "installed"
        || installed.backend != plan.worker.backend
        || installed.plan_digest != plan.plan_digest
        || installed.worker_plan_digest != plan.worker.plan_digest
        || installed.directory != plan.directory()
        || installed.python != plan.python()
        || installed.adapter != plan.directory().join("adapter.pyz")
    {
        return Err("model environment installation does not match its approved plan".into());
    }
    Ok(installed.reused)
}

fn install_error(stderr: &[u8]) -> String {
    let error = String::from_utf8_lossy(stderr);
    if error.contains("runtime_environment_in_use") {
        "Stop the local model runtime before installing a new version of it."
    } else if error.contains("timed_out") {
        "The local model runtime took too long to install. Finished downloads are kept; try again to continue."
    } else {
        "The local model runtime could not be installed. Check storage and network access, then retry."
    }
    .into()
}

pub(crate) async fn install(
    cli: &CortanaCli,
    plan: &EnvironmentPlan,
    accepted: &str,
    cancelled: &Cancellation,
) -> Result<String, String> {
    if accepted != plan.plan_digest {
        return Err("model environment installation requires approval for this exact plan".into());
    }
    let marker = plan
        .data_directory
        .join(format!(".runtime-cancel-{}", uuid::Uuid::new_v4().simple()));
    let args: Vec<OsString> = vec![
        "runtime".into(),
        "environment-install".into(),
        "--data-dir".into(),
        plan.data_directory.clone().into_os_string(),
        "--resources".into(),
        plan.resources.clone().into_os_string(),
        "--backend".into(),
        plan.worker.backend.name().into(),
        "--accept-plan".into(),
        accepted.into(),
        "--cancel-file".into(),
        marker.clone().into_os_string(),
    ];
    let bytes = crate::bootstrap::capture_or(
        cli,
        args,
        cancelled,
        INSTALL_SECONDS,
        Some(&marker),
        20,
        install_error,
    )
    .await?;
    let reused = decode_installed(&bytes, plan)?;
    Ok(if reused {
        "Local model runtime is already installed."
    } else {
        "Local model runtime is ready."
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture(data: &Path, resources: &Path, platform: &str, backend: &str) -> Value {
        let registry: Value = serde_json::from_slice(MANIFEST).unwrap();
        let archives = vec![
            registry["python"]["distributions"][platform].clone(),
            registry["uv"]["distributions"][platform].clone(),
        ];
        let total = archives
            .iter()
            .map(|pin| pin["size_bytes"].as_u64().unwrap())
            .sum::<u64>();
        json!({"contract_version":"cortana.runtime-environment.v1","kind":"plan","operation":"install","data_directory":data,"runtime_root":data.join("python-environments"),"resources":resources,"plan_digest":"a".repeat(64),
        "worker":{"kind":"plan","contract_version":"cortana.runtime-installer.v1","plan_digest":"b".repeat(64),"backend":backend,"platform":platform,"python_version":registry["python"]["version"],"uv_version":registry["uv"]["version"],"health_sha256":"c".repeat(64),"adapter_sha256":"d".repeat(64),"archive_download_bytes":total,"archives":archives}})
    }

    #[test]
    fn model_environment_plan_is_bound_to_native_paths_backend_and_compiled_archives() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let data = root.join("data");
        let resources = root.join("resources");
        let plan = fixture(&data, &resources, "macos-aarch64", "cpu");
        let decode = |value: &Value| {
            decode_plan(
                &serde_json::to_vec(value).unwrap(),
                &data,
                &resources,
                Backend::Cpu,
                "macos",
                "aarch64",
            )
        };
        assert!(decode(&plan).is_ok());
        for key in ["data_directory", "runtime_root", "resources"] {
            let mut altered = plan.clone();
            altered[key] = json!(root.join("outside"));
            assert!(decode(&altered).is_err());
        }
        for key in [
            "backend",
            "platform",
            "python_version",
            "uv_version",
            "plan_digest",
            "health_sha256",
            "adapter_sha256",
        ] {
            let mut altered = plan.clone();
            altered["worker"][key] = "invalid".into();
            assert!(decode(&altered).is_err(), "{key}");
        }
        let mut altered = plan.clone();
        altered["worker"]["archives"][0]["sha256"] = "0".repeat(64).into();
        assert!(decode(&altered).is_err());
        let mut altered = plan.clone();
        altered["unexpected"] = true.into();
        assert!(decode(&altered).is_err());
        assert!(
            decode_plan(
                &vec![b' '; 65_537],
                &data,
                &resources,
                Backend::Cpu,
                "macos",
                "aarch64"
            )
            .is_err()
        );
        assert!(!data.exists());
        assert!(!resources.exists());
    }

    #[test]
    fn model_environment_plans_preserve_each_supported_platform_profile() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for (os, arch, backend) in [
            ("macos", "aarch64", Backend::Cpu),
            ("linux", "x86_64", Backend::Cpu),
            ("linux", "x86_64", Backend::Cuda),
            ("linux", "x86_64", Backend::Rocm),
            ("windows", "x86_64", Backend::Cpu),
            ("windows", "x86_64", Backend::Cuda),
        ] {
            let bytes = serde_json::to_vec(&fixture(
                &root.join("data"),
                &root.join("resources"),
                &format!("{os}-{arch}"),
                backend.name(),
            ))
            .unwrap();
            assert!(
                decode_plan(
                    &bytes,
                    &root.join("data"),
                    &root.join("resources"),
                    backend,
                    os,
                    arch
                )
                .is_ok()
            );
            assert!(
                decode_plan(
                    &bytes,
                    &root.join("other"),
                    &root.join("resources"),
                    backend,
                    os,
                    arch
                )
                .is_err()
            );
        }
    }

    #[test]
    fn installed_model_environment_must_match_the_approved_paths_and_plan() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let data = root.join("data");
        let resources = root.join("resources");
        let plan = decode_plan(
            &serde_json::to_vec(&fixture(&data, &resources, "macos-aarch64", "cpu")).unwrap(),
            &data,
            &resources,
            Backend::Cpu,
            "macos",
            "aarch64",
        )
        .unwrap();
        let installed = json!({"contract_version":"cortana.runtime-environment.v1","kind":"installed","backend":"cpu","plan_digest":plan.plan_digest,"worker_plan_digest":plan.worker.plan_digest,"directory":plan.directory(),"python":plan.python(),"adapter":plan.directory().join("adapter.pyz"),"reused":false});
        assert!(!decode_installed(&serde_json::to_vec(&installed).unwrap(), &plan).unwrap());
        for key in [
            "plan_digest",
            "worker_plan_digest",
            "directory",
            "python",
            "adapter",
            "backend",
        ] {
            let mut altered = installed.clone();
            altered[key] = "unapproved".into();
            assert!(
                decode_installed(&serde_json::to_vec(&altered).unwrap(), &plan).is_err(),
                "{key}"
            );
        }
        let mut reused = installed.clone();
        reused["reused"] = true.into();
        assert!(decode_installed(&serde_json::to_vec(&reused).unwrap(), &plan).unwrap());
        let mut altered = installed;
        altered["extra"] = true.into();
        assert!(decode_installed(&serde_json::to_vec(&altered).unwrap(), &plan).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_install_says_what_to_do_next() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (data, resources) = (root.join("data"), root.join("resources"));
        let plan = decode_plan(
            &serde_json::to_vec(&fixture(&data, &resources, "macos-aarch64", "cpu")).unwrap(),
            &data,
            &resources,
            Backend::Cpu,
            "macos",
            "aarch64",
        )
        .unwrap();
        for (stderr, message) in [
            (
                "Error: runtime_environment_in_use",
                "Stop the local model runtime before installing a new version of it.",
            ),
            (
                "Error: runtime_environment_install_timed_out",
                "The local model runtime took too long to install. Finished downloads are kept; try again to continue.",
            ),
            (
                "Error: private synthetic diagnostic",
                "The local model runtime could not be installed. Check storage and network access, then retry.",
            ),
        ] {
            let cli = root.join("cli");
            std::fs::write(&cli, format!("#!/bin/sh\necho '{stderr}' >&2\nexit 1\n")).unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
            let error = install(
                &CortanaCli::new(cli),
                &plan,
                &plan.plan_digest,
                &Cancellation::default(),
            )
            .await
            .unwrap_err();
            assert_eq!(error, message);
        }
    }
}
