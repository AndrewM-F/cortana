use super::RuntimeEnvironmentBackend;
use super::{RuntimeOperation, runtime_process::RuntimeProcess};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MANIFEST: &[u8] = include_bytes!("../../packaging/runtimes/python/distributions-v1.json");
/// Time to download the wheels, over 3 GB of them for CUDA. The worker asks for
/// the same limit. uv itself gives up on a server that stops sending.
const WHEEL_DOWNLOAD_SECONDS: u64 = 6 * 60 * 60;
/// Time for the whole install; Desktop waits a little longer than this.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(WHEEL_DOWNLOAD_SECONDS + 60 * 60);
const HEALTH_SCRIPT: &[u8] = include_bytes!("../cortana/runtime_health.py");

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ArchivePin {
    name: String,
    url: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkerPlan {
    kind: String,
    contract_version: String,
    plan_digest: String,
    backend: String,
    platform: String,
    python_version: String,
    uv_version: String,
    health_sha256: String,
    adapter_sha256: String,
    archive_download_bytes: u64,
    archives: Vec<ArchivePin>,
}

impl WorkerPlan {
    fn validate(&self, backend: RuntimeEnvironmentBackend, platform: &str) -> Result<()> {
        let registry: Value = serde_json::from_slice(MANIFEST)?;
        let pins = vec![
            registry["python"]["distributions"][platform].clone(),
            registry["uv"]["distributions"][platform].clone(),
        ];
        let total = pins
            .iter()
            .try_fold(0_u64, |sum, pin| {
                sum.checked_add(pin["size_bytes"].as_u64()?)
                    .filter(|total| *total <= 256 * 1024 * 1024)
            })
            .context("invalid compiled runtime archive sizes")?;
        ensure!(
            self.kind == "plan"
                && self.contract_version == "cortana.runtime-installer.v1"
                && self.plan_digest.len() == 64
                && self
                    .plan_digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                && self.backend == backend.name()
                && self.platform == platform
                && self.python_version == registry["python"]["version"]
                && self.uv_version == registry["uv"]["version"]
                && self.health_sha256 == cortana::util::sha256_hex(HEALTH_SCRIPT)
                && self.adapter_sha256.len() == 64
                && self
                    .adapter_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                && self.archive_download_bytes == total
                && serde_json::to_value(&self.archives)? == json!(pins),
            "runtime_environment_worker_plan_mismatch"
        );
        Ok(())
    }
}

fn report(data: &Path, resources: &Path, worker: &WorkerPlan) -> Result<Value> {
    let mut body = json!({
        "contract_version":"cortana.runtime-environment.v1", "kind":"plan", "operation":"install",
        "data_directory":data, "runtime_root":data.join("python-environments"), "resources":resources,
        "worker":worker,
    });
    body["plan_digest"] = cortana::util::sha256_hex(serde_json::to_vec(&body)?).into();
    Ok(body)
}

fn version_pair(value: &str) -> Option<(u32, u32)> {
    let base = value.trim().split('-').next()?;
    let parts = base
        .split('.')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    (parts.len() >= 2).then(|| (parts[0], parts[1]))
}

fn cuda_driver_compatible(version: &str) -> bool {
    version_pair(version).is_some_and(|version| version >= (13, 0))
}

async fn backend_abi(
    data: &Path,
    backend: RuntimeEnvironmentBackend,
    platform: &str,
) -> Result<&'static str> {
    let registry: Value = serde_json::from_slice(MANIFEST)?;
    ensure!(
        registry["profiles"][backend.name()]["platforms"]
            .as_array()
            .is_some_and(|platforms| platforms.iter().any(|value| value == platform)),
        "runtime_environment_backend_unavailable"
    );
    if matches!(backend, RuntimeEnvironmentBackend::Cpu) {
        return Ok("");
    }
    let hardware = cortana::hardware::probe(data).await;
    let observed = hardware
        .backends
        .iter()
        .find(|value| value.name == backend.name())
        .filter(|value| value.availability == cortana::hardware::Availability::Available)
        .context("runtime_environment_accelerator_unverified")?;
    match backend {
        RuntimeEnvironmentBackend::Cuda => {
            ensure!(
                observed
                    .version
                    .as_deref()
                    .is_some_and(cuda_driver_compatible),
                "runtime_environment_cuda_13_driver_required"
            );
            Ok("cuda-13.2")
        }
        RuntimeEnvironmentBackend::Rocm => {
            let path = Path::new("/opt/rocm/.info/version");
            let metadata = fs::symlink_metadata(path)
                .context("runtime_environment_rocm_version_unavailable")?;
            ensure!(
                metadata.is_file() && metadata.len() <= 1024,
                "runtime_environment_rocm_version_invalid"
            );
            let mut options = fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let file = options.open(path)?;
            ensure!(
                file.metadata()?.is_file(),
                "runtime_environment_rocm_version_invalid"
            );
            let mut version = String::new();
            file.take(1025).read_to_string(&mut version)?;
            ensure!(
                version.len() <= 1024 && version_pair(&version) == Some((7, 2)),
                "runtime_environment_rocm_7_2_required"
            );
            Ok("rocm-7.2")
        }
        RuntimeEnvironmentBackend::Cpu => unreachable!(),
    }
}

fn inherited_environment() -> BTreeMap<&'static str, String> {
    [
        "PATH",
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "TMP",
        "TEMP",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        // Where the person keeps the certificates to trust, when it is not the
        // system store. An empty value would leave uv trusting none.
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ]
    .into_iter()
    .filter_map(|key| {
        std::env::var_os(key)
            .and_then(|value| value.into_string().ok())
            .filter(|value| !key.starts_with("SSL_") || !value.is_empty())
            .map(|value| (key, value))
    })
    .collect()
}

/// Where the person's network proxy is, for the steps that download. The address
/// can hold a password: it goes to those processes only and is never shown.
fn proxy_environment() -> BTreeMap<&'static str, String> {
    let lowercase: &[&str] = if cfg!(windows) {
        // Names have no case here, so these would repeat the ones above.
        &[]
    } else {
        &["https_proxy", "http_proxy", "all_proxy", "no_proxy"]
    };
    ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "NO_PROXY"]
        .iter()
        .chain(lowercase)
        .filter_map(|key| Some((*key, std::env::var(key).ok()?)))
        .collect()
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CommandRequest {
    kind: String,
    id: usize,
    argv: Vec<String>,
    cwd: String,
    env: BTreeMap<String, String>,
    timeout_seconds: u64,
}

// The environment can hold a proxy password.
impl std::fmt::Debug for CommandRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommandRequest")
            .field("kind", &self.kind)
            .field("id", &self.id)
            .field("argv", &self.argv)
            .field("cwd", &self.cwd)
            .field("env", &self.env.keys())
            .field("timeout_seconds", &self.timeout_seconds)
            .finish()
    }
}

struct NativeCommands {
    backend: RuntimeEnvironmentBackend,
    root: PathBuf,
    directory: PathBuf,
    profile: PathBuf,
    python: PathBuf,
    uv: PathBuf,
    environment_python: PathBuf,
    adapter: PathBuf,
    env: BTreeMap<String, String>,
    packages: Vec<(String, String)>,
    worker: WorkerPlan,
}

/// `path` spelled as Python's `Path` prints it, because the installer's requests
/// and receipts are compared as text: single separators, and on Windows only
/// backslashes, where `join("a/b")` would keep the `/`.
fn path_text(path: &Path) -> Result<String> {
    Ok(path
        .components()
        .collect::<PathBuf>()
        .to_str()
        .context("runtime_environment_path_invalid")?
        .to_owned())
}

impl NativeCommands {
    fn new(data: &Path, backend: RuntimeEnvironmentBackend, worker: WorkerPlan) -> Result<Self> {
        let root = data.join("python-environments");
        let directory = root.join(&worker.plan_digest);
        let windows = worker.platform == "windows-x86_64";
        let uv_directory = match worker.platform.as_str() {
            "macos-aarch64" => "uv-aarch64-apple-darwin",
            "linux-x86_64" => "uv-x86_64-unknown-linux-gnu",
            "windows-x86_64" => "",
            _ => anyhow::bail!("runtime_environment_platform_unavailable"),
        };
        let python = directory.join("python-dist/python").join(if windows {
            "python.exe"
        } else {
            "bin/python3.11"
        });
        let uv = directory
            .join("uv-dist")
            .join(uv_directory)
            .join(if windows { "uv.exe" } else { "uv" });
        let environment = directory.join("environment");
        let mut env = inherited_environment()
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect::<BTreeMap<_, _>>();
        for (key, value) in [
            ("UV_NO_CONFIG", "1".into()),
            ("UV_EXCLUDE_NEWER", "7 days".into()),
            ("UV_PYTHON_DOWNLOADS", "never".into()),
            ("UV_LINK_MODE", "copy".into()),
            // uv's built-in roots do not include a certificate authority the
            // computer's administrator added, as TLS-inspecting networks need.
            ("UV_SYSTEM_CERTS", "1".into()),
            ("UV_CACHE_DIR", path_text(&root.join("wheel-cache"))?),
            ("UV_PROJECT_ENVIRONMENT", path_text(&environment)?),
            ("UV_HTTP_TIMEOUT", "30".into()),
            ("UV_CONCURRENT_DOWNLOADS", "2".into()),
            ("HF_HUB_OFFLINE", "1".into()),
            ("TRANSFORMERS_OFFLINE", "1".into()),
            ("TMPDIR", path_text(&directory.join("temporary"))?),
            ("TMP", path_text(&directory.join("temporary"))?),
            ("TEMP", path_text(&directory.join("temporary"))?),
            ("HF_HOME", path_text(&directory.join("cache/huggingface"))?),
            ("TORCH_HOME", path_text(&directory.join("cache/torch"))?),
            (
                "TORCHINDUCTOR_CACHE_DIR",
                path_text(&directory.join("cache/torchinductor"))?,
            ),
            ("XDG_CACHE_HOME", path_text(&directory.join("cache/xdg"))?),
        ] {
            env.insert(key.into(), value);
        }
        let (_, project) = bundled_files(backend)
            .into_iter()
            .find(|(name, _)| name.ends_with("pyproject.toml"))
            .context("runtime profile missing")?;
        let project: toml::Value = toml::from_str(std::str::from_utf8(project)?)?;
        let packages = project["project"]["dependencies"]
            .as_array()
            .context("runtime dependencies missing")?
            .iter()
            .map(|value| {
                let (name, version) = value
                    .as_str()
                    .and_then(|value| value.split_once("=="))
                    .context("runtime dependency is not pinned")?;
                Ok((name.to_owned(), version.to_owned()))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            backend,
            profile: directory.join("profile"),
            adapter: directory.join("adapter.pyz"),
            environment_python: environment.join(if windows {
                "Scripts/python.exe"
            } else {
                "bin/python"
            }),
            root,
            directory,
            python,
            uv,
            env,
            packages,
            worker,
        })
    }

    fn expected(&self, id: usize) -> Result<CommandRequest> {
        let python = path_text(&self.python)?;
        let uv = path_text(&self.uv)?;
        let profile = path_text(&self.profile)?;
        let environment = path_text(&self.directory.join("environment"))?;
        let (argv, timeout_seconds): (Vec<String>, u64) = match id {
            0 => (vec![uv, "--version".into()], 10),
            1 => (vec![python, "--version".into()], 10),
            2 => (
                [
                    uv.as_str(),
                    "--quiet",
                    "lock",
                    "--locked",
                    "--offline",
                    "--project",
                    &profile,
                    "--python",
                    &python,
                    "--no-python-downloads",
                ]
                .map(str::to_owned)
                .into(),
                600,
            ),
            3 => (
                [
                    uv.as_str(),
                    "--quiet",
                    "venv",
                    "--python",
                    &python,
                    "--no-python-downloads",
                    &environment,
                ]
                .map(str::to_owned)
                .into(),
                600,
            ),
            4 => (
                [
                    uv.as_str(),
                    "--quiet",
                    "sync",
                    "--frozen",
                    "--no-build",
                    "--no-install-project",
                    "--no-editable",
                    "--no-dev",
                    "--no-python-downloads",
                    "--python",
                    &python,
                    "--project",
                    &profile,
                ]
                .map(str::to_owned)
                .into(),
                WHEEL_DOWNLOAD_SECONDS,
            ),
            5 => (
                vec![
                    path_text(&self.environment_python)?,
                    "-I".into(),
                    "-c".into(),
                    std::str::from_utf8(HEALTH_SCRIPT)?.into(),
                    serde_json::to_string(
                        &self
                            .packages
                            .iter()
                            .map(|(name, _)| name)
                            .collect::<Vec<_>>(),
                    )?,
                    path_text(&self.adapter)?,
                ],
                120,
            ),
            _ => anyhow::bail!("runtime_environment_command_out_of_order"),
        };
        let mut env = self.env.clone();
        if id == 4 {
            env.extend(
                proxy_environment()
                    .into_iter()
                    .map(|(key, value)| (key.to_owned(), value)),
            );
        }
        Ok(CommandRequest {
            kind: "command".into(),
            id,
            argv,
            cwd: profile,
            env,
            timeout_seconds,
        })
    }

    fn validate(&self, mut request: CommandRequest, id: usize) -> Result<CommandRequest> {
        let expected = self.expected(id)?;
        if id == 5 && request.argv.len() == 6 {
            let names: Vec<String> = serde_json::from_str(&request.argv[4])
                .context("runtime health packages invalid")?;
            request.argv[4] = serde_json::to_string(&names)?;
        }
        ensure!(
            request == expected,
            "runtime_environment_command_not_approved"
        );
        Ok(expected)
    }

    fn validate_health(&self, health: &Value) -> Result<()> {
        ensure!(
            health["python"]
                == self
                    .worker
                    .python_version
                    .split('+')
                    .next()
                    .unwrap_or_default()
                && self
                    .packages
                    .iter()
                    .all(
                        |(name, version)| health["packages"][name].as_str().is_some_and(
                            |observed| observed.split('+').next() == Some(version.as_str())
                        )
                    ),
            "runtime_environment_health_mismatch"
        );
        let accelerator = match self.backend {
            RuntimeEnvironmentBackend::Cpu => return Ok(()),
            RuntimeEnvironmentBackend::Cuda => ("cuda", "13.2"),
            RuntimeEnvironmentBackend::Rocm => ("hip", "7.2"),
        };
        ensure!(
            health["cuda_available"] == true
                && health[accelerator.0]
                    .as_str()
                    .is_some_and(|value| value == accelerator.1
                        || value.starts_with(&format!("{}.", accelerator.1))),
            "runtime_environment_accelerator_health_mismatch"
        );
        Ok(())
    }

    fn verify_executable(&self, executable: &Path) -> Result<()> {
        let metadata = fs::symlink_metadata(executable)?;
        let path = if executable == self.environment_python && metadata.is_symlink() {
            let resolved = executable.canonicalize()?;
            ensure!(
                resolved == self.python.canonicalize()?,
                "runtime_environment_interpreter_link_invalid"
            );
            self.python.as_path()
        } else {
            executable
        };
        let metadata = open_regular(path)?.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                metadata.permissions().mode() & 0o111 != 0,
                "runtime_environment_executable_not_runnable"
            );
        }
        #[cfg(not(unix))]
        let _ = metadata;
        // The environment entry may link to the managed base interpreter; its parents may not.
        for parent in executable.parent().into_iter().flat_map(Path::ancestors) {
            ensure!(
                !fs::symlink_metadata(parent)?.is_symlink(),
                "runtime_environment_directory_link"
            );
        }
        Ok(())
    }

    async fn rollback(&self, operation_id: &str) -> Result<()> {
        let data = self
            .root
            .parent()
            .context("runtime environment data directory missing")?;
        let lock_path = data.join(super::runtime_environment_store::LOCK_FILE);
        match fs::symlink_metadata(&lock_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            result => {
                result?;
            }
        }
        let _lock = super::runtime_environment_store::lock(data, true).await?;
        let staging_prefix = format!(".runtime-pending-{operation_id}-");
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&staging_prefix))
            {
                ensure!(
                    entry.file_type()?.is_dir(),
                    "runtime_environment_staging_not_owned"
                );
                fs::remove_dir_all(entry.path())?;
            }
        }
        match fs::symlink_metadata(&self.directory) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            result => ensure!(result?.is_dir(), "runtime_environment_directory_not_owned"),
        }
        match fs::symlink_metadata(self.directory.join(".cortana-runtime.json")) {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let pending_path = self.directory.join(".install-pending.json");
        let pending: Value = match regular_bytes(&pending_path, 1024) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if pending
            == json!({"contract_version":"cortana.python-runtime-pending.v1", "plan_digest":self.worker.plan_digest, "operation_id":operation_id})
        {
            fs::remove_dir_all(&self.directory)?;
        }
        Ok(())
    }

    fn existing_receipt(&self) -> Result<bool> {
        let receipt_path = self.directory.join(".cortana-runtime.json");
        match fs::symlink_metadata(&receipt_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            result => {
                result?;
            }
        }
        let receipt: Value = serde_json::from_slice(&regular_bytes(&receipt_path, 16_384)?)?;
        ensure!(
            receipt["contract_version"] == "cortana.python-runtime-install.v2"
                && receipt["installation_id"]
                    .as_str()
                    .is_some_and(|value| super::runtime_environment_store::is_hex(value, 32))
                && receipt["plan_digest"] == self.worker.plan_digest
                && receipt["backend"] == self.worker.backend
                && receipt["platform"] == self.worker.platform
                && receipt["python"]
                    == path_text(self.environment_python.strip_prefix(&self.directory)?)?
                && receipt["adapter"] == "adapter.pyz"
                && receipt["adapter_sha256"] == self.worker.adapter_sha256
                && receipt["health_sha256"] == self.worker.health_sha256,
            "runtime_environment_receipt_mismatch"
        );
        self.validate_health(&receipt["health"])?;
        for (name, expected) in bundled_files(self.backend) {
            if let Some(name) =
                name.strip_prefix(&format!("runtime-profiles/{}/", self.backend.name()))
            {
                ensure!(
                    regular_bytes(&self.profile.join(name), expected.len())? == expected,
                    "runtime_environment_installed_profile_mismatch"
                );
            }
        }
        ensure!(
            cortana::util::sha256_hex(regular_bytes(&self.adapter, 256 * 1024)?)
                == self.worker.adapter_sha256,
            "runtime_environment_installed_adapter_mismatch"
        );
        self.verify_executable(&self.python)?;
        self.verify_executable(&self.environment_python)?;
        Ok(true)
    }

    fn ensure_owned_cache_directories(&self) -> Result<()> {
        for name in [
            "temporary",
            "cache",
            "cache/huggingface",
            "cache/torch",
            "cache/torchinductor",
            "cache/xdg",
        ] {
            let path = self.directory.join(name);
            match fs::symlink_metadata(&path) {
                Ok(metadata) => ensure!(
                    metadata.is_dir() && !metadata.is_symlink(),
                    "runtime_environment_cache_directory_not_owned"
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let builder = fs::DirBuilder::new();
                    #[cfg(unix)]
                    let builder = {
                        use std::os::unix::fs::DirBuilderExt;
                        let mut builder = builder;
                        builder.mode(0o700);
                        builder
                    };
                    builder.create(&path)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

pub(super) fn open_regular(path: &Path) -> Result<fs::File> {
    for ancestor in path.ancestors() {
        ensure!(
            !fs::symlink_metadata(ancestor)?.is_symlink(),
            "runtime_environment_file_link"
        );
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "runtime_environment_file_not_regular"
    );
    Ok(file)
}

pub(super) fn regular_bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = open_regular(path)?;
    ensure!(
        file.metadata()?.len() <= limit as u64,
        "runtime_environment_file_oversized"
    );
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "runtime_environment_file_oversized");
    Ok(bytes)
}

async fn protocol_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Vec<u8>>> {
    use tokio::io::AsyncBufReadExt;
    let mut line = Vec::new();
    loop {
        let bytes = reader.fill_buf().await?;
        if bytes.is_empty() {
            ensure!(line.is_empty(), "runtime_environment_protocol_truncated");
            return Ok(None);
        }
        let complete = bytes.iter().position(|byte| *byte == b'\n');
        let count = complete.map_or(bytes.len(), |position| position + 1);
        ensure!(
            line.len() + count <= 65_537,
            "runtime_environment_protocol_oversized"
        );
        line.extend_from_slice(&bytes[..count]);
        reader.consume(count);
        if complete.is_some() {
            return Ok(Some(line));
        }
    }
}

fn command_result(id: usize, stdout: String) -> Result<Vec<u8>> {
    let mut line =
        serde_json::to_vec(&json!({"kind":"result", "id":id, "returncode":0, "stdout":stdout}))?;
    line.push(b'\n');
    ensure!(
        line.len() <= 65_536,
        "runtime_environment_command_response_oversized"
    );
    Ok(line)
}

async fn execute_command(
    commands: &NativeCommands,
    id: usize,
    active: &mut Option<RuntimeProcess>,
) -> Result<String> {
    ensure!(
        active.is_none(),
        "runtime_environment_command_already_running"
    );
    let request = commands.expected(id)?;
    commands.verify_executable(Path::new(&request.argv[0]))?;
    commands.ensure_owned_cache_directories()?;
    let mut command = tokio::process::Command::new(&request.argv[0]);
    command
        .args(&request.argv[1..])
        .current_dir(&request.cwd)
        .env_clear()
        .envs(&request.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    *active = Some(RuntimeProcess::spawn(command, &std::env::current_exe()?).await?);
    let process = active.as_mut().context("runtime command owner missing")?;
    drop(process.stdin());
    let stdout = process.stdout().context("runtime command stdout missing")?;
    let stderr = process.stderr().context("runtime command stderr missing")?;
    let (status, output, _) =
        tokio::time::timeout(Duration::from_secs(request.timeout_seconds), async {
            tokio::try_join!(process.finish(), read_output(stdout), read_output(stderr))
        })
        .await
        .context("runtime_environment_command_timed_out")??;
    ensure!(
        status.success(),
        "runtime_environment_command_failed (step {id}, {status})"
    );
    let output = String::from_utf8(output).context("runtime_environment_command_output_invalid")?;
    active.take();
    Ok(output)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerInstalled {
    kind: String,
    contract_version: String,
    plan_digest: String,
    directory: String,
    python: String,
    adapter: String,
}

impl WorkerInstalled {
    fn validate(&self, commands: &NativeCommands) -> Result<()> {
        ensure!(
            self.kind == "installed"
                && self.contract_version == "cortana.runtime-installer.v1"
                && self.plan_digest == commands.worker.plan_digest
                && self.directory == path_text(&commands.directory)?
                && self.python == path_text(&commands.environment_python)?
                && self.adapter == path_text(&commands.adapter)?,
            "runtime_environment_worker_install_mismatch"
        );
        Ok(())
    }
}

async fn install_protocol(
    commands: &NativeCommands,
    stdout: tokio::process::ChildStdout,
    input: &mut tokio::process::ChildStdin,
    active: &mut Option<RuntimeProcess>,
) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut output = tokio::io::BufReader::new(stdout);
    let mut next = 0;
    let mut installed = false;
    while let Some(line) = protocol_line(&mut output).await? {
        ensure!(!installed, "runtime_environment_protocol_after_completion");
        let event: Value =
            serde_json::from_slice(&line).context("runtime_environment_protocol_invalid")?;
        match event["kind"].as_str() {
            Some("command") => {
                commands.validate(serde_json::from_value(event)?, next)?;
                let result = execute_command(commands, next, active).await?;
                input.write_all(&command_result(next, result)?).await?;
                next += 1;
            }
            Some("installed") => {
                ensure!(next == 6, "runtime_environment_protocol_incomplete");
                serde_json::from_value::<WorkerInstalled>(event)?.validate(commands)?;
                installed = true;
            }
            Some("error") => anyhow::bail!("runtime_environment_worker_install_failed"),
            _ => anyhow::bail!("runtime_environment_protocol_invalid"),
        }
    }
    ensure!(installed, "runtime_environment_protocol_incomplete");
    Ok(())
}

async fn read_output<R: tokio::io::AsyncRead + Unpin>(reader: R) -> Result<Vec<u8>> {
    let mut limited = tokio::io::AsyncReadExt::take(reader, 65_537);
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut limited, &mut bytes).await?;
    ensure!(
        bytes.len() <= 65_536,
        "runtime_environment_worker_response_oversized"
    );
    Ok(bytes)
}

pub(super) async fn prepare(
    data: &Path,
    resources: &Path,
    backend: RuntimeEnvironmentBackend,
) -> Result<Value> {
    ensure!(
        data.to_str().is_some() && resources.to_str().is_some(),
        "runtime_environment_path_invalid"
    );
    let (bootstrap, _) = super::runtime::bootstrap_plan(data, RuntimeOperation::Install)?;
    let installed = cortana::runtime_install::find_installed_runtime(&bootstrap, data)?
        .context("runtime_bootstrap_required")?;
    validate_resources(resources, backend)?;
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let abi = backend_abi(data, backend, &platform).await?;
    let python = installed.path.join(
        bootstrap
            .required_executable()
            .context("runtime_bootstrap_entrypoint_missing")?,
    );
    let mut command = tokio::process::Command::new(python);
    command
        .arg("-I")
        .arg("-B")
        .arg(resources.join("src/cortana/runtime_environment.py"))
        .arg("plan")
        .arg("--resources")
        .arg(resources.join("runtime-profiles"))
        .arg("--backend")
        .arg(backend.name())
        .arg("--verified-backend-abi")
        .arg(abi)
        .env_clear()
        .envs(inherited_environment())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let supervisor =
        std::env::current_exe().context("runtime supervisor executable is unavailable")?;
    let mut process = RuntimeProcess::spawn(command, &supervisor).await?;
    drop(process.stdin());
    let stdout = process
        .stdout()
        .context("runtime environment stdout is unavailable")?;
    let stderr = process
        .stderr()
        .context("runtime environment stderr is unavailable")?;
    let result = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(15), async {
            let (status, output, _) = tokio::try_join!(process.finish(), read_output(stdout), read_output(stderr))?;
            ensure!(status.success(), "runtime_environment_worker_failed");
            let worker: WorkerPlan = serde_json::from_slice(&output).context("runtime_environment_worker_response_invalid")?;
            worker.validate(backend, &platform)?;
            report(data, resources, &worker)
        }) => result.context("runtime_environment_plan_timed_out").and_then(|value| value),
        () = super::connector_supervisor::wait_for_shutdown_signal() => Err(anyhow::anyhow!("runtime_environment_plan_cancelled")),
    };
    if result.is_err() {
        process.stop().await?;
    }
    result
}

struct CancellationMarker {
    path: PathBuf,
    created: bool,
}

impl CancellationMarker {
    fn new(data: &Path, external: Option<&Path>) -> Result<Self> {
        let path = external.map(Path::to_owned).unwrap_or_else(|| {
            data.join(format!(".runtime-cancel-{}", uuid::Uuid::new_v4().simple()))
        });
        let nonce = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(".runtime-cancel-"));
        ensure!(
            path.is_absolute()
                && path.parent() == Some(data)
                && nonce.is_some_and(|value| value.len() == 32
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))),
            "runtime_environment_cancel_marker_invalid"
        );
        Ok(Self {
            path,
            created: false,
        })
    }

    fn requested(&self) -> bool {
        !matches!(fs::symlink_metadata(&self.path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    }

    fn operation_id(&self) -> &str {
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(".runtime-cancel-"))
            .expect("validated runtime cancellation identifier")
    }

    async fn wait(&self) {
        while !self.requested() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn signal(&mut self) -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&self.path) {
            Ok(_) => {
                self.created = true;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error).context("runtime_environment_cancel_signal_failed"),
        }
    }
}

impl Drop for CancellationMarker {
    fn drop(&mut self) {
        if self.created {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) async fn install(
    data: &Path,
    resources: &Path,
    backend: RuntimeEnvironmentBackend,
    accepted: &str,
    cancel_file: Option<&Path>,
) -> Result<Value> {
    let deadline = tokio::time::Instant::now() + INSTALL_TIMEOUT;
    let mut marker = CancellationMarker::new(data, cancel_file)?;
    ensure!(!marker.requested(), "runtime_environment_cancelled");
    let plan = prepare(data, resources, backend).await?;
    ensure!(
        plan["plan_digest"].as_str() == Some(accepted),
        "runtime_environment_approval_required"
    );
    let commands = NativeCommands::new(
        data,
        backend,
        serde_json::from_value(plan["worker"].clone())?,
    )?;
    if !commands.existing_receipt()? {
        super::runtime_environment_store::ensure_unused(data).await?;
    }
    let mut active = None;
    let mut worker: Option<RuntimeProcess> = None;
    let mut input = None;
    let mut lease = None;
    let operation = async {
        let reused = commands.existing_receipt()?;
        if reused {
            lease = Some(super::runtime_environment_store::lock(data, false).await?);
            super::runtime_environment_store::ensure_idle(&commands.root)?;
            ensure!(
                commands.existing_receipt()?,
                "runtime_environment_receipt_missing"
            );
            let health: Value =
                serde_json::from_str(&execute_command(&commands, 5, &mut active).await?)?;
            commands.validate_health(&health)?;
        } else {
            validate_resources(resources, backend)?;
            let (bootstrap, _) = super::runtime::bootstrap_plan(data, RuntimeOperation::Install)?;
            let installed = cortana::runtime_install::find_installed_runtime(&bootstrap, data)?
                .context("runtime_bootstrap_required")?;
            let python = installed.path.join(
                bootstrap
                    .required_executable()
                    .context("runtime_bootstrap_entrypoint_missing")?,
            );
            let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
            let abi = backend_abi(data, backend, &platform).await?;
            let mut command = tokio::process::Command::new(python);
            command
                .arg("-I")
                .arg("-B")
                .arg(resources.join("src/cortana/runtime_environment.py"))
                .arg("install")
                .arg("--resources")
                .arg(resources.join("runtime-profiles"))
                .arg("--backend")
                .arg(backend.name())
                .arg("--verified-backend-abi")
                .arg(abi)
                .arg("--root")
                .arg(&commands.root)
                .arg("--accept-plan")
                .arg(&commands.worker.plan_digest)
                .arg("--cancel-file")
                .arg(&marker.path)
                .env_clear()
                .envs(inherited_environment())
                .envs(proxy_environment())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            worker = Some(RuntimeProcess::spawn(command, &std::env::current_exe()?).await?);
            let process = worker
                .as_mut()
                .context("runtime environment worker owner missing")?;
            input = process.stdin();
            let stdout = process
                .stdout()
                .context("runtime environment stdout missing")?;
            let stderr = process
                .stderr()
                .context("runtime environment stderr missing")?;
            tokio::try_join!(
                async {
                    ensure!(
                        process.finish().await?.success(),
                        "runtime_environment_worker_install_failed"
                    );
                    Ok::<_, anyhow::Error>(())
                },
                install_protocol(
                    &commands,
                    stdout,
                    input
                        .as_mut()
                        .context("runtime environment stdin missing")?,
                    &mut active
                ),
                read_output(stderr)
            )?;
            ensure!(
                commands.existing_receipt()?,
                "runtime_environment_receipt_missing"
            );
        }
        Ok::<_, anyhow::Error>(json!({
            "contract_version":"cortana.runtime-environment.v1", "kind":"installed", "backend":backend.name(),
            "plan_digest":accepted, "worker_plan_digest":commands.worker.plan_digest,
            "directory":commands.directory, "python":commands.environment_python, "adapter":commands.adapter, "reused":reused,
        }))
    };
    let result = tokio::select! {
        result = tokio::time::timeout_at(deadline, operation) => result.context("runtime_environment_install_timed_out").and_then(|value|value),
        () = marker.wait() => Err(anyhow::anyhow!("runtime_environment_cancelled")),
        () = super::connector_supervisor::wait_for_shutdown_signal() => Err(anyhow::anyhow!("runtime_environment_cancelled")),
    };
    if result.is_err() {
        let mut cleanup = marker.signal();
        if let Some(process) = active.as_mut()
            && let Err(error) = process.stop().await
        {
            cleanup = Err(error);
        }
        active.take();
        // Only close the protocol pipe after every owned native command has stopped.
        input.take();
        if let Some(process) = worker.as_mut()
            && !matches!(
                tokio::time::timeout(Duration::from_secs(5), process.finish()).await,
                Ok(Ok(_))
            )
            && let Err(error) = process.stop().await
        {
            cleanup = Err(error);
        }
        lease.take();
        if let Err(error) = commands.rollback(marker.operation_id()).await {
            cleanup = Err(error);
        }
        cleanup.context("runtime_environment_cleanup_failed")?;
    }
    result
}

fn bundled_files(backend: RuntimeEnvironmentBackend) -> Vec<(&'static str, &'static [u8])> {
    let mut files = vec![
        (
            "src/cortana/runtime_environment.py",
            include_bytes!("../cortana/runtime_environment.py").as_slice(),
        ),
        ("src/cortana/runtime_health.py", HEALTH_SCRIPT),
        (
            "src/cortana/model_runtime.py",
            include_bytes!("../cortana/model_runtime.py").as_slice(),
        ),
        (
            "src/cortana/mlx_runtime.py",
            include_bytes!("../cortana/mlx_runtime.py").as_slice(),
        ),
        ("runtime-profiles/distributions-v1.json", MANIFEST),
    ];
    let profile = match backend {
        RuntimeEnvironmentBackend::Cpu => [
            (
                "runtime-profiles/cpu/pyproject.toml",
                include_bytes!("../../packaging/runtimes/python/cpu/pyproject.toml").as_slice(),
            ),
            (
                "runtime-profiles/cpu/uv.lock",
                include_bytes!("../../packaging/runtimes/python/cpu/uv.lock").as_slice(),
            ),
        ],
        RuntimeEnvironmentBackend::Cuda => [
            (
                "runtime-profiles/cuda/pyproject.toml",
                include_bytes!("../../packaging/runtimes/python/cuda/pyproject.toml").as_slice(),
            ),
            (
                "runtime-profiles/cuda/uv.lock",
                include_bytes!("../../packaging/runtimes/python/cuda/uv.lock").as_slice(),
            ),
        ],
        RuntimeEnvironmentBackend::Rocm => [
            (
                "runtime-profiles/rocm/pyproject.toml",
                include_bytes!("../../packaging/runtimes/python/rocm/pyproject.toml").as_slice(),
            ),
            (
                "runtime-profiles/rocm/uv.lock",
                include_bytes!("../../packaging/runtimes/python/rocm/uv.lock").as_slice(),
            ),
        ],
    };
    files.extend(profile);
    files
}

fn validate_resources(resources: &Path, backend: RuntimeEnvironmentBackend) -> Result<()> {
    ensure!(
        resources.is_absolute(),
        "runtime_environment_resources_must_be_absolute"
    );
    for (name, expected) in bundled_files(backend) {
        let path = resources.join(name);
        for ancestor in path.ancestors() {
            ensure!(
                !fs::symlink_metadata(ancestor)?.is_symlink(),
                "runtime_environment_resource_link"
            );
        }
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() && metadata.len() == expected.len() as u64,
            "runtime_environment_resource_mismatch"
        );
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options
            .open(&path)
            .context("open bundled runtime resource")?;
        ensure!(
            file.metadata()?.is_file(),
            "runtime_environment_resource_not_regular"
        );
        let mut bytes = Vec::new();
        file.take(expected.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes == expected, "runtime_environment_resource_mismatch");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuda_driver_gate_retains_minor_version_compatibility() {
        for version in ["13.0", "13.2", "13.4.1", "14.0"] {
            assert!(cuda_driver_compatible(version));
        }
        for version in ["", "unknown", "12.9", "13", "13.0.bad"] {
            assert!(!cuda_driver_compatible(version));
        }
    }

    fn worker() -> WorkerPlan {
        let registry: serde_json::Value = serde_json::from_slice(MANIFEST).unwrap();
        let platform = "macos-aarch64";
        let pins = vec![
            registry["python"]["distributions"][platform].clone(),
            registry["uv"]["distributions"][platform].clone(),
        ];
        let total = pins
            .iter()
            .map(|pin| pin["size_bytes"].as_u64().unwrap())
            .sum::<u64>();
        serde_json::from_value(serde_json::json!({
            "kind":"plan", "contract_version":"cortana.runtime-installer.v1", "plan_digest":"a".repeat(64),
            "backend":"cpu", "platform":platform, "python_version":registry["python"]["version"],
            "uv_version":registry["uv"]["version"], "health_sha256":cortana::util::sha256_hex(HEALTH_SCRIPT),
            "adapter_sha256":"b".repeat(64),
            "archive_download_bytes":total,"archives":pins
        })).unwrap()
    }

    #[test]
    fn environment_approval_binds_the_destination_and_bundled_resource_location() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let first = report(&root.join("data"), &root.join("resources"), &worker()).unwrap();
        assert_eq!(
            first,
            report(&root.join("data"), &root.join("resources"), &worker()).unwrap()
        );
        assert_ne!(
            first["plan_digest"],
            report(&root.join("other-data"), &root.join("resources"), &worker()).unwrap()["plan_digest"]
        );
        assert_ne!(
            first["plan_digest"],
            report(&root.join("data"), &root.join("other-resources"), &worker()).unwrap()["plan_digest"]
        );
        assert!(!root.join("data").exists());
    }

    #[test]
    fn environment_worker_plan_must_match_compiled_archives_and_health_code() {
        worker()
            .validate(RuntimeEnvironmentBackend::Cpu, "macos-aarch64")
            .unwrap();
        let mut altered = worker();
        altered.health_sha256 = "0".repeat(64);
        assert!(
            altered
                .validate(RuntimeEnvironmentBackend::Cpu, "macos-aarch64")
                .is_err()
        );
        let mut altered = worker();
        altered.archives[0].sha256 = "0".repeat(64);
        assert!(
            altered
                .validate(RuntimeEnvironmentBackend::Cpu, "macos-aarch64")
                .is_err()
        );
        assert!(
            worker()
                .validate(RuntimeEnvironmentBackend::Cuda, "macos-aarch64")
                .is_err()
        );
    }

    #[test]
    fn environment_resources_must_match_the_native_owners_bundled_code() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for (name, content) in bundled_files(RuntimeEnvironmentBackend::Cpu) {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        validate_resources(&root, RuntimeEnvironmentBackend::Cpu).unwrap();
        std::fs::write(
            root.join("src/cortana/runtime_environment.py"),
            b"unapproved worker code",
        )
        .unwrap();
        assert!(validate_resources(&root, RuntimeEnvironmentBackend::Cpu).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn environment_resources_reject_links_even_to_matching_content() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for (name, content) in bundled_files(RuntimeEnvironmentBackend::Cpu) {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let path = root.join("src/cortana/runtime_health.py");
        let target = root.join("health-copy");
        std::fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(target, path).unwrap();
        assert!(validate_resources(&root, RuntimeEnvironmentBackend::Cpu).is_err());
    }

    #[test]
    fn native_installer_only_accepts_the_six_approved_commands_in_order() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let commands =
            NativeCommands::new(&root, RuntimeEnvironmentBackend::Cpu, worker()).unwrap();
        for index in 0..6 {
            let request = commands.expected(index).unwrap();
            assert_eq!(commands.validate(request.clone(), index).unwrap(), request);
            let mut changed = request.clone();
            changed.argv = vec!["/bin/sh".into(), "-c".into(), "unapproved program".into()];
            assert!(commands.validate(changed, index).is_err());
            let mut changed = request.clone();
            changed
                .env
                .insert("PYTHONPATH".into(), "/unapproved/imports".into());
            assert!(commands.validate(changed, index).is_err());
            let mut changed = request.clone();
            changed.cwd = root.to_str().unwrap().into();
            assert!(commands.validate(changed, index).is_err());
            let mut changed = request.clone();
            changed.timeout_seconds += 1;
            assert!(commands.validate(changed, index).is_err());
            assert!(commands.validate(request, (index + 1) % 6).is_err());
        }
        assert!(commands.expected(6).is_err());
        for index in 0..6 {
            let request = commands.expected(index).unwrap();
            for key in [
                "TMPDIR",
                "TMP",
                "TEMP",
                "HF_HOME",
                "TORCH_HOME",
                "TORCHINDUCTOR_CACHE_DIR",
                "XDG_CACHE_HOME",
            ] {
                assert!(
                    Path::new(&request.env[key]).starts_with(&commands.directory),
                    "{key}"
                );
            }
        }
        let sync = commands.expected(4).unwrap();
        assert_eq!(
            sync.env.get("UV_EXCLUDE_NEWER").map(String::as_str),
            Some("7 days")
        );
        assert_eq!(
            sync.env.get("UV_SYSTEM_CERTS").map(String::as_str),
            Some("1")
        );
        for flag in [
            "--frozen",
            "--no-build",
            "--no-editable",
            "--no-install-project",
            "--no-python-downloads",
        ] {
            assert!(sync.argv.contains(&flag.into()));
        }
        let mut health = commands.expected(5).unwrap();
        health.argv[4] = "[\"sentence-transformers\", \"transformers\", \"torch\"]".into();
        assert!(commands.validate(health, 5).is_ok());
    }

    #[test]
    fn only_the_download_step_is_told_where_the_proxy_is() {
        const MARK: &str = "CORTANA_TEST_INSTALL_PROXY";
        if std::env::var_os(MARK).is_none() {
            // The proxy variables are process-wide: check them in a child.
            let name = std::thread::current().name().unwrap().to_owned();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name])
                .env(MARK, "1")
                .env(
                    "HTTPS_PROXY",
                    "http://person:synthetic-password@proxy.test:3128",
                )
                .env("NO_PROXY", "intranet.test")
                .output()
                .unwrap();
            let shown = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{shown}");
            assert!(shown.contains("1 passed"), "{shown}");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let commands =
            NativeCommands::new(&root, RuntimeEnvironmentBackend::Cpu, worker()).unwrap();
        for id in 0..6 {
            let request = commands.expected(id).unwrap();
            assert_eq!(request.env.contains_key("HTTPS_PROXY"), id == 4);
            assert_eq!(request.env.contains_key("NO_PROXY"), id == 4);
            let shown = format!("{request:?}");
            assert!(!shown.contains("synthetic-password"));
        }
    }

    #[test]
    fn approved_command_paths_are_spelled_the_way_the_installer_spells_them() {
        // Python's `Path` collapses repeated separators and, on Windows, turns
        // every `/` into `\`. The requests are compared as text.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let typed = format!("{}//data", root.display());
        let commands =
            NativeCommands::new(Path::new(&typed), RuntimeEnvironmentBackend::Cpu, worker())
                .unwrap();
        for index in 0..6 {
            let request = commands.expected(index).unwrap();
            for text in request
                .argv
                .iter()
                .chain([&request.cwd])
                .chain(request.env.values())
                .filter(|text| text.starts_with(root.to_str().unwrap()))
            {
                let native: PathBuf = Path::new(text).components().collect();
                assert_eq!(text, native.to_str().unwrap());
                if cfg!(windows) {
                    assert!(!text.contains('/'), "{text}");
                }
            }
        }
    }

    #[tokio::test]
    async fn installer_protocol_requires_bounded_complete_lines() {
        use tokio::io::BufReader;
        let mut input = BufReader::new(b"{\"kind\":\"error\"}\n".as_slice());
        assert!(protocol_line(&mut input).await.unwrap().is_some());
        assert!(protocol_line(&mut input).await.unwrap().is_none());
        let oversized = vec![b'x'; 65_538];
        assert!(
            protocol_line(&mut BufReader::new(oversized.as_slice()))
                .await
                .is_err()
        );
        assert!(
            protocol_line(&mut BufReader::new(b"unterminated".as_slice()))
                .await
                .is_err()
        );
    }

    fn cpu_health_fixture() -> Value {
        let profile: toml::Value = toml::from_str(include_str!(
            "../../packaging/runtimes/python/cpu/pyproject.toml"
        ))
        .unwrap();
        let packages: serde_json::Map<String, Value> = profile["project"]["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|dependency| {
                let (name, version) = dependency.as_str().unwrap().split_once("==").unwrap();
                (name.to_owned(), json!(version))
            })
            .collect();
        json!({
            "python": "3.11.18",
            "packages": packages,
            "cuda_available": false,
            "cuda": null,
            "hip": null,
        })
    }

    fn installed_fixture(data: &Path) -> NativeCommands {
        let mut plan = worker();
        plan.adapter_sha256 = cortana::util::sha256_hex(b"synthetic adapter");
        let commands = NativeCommands::new(data, RuntimeEnvironmentBackend::Cpu, plan).unwrap();
        for path in [
            &commands.python,
            &commands.uv,
            &commands.environment_python,
            &commands.adapter,
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                path,
                if path == &commands.adapter {
                    b"synthetic adapter".as_slice()
                } else {
                    b"synthetic executable".as_slice()
                },
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        fs::create_dir_all(&commands.profile).unwrap();
        for (name, bytes) in bundled_files(RuntimeEnvironmentBackend::Cpu) {
            if let Some(name) = name.strip_prefix("runtime-profiles/cpu/") {
                fs::write(commands.profile.join(name), bytes).unwrap();
            }
        }
        let receipt = json!({
            "contract_version":"cortana.python-runtime-install.v2", "installation_id":"e".repeat(32), "plan_digest":commands.worker.plan_digest,
            "backend":"cpu", "platform":"macos-aarch64", "python":path_text(commands.environment_python.strip_prefix(&commands.directory).unwrap()).unwrap(),
            "adapter":"adapter.pyz", "adapter_sha256":commands.worker.adapter_sha256, "health_sha256":commands.worker.health_sha256,
            "health":cpu_health_fixture()
        });
        fs::write(
            commands.directory.join(".cortana-runtime.json"),
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
        commands
    }

    #[test]
    fn runtime_receipt_requires_current_adapter_profiles_and_direct_package_health() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let commands = installed_fixture(&root);
        assert!(commands.existing_receipt().unwrap());
        fs::write(&commands.adapter, b"unapproved adapter").unwrap();
        assert!(commands.existing_receipt().is_err());
        fs::write(&commands.adapter, b"synthetic adapter").unwrap();
        fs::write(commands.profile.join("uv.lock"), b"changed dependencies").unwrap();
        assert!(commands.existing_receipt().is_err());
        let mut health = cpu_health_fixture();
        commands.validate_health(&health).unwrap();
        health["packages"]["torch"] = "unapproved-version".into();
        assert!(commands.validate_health(&health).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn installed_environment_only_allows_the_expected_managed_python_symlink() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let commands = installed_fixture(&root);
        fs::remove_file(&commands.environment_python).unwrap();
        symlink(&commands.python, &commands.environment_python).unwrap();
        assert!(commands.existing_receipt().unwrap());
        fs::remove_file(&commands.environment_python).unwrap();
        let foreign = root.join("unowned-python");
        fs::write(&foreign, b"unapproved executable").unwrap();
        symlink(&foreign, &commands.environment_python).unwrap();
        assert!(commands.existing_receipt().is_err());
    }

    #[test]
    fn command_messages_reject_unknown_fields_boolean_ids_and_oversized_replies() {
        let commands = NativeCommands::new(
            Path::new("/synthetic/data"),
            RuntimeEnvironmentBackend::Cpu,
            worker(),
        )
        .unwrap();
        let request = commands.expected(0).unwrap();
        let base = json!({"kind":"command", "id":0, "argv":request.argv, "cwd":request.cwd, "env":request.env, "timeout_seconds":10});
        assert!(serde_json::from_value::<CommandRequest>(base.clone()).is_ok());
        let mut unknown = base.clone();
        unknown["extra"] = true.into();
        assert!(serde_json::from_value::<CommandRequest>(unknown).is_err());
        let mut boolean = base;
        boolean["id"] = false.into();
        assert!(serde_json::from_value::<CommandRequest>(boolean).is_err());
        let reply = command_result(0, "uv pinned version".into()).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&reply).unwrap()["id"], 0);
        assert!(command_result(0, "\"".repeat(40_000)).is_err());
    }

    #[test]
    fn cancellation_marker_removes_only_the_marker_it_created() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let path;
        {
            let mut marker = CancellationMarker::new(&data, None).unwrap();
            path = marker.path.clone();
            assert!(!marker.requested());
            marker.signal().unwrap();
            assert!(marker.requested());
        }
        assert!(!path.exists());
        let external = data.join(format!(".runtime-cancel-{}", "a".repeat(32)));
        fs::write(&external, "native host owns this marker").unwrap();
        {
            let mut marker = CancellationMarker::new(&data, Some(&external)).unwrap();
            assert!(marker.requested());
            marker.signal().unwrap();
        }
        assert_eq!(
            fs::read_to_string(&external).unwrap(),
            "native host owns this marker"
        );
        assert!(CancellationMarker::new(&data, Some(&data.join("unowned-marker"))).is_err());
    }

    #[test]
    fn installed_worker_event_cannot_rebind_the_approved_paths() {
        let commands = NativeCommands::new(
            Path::new("/synthetic/data"),
            RuntimeEnvironmentBackend::Cpu,
            worker(),
        )
        .unwrap();
        let mut event = WorkerInstalled {
            kind: "installed".into(),
            contract_version: "cortana.runtime-installer.v1".into(),
            plan_digest: commands.worker.plan_digest.clone(),
            directory: path_text(&commands.directory).unwrap(),
            python: path_text(&commands.environment_python).unwrap(),
            adapter: path_text(&commands.adapter).unwrap(),
        };
        event.validate(&commands).unwrap();
        event.python = "/unapproved/interpreter".into();
        assert!(event.validate(&commands).is_err());
    }

    #[tokio::test]
    async fn forced_rollback_removes_only_this_operations_unfinished_directory() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let commands =
            NativeCommands::new(&data, RuntimeEnvironmentBackend::Cpu, worker()).unwrap();
        fs::create_dir_all(&commands.directory).unwrap();
        fs::write(
            data.join(super::super::runtime_environment_store::LOCK_FILE),
            b"",
        )
        .unwrap();
        let pending = commands.directory.join(".install-pending.json");
        fs::write(&pending, serde_json::to_vec(&json!({"contract_version":"cortana.python-runtime-pending.v1","plan_digest":commands.worker.plan_digest,"operation_id":"a".repeat(32)})).unwrap()).unwrap();
        fs::write(
            commands.directory.join(".archive-download-interrupted"),
            b"owned partial archive",
        )
        .unwrap();
        let own_stage = commands
            .root
            .join(format!(".runtime-pending-{}-unpublished", "a".repeat(32)));
        let foreign_stage = commands
            .root
            .join(format!(".runtime-pending-{}-unpublished", "c".repeat(32)));
        fs::create_dir(&own_stage).unwrap();
        fs::create_dir(&foreign_stage).unwrap();
        commands.rollback(&"b".repeat(32)).await.unwrap();
        assert!(commands.directory.exists());
        assert!(own_stage.exists());
        fs::write(
            commands.directory.join(".cortana-runtime.json"),
            b"completed receipt must be preserved",
        )
        .unwrap();
        commands.rollback(&"a".repeat(32)).await.unwrap();
        assert!(commands.directory.exists());
        fs::remove_file(commands.directory.join(".cortana-runtime.json")).unwrap();
        let lock =
            open_regular(&data.join(super::super::runtime_environment_store::LOCK_FILE)).unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(lock);
        });
        commands.rollback(&"a".repeat(32)).await.unwrap();
        release.join().unwrap();
        assert!(!commands.directory.exists());
        assert!(!own_stage.exists());
        assert!(foreign_stage.exists());
        assert!(
            data.join(super::super::runtime_environment_store::LOCK_FILE)
                .is_file()
        );
    }
}
