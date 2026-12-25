use crate::{cli::CortanaCli, installer::Cancellation, settings};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use std::{ffi::OsString, fs};

const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BootstrapPlan {
    contract_version: String,
    kind: String,
    operation: String,
    data_directory_must_exist_before_install: bool,
    os: String,
    architecture: String,
    package_id: String,
    version: String,
    python_version: String,
    data_directory: PathBuf,
    required_executable: PathBuf,
    archive_download_bytes: u64,
    archives: Vec<ArchivePin>,
    pub(crate) plan_digest: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ArchivePin {
    name: String,
    url: String,
    size_bytes: u64,
    sha256: String,
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn decode_plan(bytes: &[u8], data: &Path, os: &str, arch: &str) -> Result<BootstrapPlan, String> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("bootstrap plan exceeds its limit".into());
    }
    let plan: BootstrapPlan =
        serde_json::from_slice(bytes).map_err(|_| "invalid bootstrap plan")?;
    let (platform, triple, entrypoint) = match (os, arch) {
        ("macos", "aarch64") => (
            "macos-aarch64",
            "aarch64-apple-darwin",
            "python/bin/python3.11",
        ),
        ("linux", "x86_64") => (
            "linux-x86_64",
            "x86_64-unknown-linux-gnu",
            "python/bin/python3.11",
        ),
        ("windows", "x86_64") => (
            "windows-x86_64",
            "x86_64-pc-windows-msvc",
            "python/python.exe",
        ),
        _ => return Err("bootstrap is unavailable for this host".into()),
    };
    let (version, release) = plan
        .version
        .split_once('-')
        .ok_or("invalid bootstrap version")?;
    let patch = version
        .strip_prefix("3.11.")
        .ok_or("invalid bootstrap Python version")?;
    let pin = plan.archives.first().ok_or("missing bootstrap archive")?;
    let name = format!("cpython-{version}+{release}-{triple}-install_only.tar.gz");
    let url = format!(
        "https://github.com/astral-sh/python-build-standalone/releases/download/{release}/{}",
        name.replace('+', "%2B")
    );
    if plan.contract_version != "cortana.runtime-bootstrap.v1"
        || plan.kind != "plan"
        || plan.operation != "install"
        || !plan.data_directory_must_exist_before_install
        || plan.os != os
        || plan.architecture != arch
        || plan.package_id != format!("cpython-bootstrap-{platform}")
        || plan.python_version != version
        || plan.version.len() > 32
        || patch.is_empty()
        || !patch.bytes().all(|b| b.is_ascii_digit())
        || release.len() != 8
        || !release.bytes().all(|b| b.is_ascii_digit())
        || plan.data_directory != data
        || !data.is_absolute()
        || data.file_name().is_none()
        || data.components().count() > 64
        || data.as_os_str().as_encoded_bytes().len() > 4096
        || data
            .components()
            .any(|p| matches!(p, Component::ParentDir | Component::CurDir))
        || plan.required_executable != Path::new(entrypoint)
        || !is_sha256(&plan.plan_digest)
        || plan.archives.len() != 1
        || pin.name != name
        || pin.url != url
        || pin.size_bytes == 0
        || pin.size_bytes > 512 * 1024 * 1024
        || !is_sha256(&pin.sha256)
        || plan.archive_download_bytes != pin.size_bytes
    {
        return Err("bootstrap plan does not match this host and destination".into());
    }
    Ok(plan)
}

pub(crate) async fn prepare(
    cli: &CortanaCli,
    config: &Path,
    workspace: Option<&Path>,
) -> Result<BootstrapPlan, String> {
    if workspace.is_none() {
        return Err("bundled runtime resources are unavailable".into());
    }
    let data = PathBuf::from(
        settings::load_without_secret_states_at(config)?
            .runtime
            .data_dir,
    );
    let output = cli
        .run(
            [
                "runtime".as_ref(),
                "bootstrap-plan".as_ref(),
                "--data-dir".as_ref(),
                data.as_os_str(),
            ],
            MAX_RESPONSE_BYTES + 1,
            Duration::from_secs(10),
        )
        .await?;
    if !output.success {
        return Err("bundled Python bootstrap plan is unavailable".into());
    }
    let plan = decode_plan(
        &output.stdout,
        &data,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )?;
    plan.archive_path(workspace)?;
    Ok(plan)
}

impl BootstrapPlan {
    fn directory(&self) -> PathBuf {
        self.data_directory
            .join("runtimes")
            .join(&self.package_id)
            .join(&self.version)
    }

    fn python(&self) -> PathBuf {
        self.directory().join(&self.required_executable)
    }

    fn archive_path(&self, workspace: Option<&Path>) -> Result<PathBuf, String> {
        let workspace = workspace.ok_or("bundled runtime resources are unavailable")?;
        for path in [workspace.to_path_buf(), workspace.join("runtime-bootstrap")] {
            let metadata = std::fs::symlink_metadata(path)
                .map_err(|_| "bundled runtime resources are unavailable")?;
            if !metadata.is_dir() || metadata.is_symlink() {
                return Err("bundled runtime resources must be directories".into());
            }
        }
        let archive = workspace
            .join("runtime-bootstrap")
            .join(&self.archives[0].name);
        let metadata = std::fs::symlink_metadata(&archive)
            .map_err(|_| "bundled Python archive is unavailable")?;
        if !metadata.is_file()
            || metadata.is_symlink()
            || metadata.len() != self.archives[0].size_bytes
        {
            return Err("bundled Python archive does not match its plan".into());
        }
        Ok(archive)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapStatus {
    contract_version: String,
    kind: String,
    state: String,
    package_id: String,
    version: String,
    directory: Option<PathBuf>,
    python: Option<PathBuf>,
}

fn decode_status(bytes: &[u8], plan: &BootstrapPlan) -> Result<bool, String> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("bootstrap status exceeds its limit".into());
    }
    let status: BootstrapStatus =
        serde_json::from_slice(bytes).map_err(|_| "invalid bootstrap status")?;
    if status.contract_version != plan.contract_version
        || status.kind != "status"
        || status.package_id != plan.package_id
        || status.version != plan.version
    {
        return Err("bootstrap status does not match its plan".into());
    }
    match status.state.as_str() {
        "installed"
            if status.directory.as_ref() == Some(&plan.directory())
                && status.python.as_ref() == Some(&plan.python()) =>
        {
            Ok(true)
        }
        "not_installed" if status.directory.is_none() && status.python.is_none() => Ok(false),
        _ => Err("bootstrap status has an unexpected installation path".into()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapInstalled {
    contract_version: String,
    kind: String,
    plan_digest: String,
    directory: PathBuf,
    python: PathBuf,
}

pub(crate) async fn capture(
    cli: &CortanaCli,
    args: Vec<OsString>,
    cancelled: &Cancellation,
    seconds: u64,
    cancel_file: Option<&Path>,
    cancellation_grace_seconds: u64,
) -> Result<Vec<u8>, String> {
    capture_or(
        cli,
        args,
        cancelled,
        seconds,
        cancel_file,
        cancellation_grace_seconds,
        |_| "runtime command failed".into(),
    )
    .await
}

/// [`capture`], with `failure` turning the command's stderr into the message
/// the person sees.
pub(crate) async fn capture_or(
    cli: &CortanaCli,
    args: Vec<OsString>,
    cancelled: &Cancellation,
    seconds: u64,
    cancel_file: Option<&Path>,
    cancellation_grace_seconds: u64,
    failure: impl FnOnce(&[u8]) -> String,
) -> Result<Vec<u8>, String> {
    if cancelled.is_cancelled() {
        return Err("runtime command cancelled".into());
    }
    let marker_created = std::sync::atomic::AtomicBool::new(false);
    let cancellation = async {
        cancelled.cancelled().await;
        if let Some(path) = cancel_file {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            if let Ok(file) = options.open(path) {
                drop(file);
                marker_created.store(true, std::sync::atomic::Ordering::Relaxed);
                // Let the CLI settle its native children and roll back before forced teardown.
                tokio::time::sleep(Duration::from_secs(cancellation_grace_seconds)).await;
            }
        }
    };
    let result = cli
        .run_until(
            args,
            MAX_RESPONSE_BYTES + 1,
            Duration::from_secs(seconds),
            cancellation,
        )
        .await;
    if marker_created.load(std::sync::atomic::Ordering::Relaxed)
        && let Some(path) = cancel_file
        && let Err(error) = fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err("cannot remove the runtime cancellation marker".into());
    }
    let output = result?;
    if !output.success {
        // A cancelled command also ends with an error, once it has cleaned up.
        return Err(if cancelled.is_cancelled() {
            "runtime command cancelled".into()
        } else {
            failure(&output.stderr)
        });
    }
    if output.stdout.len() > MAX_RESPONSE_BYTES || output.stderr.len() > MAX_RESPONSE_BYTES {
        return Err("runtime response exceeds its limit".into());
    }
    Ok(output.stdout)
}

pub(crate) fn create_data_directory(data: &Path) -> Result<(), String> {
    for path in data.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() && !metadata.is_symlink() => continue,
            Ok(_) => return Err("bootstrap data path must contain only directories".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("bootstrap data directory is unavailable".into()),
        }
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(error) = builder.create(path)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err("cannot create bootstrap data directory".into());
        }
        let metadata =
            fs::symlink_metadata(path).map_err(|_| "bootstrap data directory is unavailable")?;
        if !metadata.is_dir() || metadata.is_symlink() {
            return Err("bootstrap data directory must not be a link".into());
        }
    }
    Ok(())
}

pub(crate) async fn install(
    cli: &CortanaCli,
    plan: &BootstrapPlan,
    workspace: Option<&Path>,
    accepted: &str,
    cancelled: &Cancellation,
) -> Result<String, String> {
    if accepted != plan.plan_digest {
        return Err("bootstrap installation requires approval for this exact plan".into());
    }
    let mut args = vec![
        OsString::from("runtime"),
        OsString::from("bootstrap-status"),
        OsString::from("--data-dir"),
        plan.data_directory.clone().into_os_string(),
    ];
    if decode_status(
        &capture(cli, args.clone(), cancelled, 10, None, 5).await?,
        plan,
    )? {
        return Ok("Bundled Python is already installed.".into());
    }
    let archive = plan.archive_path(workspace)?;
    if cancelled.is_cancelled() {
        return Err("bootstrap installation cancelled".into());
    }
    create_data_directory(&plan.data_directory)?;
    let cancel_file = plan.data_directory.join(format!(
        ".bootstrap-cancel-{}",
        uuid::Uuid::new_v4().simple()
    ));
    args[1] = "bootstrap-install".into();
    args.extend([
        OsString::from("--archive"),
        archive.into_os_string(),
        OsString::from("--accept-plan"),
        accepted.into(),
        OsString::from("--cancel-file"),
        cancel_file.clone().into_os_string(),
    ]);
    let installed: BootstrapInstalled =
        serde_json::from_slice(&capture(cli, args, cancelled, 120, Some(&cancel_file), 5).await?)
            .map_err(|_| "invalid bootstrap installation response")?;
    if installed.contract_version != plan.contract_version
        || installed.kind != "installed"
        || installed.plan_digest != plan.plan_digest
        || installed.directory != plan.directory()
        || installed.python != plan.python()
    {
        return Err("bootstrap installation response does not match its approved plan".into());
    }
    Ok("Bundled Python is ready.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn plan(data: &Path) -> Value {
        json!({
            "contract_version":"cortana.runtime-bootstrap.v1", "kind":"plan",
            "operation":"install", "data_directory_must_exist_before_install":true,
            "os":"macos", "architecture":"aarch64",
            "package_id":"cpython-bootstrap-macos-aarch64", "version":"3.11.18-20261110",
            "python_version":"3.11.18", "data_directory":data,
            "required_executable":"python/bin/python3.11", "archive_download_bytes":64,
            "plan_digest":"a".repeat(64),
            "archives":[{"name":"cpython-3.11.18+20261110-aarch64-apple-darwin-install_only.tar.gz",
                "url":"https://github.com/astral-sh/python-build-standalone/releases/download/20261110/cpython-3.11.18%2B20261110-aarch64-apple-darwin-install_only.tar.gz",
                "size_bytes":64,"sha256":"b".repeat(64)}]
        })
    }

    #[test]
    fn bootstrap_plan_is_bound_to_host_destination_and_fixed_archive() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap().join("data");
        let fixture = plan(&data);
        let decode = |value: &Value| {
            decode_plan(
                &serde_json::to_vec(value).unwrap(),
                &data,
                "macos",
                "aarch64",
            )
        };
        assert!(decode(&fixture).is_ok());
        for (key, value) in [
            ("operation", json!("uninstall")),
            ("os", json!("linux")),
            ("data_directory", json!(data.join("other"))),
            ("required_executable", json!("../../outside")),
            ("package_id", json!("../outside")),
            ("plan_digest", json!("invalid")),
            ("archive_download_bytes", json!(65)),
        ] {
            let mut altered = fixture.clone();
            altered[key] = value;
            assert!(decode(&altered).is_err(), "{key}");
        }
        let mut altered = fixture.clone();
        altered["archives"][0]["name"] = "../outside.tar.gz".into();
        assert!(decode(&altered).is_err());
        assert!(!data.exists());
    }

    #[test]
    fn bootstrap_decode_rejects_unknown_or_oversized_responses() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let mut fixture = plan(&data);
        fixture["unexpected"] = true.into();
        assert!(
            decode_plan(
                &serde_json::to_vec(&fixture).unwrap(),
                &data,
                "macos",
                "aarch64"
            )
            .is_err()
        );
        assert!(decode_plan(&vec![b' '; 65_537], &data, "macos", "aarch64").is_err());
    }

    #[test]
    fn bootstrap_plan_validates_linux_and_windows_archive_layouts() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap().join("data");
        for (os, platform, triple, executable) in [
            (
                "linux",
                "linux-x86_64",
                "x86_64-unknown-linux-gnu",
                "python/bin/python3.11",
            ),
            (
                "windows",
                "windows-x86_64",
                "x86_64-pc-windows-msvc",
                "python/python.exe",
            ),
        ] {
            let mut fixture = plan(&data);
            fixture["os"] = os.into();
            fixture["architecture"] = "x86_64".into();
            fixture["package_id"] = format!("cpython-bootstrap-{platform}").into();
            fixture["required_executable"] = executable.into();
            let name = format!("cpython-3.11.18+20261110-{triple}-install_only.tar.gz");
            fixture["archives"][0]["name"] = name.clone().into();
            fixture["archives"][0]["url"] = format!("https://github.com/astral-sh/python-build-standalone/releases/download/20261110/{}",name.replace('+', "%2B")).into();
            let bytes = serde_json::to_vec(&fixture).unwrap();
            assert!(decode_plan(&bytes, &data, os, "x86_64").is_ok());
            assert!(decode_plan(&bytes, &data, os, "aarch64").is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn bootstrap_data_creation_refuses_symlink_ancestors() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let outside = root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("alias")).unwrap();
        assert!(create_data_directory(&root.join("alias/new-data")).is_err());
        assert!(!outside.join("new-data").exists());
        create_data_directory(&root.join("private/new-data")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(root.join("private/new-data"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    #[test]
    fn bundled_archive_must_be_a_matching_regular_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let plan = decode_plan(
            &serde_json::to_vec(&plan(&root.join("data"))).unwrap(),
            &root.join("data"),
            "macos",
            "aarch64",
        )
        .unwrap();
        std::fs::create_dir(root.join("runtime-bootstrap")).unwrap();
        let archive = root.join("runtime-bootstrap").join(&plan.archives[0].name);
        std::fs::write(&archive, [b'x'; 64]).unwrap();
        assert_eq!(plan.archive_path(Some(&root)).unwrap(), archive);
        std::fs::write(&archive, [b'x'; 63]).unwrap();
        assert!(plan.archive_path(Some(&root)).is_err());
        #[cfg(unix)]
        {
            let other = root.join("outside");
            std::fs::write(&other, [b'x'; 64]).unwrap();
            std::fs::remove_file(&archive).unwrap();
            std::os::unix::fs::symlink(&other, &archive).unwrap();
            assert!(plan.archive_path(Some(&root)).is_err());
        }
    }

    #[test]
    fn bootstrap_status_accepts_only_the_expected_installation() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap().join("data");
        let plan = decode_plan(
            &serde_json::to_vec(&plan(&data)).unwrap(),
            &data,
            "macos",
            "aarch64",
        )
        .unwrap();
        let mut status = json!({"contract_version":"cortana.runtime-bootstrap.v1", "kind":"status",
            "package_id":plan.package_id, "version":plan.version,"state":"not_installed","directory":null,"python":null});
        assert!(!decode_status(&serde_json::to_vec(&status).unwrap(), &plan).unwrap());
        status["state"] = "installed".into();
        status["directory"] = json!(plan.directory());
        status["python"] = json!(plan.python());
        assert!(decode_status(&serde_json::to_vec(&status).unwrap(), &plan).unwrap());
        status["python"] = json!(data.join("outside"));
        assert!(decode_status(&serde_json::to_vec(&status).unwrap(), &plan).is_err());
    }

    #[tokio::test]
    async fn stale_bootstrap_approval_refuses_before_native_or_filesystem_work() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap().join("data");
        let plan = decode_plan(
            &serde_json::to_vec(&plan(&data)).unwrap(),
            &data,
            "macos",
            "aarch64",
        )
        .unwrap();
        let error = install(
            &CortanaCli::new(temp.path().join("missing-cli")),
            &plan,
            None,
            &"0".repeat(64),
            &crate::installer::Cancellation::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error,
            "bootstrap installation requires approval for this exact plan"
        );
        assert!(!data.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_rolls_back_after_a_cancel_reports_the_cancel() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("cancel");
        let script = format!(
            "while [ ! -e '{}' ]; do sleep 0.01; done; exit 1",
            marker.display()
        );
        let cancellation = Cancellation::default();
        let cli = CortanaCli::new("/bin/sh");
        let (result, ()) = tokio::join!(
            capture(
                &cli,
                vec!["-c".into(), script.into()],
                &cancellation,
                10,
                Some(&marker),
                5
            ),
            async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                cancellation.cancel();
            }
        );
        assert_eq!(result.unwrap_err(), "runtime command cancelled");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_marker_allows_cleanup_without_a_platform_signal() {
        let temp = tempfile::tempdir().unwrap();
        let ready = temp.path().join("ready");
        let marker = temp.path().join("cancel");
        let script = format!(
            "printf ready > \"{}\"; while [ ! -e \"{}\" ]; do sleep 0.01; done; printf observed",
            ready.display(),
            marker.display()
        );
        let cancellation = Cancellation::default();
        let trigger = async {
            for _ in 0..100 {
                if ready.exists() {
                    cancellation.cancel();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("fixture did not start");
        };
        let cli = CortanaCli::new("/bin/sh");
        let (output, _) = tokio::join!(
            capture(
                &cli,
                vec!["-c".into(), script.into()],
                &cancellation,
                10,
                Some(&marker),
                5
            ),
            trigger
        );
        assert_eq!(output.unwrap(), b"observed");
        assert!(cancellation.is_cancelled());
        assert!(!marker.exists());
    }
}
