use crate::{
    bootstrap::{capture, create_data_directory},
    cli::CortanaCli,
    installer::Cancellation,
    model_setup::{data_directory, valid_digest},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

const CONTRACT: &str = "cortana.native-runtime.v1";
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const REGISTRY: &str = include_str!("../../../../packaging/runtimes/registry-v1.json");

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Backend {
    #[default]
    Cpu,
    Metal,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Metal => "metal",
        }
    }
}

#[derive(Deserialize)]
struct Registry {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    version: String,
    publisher: String,
    installable: bool,
    archives: Vec<Archive>,
}

#[derive(Deserialize, Serialize)]
struct Archive {
    name: String,
    url: String,
    size_bytes: u64,
    sha256: String,
}

impl Package {
    fn for_target(os: &str, arch: &str, backend: Backend) -> Result<Self, String> {
        let registry: Registry =
            serde_json::from_str(REGISTRY).map_err(|_| "invalid native runtime registry")?;
        let id = format!("llama.cpp-{os}-{arch}-{}", backend.name());
        registry
            .packages
            .into_iter()
            .find(|package| {
                package.id == id && package.publisher == "ggml-org/llama.cpp" && package.installable
            })
            .ok_or_else(|| "This native runtime is unavailable on this platform.".into())
    }

    fn archive(&self) -> Result<&Archive, String> {
        let [archive] = self.archives.as_slice() else {
            return Err("native runtime requires exactly one bundled archive".into());
        };
        if !archive.name.starts_with("llama-")
            || !archive
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err("invalid bundled archive name".into());
        }
        Ok(archive)
    }

    fn directory(&self, data: &Path) -> PathBuf {
        data.join("runtimes").join(&self.id).join(&self.version)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReportKind {
    Install,
    Uninstall,
    Status,
}

impl ReportKind {
    fn operation(self) -> Option<&'static str> {
        match self {
            Self::Install => Some("install"),
            Self::Uninstall => Some("uninstall"),
            Self::Status => None,
        }
    }
}

fn check_report(
    value: &Value,
    data: &Path,
    package: &Package,
    kind: ReportKind,
) -> Result<(), String> {
    let operation = kind.operation();
    if value["contract_version"] != CONTRACT
        || value["kind"]
            != if operation.is_some() {
                "plan"
            } else {
                "status"
            }
        || value["operation"].as_str() != operation
        || value["data_directory"] != json!(data)
        || value["package_id"] != package.id
        || value["version"] != package.version
        || !value["package_digest"].as_str().is_some_and(valid_digest)
        || (operation.is_some() && !value["plan_digest"].as_str().is_some_and(valid_digest))
    {
        return Err(
            "native runtime response does not match its requested package and destination".into(),
        );
    }
    match value.get("installation") {
        Some(Value::Null) => {}
        Some(installation)
            if installation["directory"] == json!(package.directory(data))
                && installation["receipt_digest"]
                    .as_str()
                    .is_some_and(valid_digest)
                && installation["executable_available"].is_boolean() => {}
        _ => return Err("invalid native runtime installation status".into()),
    }
    if matches!(kind, ReportKind::Install) && value["archives"] != json!([package.archive()?]) {
        return Err("native runtime plan does not match the bundled archive".into());
    }
    Ok(())
}

pub(crate) struct Report {
    pub(crate) value: Value,
    data: PathBuf,
    backend: Backend,
    package: Package,
}

fn arguments(command: &str, data: &Path, backend: Backend) -> Vec<OsString> {
    vec![
        "runtime".into(),
        command.into(),
        "--data-dir".into(),
        data.as_os_str().to_owned(),
        "--backend".into(),
        backend.name().into(),
    ]
}

impl Report {
    pub(crate) fn approved(&self, accepted: &str) -> bool {
        self.value["plan_digest"].as_str() == Some(accepted)
    }

    pub(crate) fn bundled_archive(&self, workspace: Option<&Path>) -> Result<PathBuf, String> {
        let parent = workspace
            .and_then(Path::parent)
            .ok_or("bundled native runtime archive is unavailable")?;
        let resources = parent.join("native-runtimes");
        let pin = self.package.archive()?;
        let directory = std::fs::symlink_metadata(&resources)
            .map_err(|_| "bundled native runtime archive is unavailable")?;
        if !directory.is_dir() || directory.is_symlink() {
            return Err("bundled native runtime resources must be a regular directory".into());
        }
        let path = resources.join("llama-runtime.archive");
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|_| "bundled native runtime archive is unavailable")?;
        if !metadata.is_file() || metadata.is_symlink() || metadata.len() != pin.size_bytes {
            return Err("bundled native runtime archive does not match its plan".into());
        }
        Ok(path)
    }
}

pub(crate) async fn load(
    cli: &CortanaCli,
    config: &Path,
    backend: Backend,
    kind: ReportKind,
) -> Result<Report, String> {
    let data = data_directory(config)?;
    let package = Package::for_target(std::env::consts::OS, std::env::consts::ARCH, backend)?;
    let mut args = arguments(
        if kind.operation().is_some() {
            "native-plan"
        } else {
            "native-status"
        },
        &data,
        backend,
    );
    if let Some(operation) = kind.operation() {
        args.extend(["--operation".into(), operation.into()]);
    }
    let output = cli
        .run(args, MAX_RESPONSE_BYTES + 1, Duration::from_secs(10))
        .await?;
    if !output.success || output.stdout.len() > MAX_RESPONSE_BYTES {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(if error.contains("native_runtime_metal_unverified") {
            "Metal availability could not be verified for this Mac."
        } else {
            "The native runtime package could not be inspected."
        }
        .into());
    }
    let value =
        serde_json::from_slice(&output.stdout).map_err(|_| "invalid native runtime response")?;
    check_report(&value, &data, &package, kind)?;
    Ok(Report {
        value,
        data,
        backend,
        package,
    })
}

pub(crate) async fn install(
    cli: &CortanaCli,
    report: &Report,
    archive: PathBuf,
    accepted: &str,
    cancelled: &Cancellation,
) -> Result<String, String> {
    if cancelled.is_cancelled() {
        return Err("native runtime installation cancelled".into());
    }
    create_data_directory(&report.data)?;
    let marker = report
        .data
        .join(format!(".native-cancel-{}", uuid::Uuid::new_v4().simple()));
    let mut args = arguments("native-install", &report.data, report.backend);
    args.extend([
        "--archive".into(),
        archive.into_os_string(),
        "--accept-plan".into(),
        accepted.into(),
        "--cancel-file".into(),
        marker.clone().into_os_string(),
    ]);
    let output = capture(cli, args, cancelled, 120, Some(&marker), 5).await?;
    check_result(
        &output,
        "installed",
        accepted,
        Some(report.package.directory(&report.data)),
    )?;
    Ok("The native runtime is ready.".into())
}

pub(crate) async fn uninstall(
    cli: &CortanaCli,
    report: &Report,
    accepted: &str,
) -> Result<String, String> {
    let mut args = arguments("native-uninstall", &report.data, report.backend);
    args.extend(["--accept-plan".into(), accepted.into()]);
    let output = cli
        .run(args, MAX_RESPONSE_BYTES + 1, Duration::from_secs(120))
        .await?;
    if !output.success {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(if error.contains("native_runtime_in_use") {
            "Stop the local model runtime before removing it."
        } else if error.contains("native_runtime_installation_changed")
            || error.contains("native_runtime_approval_required")
        {
            "The runtime installation changed. Review a fresh removal plan."
        } else {
            "The native runtime could not be removed."
        }
        .into());
    }
    check_result(&output.stdout, "removed", accepted, None)?;
    Ok("The native runtime was removed.".into())
}

fn check_result(
    bytes: &[u8],
    kind: &str,
    accepted: &str,
    directory: Option<PathBuf>,
) -> Result<(), String> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("native runtime response exceeds its limit".into());
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "invalid native runtime result")?;
    if value["contract_version"] != CONTRACT
        || value["kind"] != kind
        || value["plan_digest"] != accepted
        || value["directory"] != json!(directory)
    {
        return Err("native runtime result does not match its approved plan".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn install_plan_binds_destination_and_bundled_archive() {
        let data = Path::new("/synthetic/data");
        let registry = Package::for_target("linux", "x86_64", Backend::Cpu).unwrap();
        let status = json!({
            "contract_version": CONTRACT, "kind": "plan", "operation": "install",
            "data_directory": data, "package_id": registry.id, "version": registry.version,
            "package_digest": "a".repeat(64), "plan_digest": "b".repeat(64),
            "archives": [registry.archive().unwrap()], "installation": null
        });
        assert!(check_report(&status, data, &registry, ReportKind::Install).is_ok());
        assert!(
            check_report(&status, Path::new("/other"), &registry, ReportKind::Install).is_err()
        );
        let mut tampered = status;
        tampered["archives"][0]["name"] = json!("../archive.zip");
        assert!(check_report(&tampered, data, &registry, ReportKind::Install).is_err());
    }
}
