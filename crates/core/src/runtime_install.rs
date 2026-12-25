//! Verified installation of fixed, publisher-built runtime distributions.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const REGISTRY_JSON: &str = include_str!("../../../packaging/runtimes/registry-v1.json");
const REGISTRY_CONTRACT: &str = "cortana.runtime-registry.v1";
const RECEIPT_FILE: &str = ".cortana-runtime-install.json";
const MAX_PACKAGES: usize = 32;
const MAX_ARCHIVES_PER_PACKAGE: usize = 2;
const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_EXPANDED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 50_000;
const MAX_PATH_BYTES: usize = 512;
const MAX_PATH_DEPTH: usize = 32;
const MAX_LINK_CHAIN_DEPTH: usize = 128;

#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeOperatingSystem {
    Macos,
    Linux,
    Windows,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeArchitecture {
    X86_64,
    Aarch64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeBackend {
    Cpu,
    Metal,
    Cuda,
    Rocm,
    Vulkan,
    Openvino,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ArchiveFormat {
    TarGz,
    Zip,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum ArchiveRole {
    Runtime,
    RuntimeLibraries,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RuntimeArchive {
    name: String,
    url: String,
    size_bytes: u64,
    sha256: String,
    format: ArchiveFormat,
    role: ArchiveRole,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
struct RuntimePlatform {
    os: RuntimeOperatingSystem,
    architecture: RuntimeArchitecture,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RuntimePackage {
    id: String,
    version: String,
    release_channel: String,
    publisher: String,
    platform: RuntimePlatform,
    backend: RuntimeBackend,
    backend_abi: String,
    minimum_driver_major: Option<u32>,
    installable: bool,
    unsupported_reason: Option<String>,
    archives: Vec<RuntimeArchive>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RuntimeRegistryDocument {
    contract_version: String,
    generated_from_release: String,
    release_published_at: String,
    packages: Vec<RuntimePackage>,
}

/// A validated, fixed runtime registry compiled into this release.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeRegistry {
    packages: Vec<RuntimePackage>,
}

/// Host facts used to refuse a plan when its backend runtime is unknown.
/// `verified_backend_abi` must come from a local OS/driver compatibility probe.
/// For CUDA, `driver_major` is the installed driver branch, never the driver's
/// reported maximum supported CUDA toolkit version.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeHostProfile {
    pub os: RuntimeOperatingSystem,
    pub architecture: RuntimeArchitecture,
    pub verified_backend_abi: Option<String>,
    pub driver_major: Option<u32>,
}

/// A plan can only be obtained by resolving an entry in the bundled registry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeInstallPlan {
    package: RuntimePackage,
    required_executable: Option<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RuntimeArchivePin {
    pub name: String,
    pub url: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
struct PythonBootstrapRegistry {
    contract_version: String,
    python: PythonBootstrapDistribution,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PythonBootstrapDistribution {
    version: String,
    publisher: String,
    release_url: String,
    distributions: BTreeMap<String, RuntimeArchivePin>,
}

impl RuntimeInstallPlan {
    /// Resolve the bundled interpreter pin without running a host interpreter.
    pub fn python_bootstrap(
        os: RuntimeOperatingSystem,
        architecture: RuntimeArchitecture,
    ) -> Result<Self> {
        let (platform_key, triple, executable) = match (os, architecture) {
            (RuntimeOperatingSystem::Macos, RuntimeArchitecture::Aarch64) => (
                "macos-aarch64",
                "aarch64-apple-darwin",
                "python/bin/python3.11",
            ),
            (RuntimeOperatingSystem::Macos, RuntimeArchitecture::X86_64) => (
                "macos-x86_64",
                "x86_64-apple-darwin",
                "python/bin/python3.11",
            ),
            (RuntimeOperatingSystem::Linux, RuntimeArchitecture::Aarch64) => (
                "linux-aarch64",
                "aarch64-unknown-linux-gnu",
                "python/bin/python3.11",
            ),
            (RuntimeOperatingSystem::Linux, RuntimeArchitecture::X86_64) => (
                "linux-x86_64",
                "x86_64-unknown-linux-gnu",
                "python/bin/python3.11",
            ),
            (RuntimeOperatingSystem::Windows, RuntimeArchitecture::X86_64) => (
                "windows-x86_64",
                "x86_64-pc-windows-msvc",
                "python/python.exe",
            ),
            _ => bail!("no pinned Python bootstrap is published for this host"),
        };
        let registry: PythonBootstrapRegistry = serde_json::from_str(include_str!(
            "../../../packaging/runtimes/python/distributions-v1.json"
        ))
        .context("invalid bundled Python bootstrap registry")?;
        ensure!(
            registry.contract_version == "cortana.python-runtime-distributions.v1",
            "unknown Python bootstrap registry contract"
        );
        let distribution = registry.python;
        let (python_version, release) = distribution
            .version
            .split_once('+')
            .context("Python bootstrap version has no pinned release")?;
        ensure!(
            python_version.starts_with("3.11.")
                && is_safe_version(python_version)
                && release.len() == 8
                && release.bytes().all(|byte| byte.is_ascii_digit())
                && distribution.publisher == "astral-sh/python-build-standalone"
                && distribution.release_url
                    == format!(
                        "https://github.com/astral-sh/python-build-standalone/releases/tag/{release}"
                    ),
            "invalid Python bootstrap publisher or release"
        );
        let archive = distribution
            .distributions
            .get(platform_key)
            .context("Python bootstrap has no archive for this host")?;
        let expected_name = format!(
            "cpython-{}-{triple}-install_only.tar.gz",
            distribution.version
        );
        let expected_url = format!(
            "https://github.com/astral-sh/python-build-standalone/releases/download/{release}/{}",
            expected_name.replace('+', "%2B")
        );
        ensure!(
            archive.name == expected_name
                && archive.url == expected_url
                && archive.size_bytes > 0
                && archive.size_bytes <= MAX_ARCHIVE_BYTES
                && is_sha256(&archive.sha256),
            "invalid Python bootstrap archive pin"
        );
        Ok(Self {
            package: RuntimePackage {
                id: format!("cpython-bootstrap-{platform_key}"),
                version: format!("{python_version}-{release}"),
                release_channel: "upstream-release".into(),
                publisher: distribution.publisher,
                platform: RuntimePlatform { os, architecture },
                backend: RuntimeBackend::Cpu,
                backend_abi: "cpu".into(),
                minimum_driver_major: None,
                installable: true,
                unsupported_reason: None,
                archives: vec![RuntimeArchive {
                    name: archive.name.clone(),
                    url: archive.url.clone(),
                    size_bytes: archive.size_bytes,
                    sha256: archive.sha256.clone(),
                    format: ArchiveFormat::TarGz,
                    role: ArchiveRole::Runtime,
                }],
            },
            required_executable: Some(PathBuf::from(executable)),
        })
    }

    pub fn required_executable(&self) -> Option<&Path> {
        self.required_executable.as_deref()
    }
    pub fn id(&self) -> &str {
        &self.package.id
    }

    pub fn version(&self) -> &str {
        &self.package.version
    }

    pub fn backend(&self) -> RuntimeBackend {
        self.package.backend
    }

    pub fn platform(&self) -> (RuntimeOperatingSystem, RuntimeArchitecture) {
        (self.package.platform.os, self.package.platform.architecture)
    }

    pub fn archive_count(&self) -> usize {
        self.package.archives.len()
    }

    pub fn package_digest(&self) -> Result<String> {
        let metadata = serde_json::to_vec(&(&self.package, &self.required_executable))?;
        Ok(crate::util::sha256_hex(metadata))
    }

    /// Publisher pins for the exact archives the installer accepts, in required input order.
    pub fn archives(&self) -> impl Iterator<Item = RuntimeArchivePin> + '_ {
        self.package
            .archives
            .iter()
            .map(|archive| RuntimeArchivePin {
                name: archive.name.clone(),
                url: archive.url.clone(),
                size_bytes: archive.size_bytes,
                sha256: archive.sha256.clone(),
            })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct InstallReceipt {
    contract_version: String,
    package_id: String,
    version: String,
    publisher: String,
    backend: RuntimeBackend,
    installed_at_unix_seconds: u64,
    // Legacy v1 receipts remain usable. Native installations created by this
    // build have a fresh ID even when the same package is installed twice in a second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installation_id: Option<Uuid>,
    archives: Vec<ReceiptArchive>,
}

impl InstallReceipt {
    fn for_install(plan: &RuntimeInstallPlan, installed_at_unix_seconds: u64) -> Self {
        Self {
            contract_version: "cortana.runtime-install.v1".into(),
            package_id: plan.package.id.clone(),
            version: plan.package.version.clone(),
            publisher: plan.package.publisher.clone(),
            backend: plan.package.backend,
            installed_at_unix_seconds,
            installation_id: (plan.package.publisher == "ggml-org/llama.cpp").then(Uuid::new_v4),
            archives: plan
                .archives()
                .map(|archive| ReceiptArchive {
                    name: archive.name,
                    size_bytes: archive.size_bytes,
                    sha256: archive.sha256,
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ReceiptArchive {
    name: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledRuntime {
    pub id: String,
    pub version: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RuntimeInstallation {
    pub directory: PathBuf,
    pub receipt_digest: String,
    pub executable_available: bool,
}

/// A package identity for read-only inspection and approved removal.
pub struct RuntimeInspectionPlan(RuntimeInstallPlan);

impl RuntimeInspectionPlan {
    pub fn id(&self) -> &str {
        self.0.id()
    }

    pub fn version(&self) -> &str {
        self.0.version()
    }

    pub fn package_digest(&self) -> Result<String> {
        self.0.package_digest()
    }

    pub fn inspect(&self, data_dir: &Path) -> Result<Option<RuntimeInstallation>> {
        let Some((directory, receipt_digest)) = pinned_receipt(&self.0, data_dir)? else {
            return Ok(None);
        };
        Ok(Some(RuntimeInstallation {
            executable_available: verify_entry_point(&self.0, &directory).is_ok(),
            directory,
            receipt_digest,
        }))
    }

    pub fn remove(&self, data_dir: &Path, receipt_digest: &str) -> Result<()> {
        pinned_receipt(&self.0, data_dir)?.context("native_runtime_installation_changed")?;
        let _lock = runtime_mutation_lock(data_dir)?;
        let (directory, actual_digest) =
            pinned_receipt(&self.0, data_dir)?.context("native_runtime_installation_changed")?;
        ensure!(
            actual_digest == receipt_digest,
            "native_runtime_installation_changed"
        );
        remove_runtime_version(&directory, data_dir)
    }
}

/// Retain the shared lock while a child uses this owned installation.
/// This verifies receipt identity, not extracted payload hashes.
#[must_use = "retain the runtime lease throughout child use"]
pub struct RuntimeUseLease {
    runtime: InstalledRuntime,
    _file: File,
}

impl RuntimeUseLease {
    pub fn open(plan: &RuntimeInstallPlan, data_dir: &Path) -> Result<Option<Self>> {
        if find_installed_runtime(plan, data_dir)?.is_none() {
            return Ok(None);
        }
        let file = open_runtime_lock(data_dir, false)?;
        fs2::FileExt::try_lock_shared(&file).context("native_runtime_mutation_in_progress")?;
        Ok(find_installed_runtime(plan, data_dir)?.map(|runtime| Self {
            runtime,
            _file: file,
        }))
    }

    pub fn runtime(&self) -> &InstalledRuntime {
        &self.runtime
    }
}

#[cfg(unix)]
impl std::os::fd::AsRawFd for RuntimeUseLease {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self._file)
    }
}

fn open_runtime_lock(data_dir: &Path, create: bool) -> Result<File> {
    ensure_real_directory(data_dir)?;
    let path = data_dir.join(".cortana-native-runtime.lock");
    if path_exists_no_follow(&path)? {
        ensure_regular_file_no_follow(&path)?;
    }
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(create)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options
        .open(&path)
        .context("native_runtime_lock_unavailable")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && !metadata.is_symlink(),
        "native_runtime_lock_not_regular"
    );
    #[cfg(windows)]
    windows::validate_lock_file(&file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(metadata.nlink() == 1, "native_runtime_lock_not_owned");
    }
    Ok(file)
}

fn runtime_mutation_lock(data_dir: &Path) -> Result<File> {
    let file = open_runtime_lock(data_dir, true)?;
    fs2::FileExt::try_lock_exclusive(&file).context("native_runtime_in_use")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

impl RuntimeRegistry {
    /// Load and validate the registry shipped with the Cortana core binary.
    pub fn bundled() -> Result<Self> {
        let document: RuntimeRegistryDocument =
            serde_json::from_str(REGISTRY_JSON).context("invalid bundled runtime registry")?;
        validate_registry(&document)?;
        Ok(Self {
            packages: document.packages,
        })
    }

    /// Resolve only a bundled immutable package and require explicit host ABI evidence.
    pub fn resolve(
        &self,
        host: &RuntimeHostProfile,
        backend: RuntimeBackend,
    ) -> Result<RuntimeInstallPlan> {
        let plan = self.lookup(host.os, host.architecture, backend)?;
        let package = &plan.package;
        ensure!(
            package.backend == RuntimeBackend::Cpu
                || host.verified_backend_abi.as_deref() == Some(package.backend_abi.as_str()),
            "{} requires verified host ABI {}; host compatibility is missing or incompatible",
            package.id,
            package.backend_abi
        );
        if let Some(minimum_driver_major) = package.minimum_driver_major {
            ensure!(
                host.driver_major
                    .is_some_and(|major| major >= minimum_driver_major),
                "{} requires an NVIDIA driver compatible with CUDA 13.x (driver major >= {minimum_driver_major})",
                package.id
            );
        }
        Ok(plan)
    }

    /// Build the host profile for `backend` from probe evidence alone.
    ///
    /// The accelerator ABI is attached only when the probe positively shows
    /// what the pinned bundle needs: one Apple unified GPU for Metal, a Vulkan
    /// device for Vulkan, an AMD agent on the bundle's ROCm release line for
    /// ROCm, and an Intel GPU with its compute runtime for the bundled
    /// OpenVINO. Anything else leaves the ABI unset, so `resolve` refuses.
    /// CUDA also needs a driver branch and is not derived here.
    pub fn verified_host(
        &self,
        report: &crate::hardware::HardwareReport,
        backend: RuntimeBackend,
    ) -> Result<RuntimeHostProfile> {
        use crate::hardware::Availability;
        let (os, architecture) = match (report.os.as_str(), report.arch.as_str()) {
            ("linux", "x86_64") => (RuntimeOperatingSystem::Linux, RuntimeArchitecture::X86_64),
            ("linux", "aarch64") => (RuntimeOperatingSystem::Linux, RuntimeArchitecture::Aarch64),
            ("macos", "x86_64") => (RuntimeOperatingSystem::Macos, RuntimeArchitecture::X86_64),
            ("macos", "aarch64") => (RuntimeOperatingSystem::Macos, RuntimeArchitecture::Aarch64),
            ("windows", "x86_64") => (RuntimeOperatingSystem::Windows, RuntimeArchitecture::X86_64),
            _ => bail!("no pinned runtime is published for this host"),
        };
        let probed = |name: &str| {
            report
                .backends
                .iter()
                .find(|entry| entry.name == name && entry.availability == Availability::Available)
        };
        let abi = self.lookup(os, architecture, backend)?.package.backend_abi;
        let verified = match backend {
            RuntimeBackend::Cpu | RuntimeBackend::Cuda => false,
            RuntimeBackend::Metal => {
                probed("metal").is_some()
                    && matches!(report.gpus.as_slice(), [gpu] if gpu.vendor == "apple" && gpu.unified_memory)
            }
            RuntimeBackend::Vulkan => probed("vulkan").is_some(),
            RuntimeBackend::Rocm => abi.strip_prefix("rocm-").is_some_and(|line| {
                probed("rocm")
                    .and_then(|entry| entry.version.as_deref())
                    .and_then(|version| version.strip_prefix(line))
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '-']))
            }),
            RuntimeBackend::Openvino => {
                probed("openvino").is_some() && report.gpus.iter().any(|gpu| gpu.vendor == "intel")
            }
        };
        Ok(RuntimeHostProfile {
            os,
            architecture,
            verified_backend_abi: verified.then_some(abi),
            driver_major: None,
        })
    }

    /// Identify the owned package without claiming that the backend can run.
    pub fn inspection_plan(
        &self,
        os: RuntimeOperatingSystem,
        architecture: RuntimeArchitecture,
        backend: RuntimeBackend,
    ) -> Result<RuntimeInspectionPlan> {
        self.lookup(os, architecture, backend)
            .map(RuntimeInspectionPlan)
    }

    fn lookup(
        &self,
        os: RuntimeOperatingSystem,
        architecture: RuntimeArchitecture,
        backend: RuntimeBackend,
    ) -> Result<RuntimeInstallPlan> {
        let package = self
            .packages
            .iter()
            .find(|package| {
                package.platform.os == os
                    && package.platform.architecture == architecture
                    && package.backend == backend
            })
            .ok_or_else(|| {
                anyhow::anyhow!("no pinned {backend:?} runtime is published for this host")
            })?;

        ensure!(
            package.installable,
            "runtime {} is unavailable: {}",
            package.id,
            package
                .unsupported_reason
                .as_deref()
                .unwrap_or("publisher does not support this host")
        );
        Ok(RuntimeInstallPlan {
            package: package.clone(),
            required_executable: Some(match package.platform.os {
                RuntimeOperatingSystem::Windows => PathBuf::from("llama-server.exe"),
                RuntimeOperatingSystem::Macos | RuntimeOperatingSystem::Linux => {
                    PathBuf::from(format!("llama-{}/llama-server", package.version))
                }
            }),
        })
    }
}

/// Verify publisher archive hashes, extract into a private staging directory, and atomically publish.
pub fn install_runtime(
    plan: &RuntimeInstallPlan,
    downloaded_archives: &[PathBuf],
    data_dir: &Path,
    is_cancelled: impl Fn() -> bool,
) -> Result<InstalledRuntime> {
    ensure!(
        downloaded_archives.len() == plan.package.archives.len(),
        "runtime {} requires exactly {} archive files",
        plan.package.id,
        plan.package.archives.len()
    );
    ensure!(
        !is_cancelled(),
        "runtime installation cancelled before verification"
    );

    let _mutation = runtime_mutation_lock(data_dir)?;
    let runtime_root = ensure_runtime_root(data_dir)?;
    remove_abandoned_staging(&runtime_root)?;
    let staging = runtime_root.join(format!(".staging-{}", Uuid::new_v4()));
    create_private_dir(&staging)?;
    let mut cleanup = StagingDirectory::new(staging.clone());
    let archive_dir = staging.join("archives");
    let payload_dir = staging.join("payload");
    create_private_dir(&archive_dir)?;
    create_private_dir(&payload_dir)?;

    let mut verified_archives = Vec::with_capacity(downloaded_archives.len());
    for (index, (archive, source)) in plan
        .package
        .archives
        .iter()
        .zip(downloaded_archives)
        .enumerate()
    {
        ensure!(
            !is_cancelled(),
            "runtime installation cancelled during verification"
        );
        let copied = archive_dir.join(format!("archive-{index}"));
        verify_and_copy_archive(source, &copied, archive, &is_cancelled)?;
        verified_archives.push(copied);
    }

    let mut extraction = ExtractionState::default();
    let omit_terminfo = plan.package.platform.os == RuntimeOperatingSystem::Linux
        && plan.package.publisher == "astral-sh/python-build-standalone";
    for (archive, verified_path) in plan.package.archives.iter().zip(verified_archives) {
        ensure!(
            !is_cancelled(),
            "runtime installation cancelled before extraction"
        );
        match archive.format {
            ArchiveFormat::TarGz => extract_tar_gz(
                &verified_path,
                &payload_dir,
                &mut extraction,
                omit_terminfo,
                &is_cancelled,
            )?,
            ArchiveFormat::Zip => {
                extract_zip(&verified_path, &payload_dir, &mut extraction, &is_cancelled)?
            }
        }
    }
    materialize_internal_links(&payload_dir, &mut extraction, &is_cancelled)?;
    if let Some(relative) = &plan.required_executable {
        validate_archive_path(
            relative
                .to_str()
                .context("runtime entry point is invalid")?,
            false,
        )?;
        let executable = payload_dir.join(relative);
        ensure_regular_file_no_follow(&executable)
            .context("runtime archive has no required executable entry point")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                fs::metadata(&executable)?.permissions().mode() & 0o100 != 0,
                "runtime entry point lacks executable permissions"
            );
        }
    }
    ensure!(
        !is_cancelled(),
        "runtime installation cancelled before publication"
    );

    let receipt = InstallReceipt::for_install(
        plan,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs(),
    );
    let receipt_path = payload_dir.join(RECEIPT_FILE);
    write_private_file(&receipt_path, &serde_json::to_vec(&receipt)?)?;

    fs::remove_dir_all(&archive_dir).context("failed to clean verified archive staging")?;
    let package_dir = runtime_root.join(&plan.package.id);
    let installed_path = package_dir.join(&plan.package.version);
    ensure!(
        !path_exists_no_follow(&installed_path)?,
        "runtime version is already installed: {} {}",
        plan.package.id,
        plan.package.version
    );
    cleanup.track_package_dir(package_dir.clone());
    create_private_dir(&package_dir)?;
    ensure_real_directory(&package_dir)?;
    fs::rename(&payload_dir, &installed_path)
        .context("failed to atomically publish verified runtime")?;
    if let Err(error) = fs::remove_dir(&staging) {
        let _ = fs::remove_dir_all(&installed_path);
        return Err(error).context("failed to finalize runtime publication");
    }
    cleanup.disarm();

    Ok(InstalledRuntime {
        id: plan.package.id.clone(),
        version: plan.package.version.clone(),
        path: installed_path,
    })
}

/// Find an owned installation with matching archive pins and a usable entry point.
/// This checks installation identity; it does not rehash the extracted payload.
pub fn find_installed_runtime(
    plan: &RuntimeInstallPlan,
    data_dir: &Path,
) -> Result<Option<InstalledRuntime>> {
    let Some((path, _)) = pinned_receipt(plan, data_dir)? else {
        return Ok(None);
    };
    verify_entry_point(plan, &path)?;
    Ok(Some(InstalledRuntime {
        id: plan.id().to_owned(),
        version: plan.version().to_owned(),
        path,
    }))
}

fn pinned_receipt(plan: &RuntimeInstallPlan, data_dir: &Path) -> Result<Option<(PathBuf, String)>> {
    ensure!(
        !data_dir.as_os_str().is_empty()
            && !data_dir
                .components()
                .any(|part| matches!(part, Component::ParentDir | Component::CurDir)),
        "runtime data directory is invalid"
    );
    for ancestor in data_dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if !path_exists_no_follow(ancestor)? {
            return Ok(None);
        }
        ensure_real_directory(ancestor)?;
    }
    let mut installed_path = data_dir.to_path_buf();
    for component in [
        None,
        Some("runtimes"),
        Some(plan.id()),
        Some(plan.version()),
    ] {
        if let Some(component) = component {
            installed_path.push(component);
        }
        if !path_exists_no_follow(&installed_path)? {
            return Ok(None);
        }
        ensure_real_directory(&installed_path)?;
    }
    let receipt_path = installed_path.join(RECEIPT_FILE);
    ensure_regular_file_no_follow(&receipt_path)?;
    let input = open_read_nofollow(&receipt_path)?;
    ensure!(
        input.metadata()?.is_file() && input.metadata()?.len() <= 64 * 1024,
        "runtime install receipt exceeds size limit or is not regular"
    );
    let mut bytes = Vec::new();
    input.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 64 * 1024,
        "runtime install receipt exceeds size limit"
    );
    let receipt: InstallReceipt =
        serde_json::from_slice(&bytes).context("runtime install receipt is invalid")?;
    let expected_archives = plan
        .archives()
        .map(|pin| ReceiptArchive {
            name: pin.name,
            size_bytes: pin.size_bytes,
            sha256: pin.sha256,
        })
        .collect::<Vec<_>>();
    ensure!(
        receipt.contract_version == "cortana.runtime-install.v1"
            && receipt.package_id == plan.id()
            && receipt.version == plan.version()
            && receipt.publisher == plan.package.publisher
            && receipt.backend == plan.backend()
            && receipt.archives == expected_archives,
        "runtime install receipt does not match the pinned plan"
    );
    Ok(Some((installed_path, crate::util::sha256_hex(bytes))))
}

fn verify_entry_point(plan: &RuntimeInstallPlan, installed_path: &Path) -> Result<()> {
    if let Some(relative) = plan.required_executable() {
        let mut path = installed_path.to_path_buf();
        for component in relative
            .parent()
            .context("runtime entry point has no parent")?
            .components()
        {
            let Component::Normal(segment) = component else {
                bail!("runtime entry point is invalid")
            };
            path.push(segment);
            ensure_real_directory(&path)?;
        }
        let executable = installed_path.join(relative);
        ensure_regular_file_no_follow(&executable)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                fs::metadata(&executable)?.permissions().mode() & 0o100 != 0,
                "runtime entry point lacks executable permissions"
            );
        }
    }
    Ok(())
}

/// Remove only a version directory with a Cortana receipt matching the requested package.
pub fn uninstall_runtime(data_dir: &Path, id: &str, version: &str) -> Result<()> {
    ensure!(
        is_safe_id(id) && is_safe_version(version),
        "invalid runtime identity"
    );
    ensure_real_directory(data_dir)?;
    let runtime_root = data_dir.join("runtimes");
    if !path_exists_no_follow(&runtime_root)? {
        return Ok(());
    }
    ensure_real_directory(&runtime_root)?;
    let _mutation = runtime_mutation_lock(data_dir)?;
    let package_dir = runtime_root.join(id);
    if !path_exists_no_follow(&package_dir)? {
        return Ok(());
    }
    ensure_real_directory(&package_dir)?;
    let installed_path = package_dir.join(version);
    if !path_exists_no_follow(&installed_path)? {
        return Ok(());
    }
    ensure_real_directory(&installed_path)?;
    let receipt_path = installed_path.join(RECEIPT_FILE);
    ensure_regular_file_no_follow(&receipt_path)?;
    ensure!(
        fs::metadata(&receipt_path)?.len() <= 64 * 1024,
        "runtime install receipt exceeds size limit"
    );
    let receipt: InstallReceipt = serde_json::from_slice(&fs::read(&receipt_path)?)
        .context("runtime install receipt is invalid")?;
    ensure!(
        receipt.contract_version == "cortana.runtime-install.v1"
            && receipt.package_id == id
            && receipt.version == version,
        "runtime install receipt does not match requested package"
    );
    remove_runtime_version(&installed_path, data_dir)
}

fn remove_runtime_version(directory: &Path, data_dir: &Path) -> Result<()> {
    let package = directory
        .parent()
        .context("runtime package directory is invalid")?;
    fs::remove_dir_all(directory).context("failed to remove owned runtime version")?;
    remove_dir_if_empty(package)?;
    remove_dir_if_empty(&data_dir.join("runtimes"))?;
    Ok(())
}

#[derive(Default)]
struct ExtractionState {
    expanded_bytes: u64,
    entry_count: usize,
    nodes: BTreeMap<String, (String, bool)>,
    links: Vec<PendingLink>,
}

struct PendingLink {
    path: PathBuf,
    target: String,
}

struct StagingDirectory {
    path: PathBuf,
    armed: bool,
    package_dir: Option<PathBuf>,
}

impl StagingDirectory {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            armed: true,
            package_dir: None,
        }
    }

    fn track_package_dir(&mut self, path: PathBuf) {
        self.package_dir = Some(path);
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
            if let Some(package_dir) = &self.package_dir {
                let _ = fs::remove_dir(package_dir);
            }
            if let Some(parent) = self.path.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

fn validate_registry(document: &RuntimeRegistryDocument) -> Result<()> {
    ensure!(
        document.contract_version == REGISTRY_CONTRACT,
        "unknown runtime registry contract"
    );
    ensure!(
        document.packages.len() <= MAX_PACKAGES,
        "runtime registry exceeds package limit"
    );
    ensure!(
        document.generated_from_release
            == "https://github.com/ggml-org/llama.cpp/releases/tag/b12374"
            && document.release_published_at.ends_with('Z'),
        "runtime registry release metadata is invalid"
    );
    ensure!(
        document.packages.len() == 14,
        "runtime registry does not contain the complete pinned llama.cpp asset set"
    );
    let mut package_ids = BTreeSet::new();
    let mut tuples = BTreeSet::new();
    for package in &document.packages {
        ensure!(
            is_safe_id(&package.id)
                && package.id == expected_package_id(package.platform, package.backend)
                && is_safe_version(&package.version)
                && package.version == "b12374"
                && package.release_channel == "upstream-prerelease"
                && package.publisher == "ggml-org/llama.cpp"
                && package.backend_abi == expected_backend_abi(package.backend)
                && package.archives.len() <= MAX_ARCHIVES_PER_PACKAGE
                && !package.archives.is_empty()
                && package_ids.insert(package.id.as_str())
                && tuples.insert((package.platform, package.backend)),
            "invalid or duplicate runtime package metadata"
        );
        ensure!(
            package.installable == package.unsupported_reason.is_none(),
            "runtime support flag and reason disagree"
        );
        ensure!(
            package.minimum_driver_major
                == (package.backend == RuntimeBackend::Cuda).then_some(620),
            "CUDA runtime minimum driver metadata is missing or misplaced"
        );
        let mut roles = BTreeSet::new();
        for archive in &package.archives {
            ensure!(
                is_safe_archive_name(&archive.name)
                    && archive.size_bytes > 0
                    && archive.size_bytes <= MAX_ARCHIVE_BYTES
                    && is_sha256(&archive.sha256)
                    && archive.url.starts_with(
                        "https://github.com/ggml-org/llama.cpp/releases/download/b12374/"
                    )
                    && archive.url.ends_with(&format!("/{}", archive.name))
                    && roles.insert(archive.role),
                "invalid or duplicate runtime archive metadata"
            );
            match archive.format {
                ArchiveFormat::TarGz => ensure!(
                    archive.name.ends_with(".tar.gz")
                        && package.platform.os != RuntimeOperatingSystem::Windows,
                    "tar archive extension mismatch"
                ),
                ArchiveFormat::Zip => ensure!(
                    archive.name.ends_with(".zip")
                        && package.platform.os == RuntimeOperatingSystem::Windows,
                    "zip archive extension mismatch"
                ),
            }
        }
        ensure!(
            roles.contains(&ArchiveRole::Runtime),
            "runtime package has no executable archive"
        );
        ensure!(
            package.backend != RuntimeBackend::Cuda
                || (package.archives.len() == 2 && roles.contains(&ArchiveRole::RuntimeLibraries)),
            "CUDA package must pin runtime and CUDA companion archives"
        );
        ensure!(
            package.backend == RuntimeBackend::Cuda || package.archives.len() == 1,
            "unexpected companion archive for non-CUDA runtime"
        );
    }
    Ok(())
}

fn expected_package_id(platform: RuntimePlatform, backend: RuntimeBackend) -> String {
    let os = match platform.os {
        RuntimeOperatingSystem::Macos => "macos",
        RuntimeOperatingSystem::Linux => "linux",
        RuntimeOperatingSystem::Windows => "windows",
    };
    let architecture = match platform.architecture {
        RuntimeArchitecture::X86_64 => "x86_64",
        RuntimeArchitecture::Aarch64 => "aarch64",
    };
    let backend = match backend {
        RuntimeBackend::Cpu => "cpu",
        RuntimeBackend::Metal => "metal",
        RuntimeBackend::Cuda => "cuda",
        RuntimeBackend::Rocm => "rocm",
        RuntimeBackend::Vulkan => "vulkan",
        RuntimeBackend::Openvino => "openvino",
    };
    format!("llama.cpp-{os}-{architecture}-{backend}")
}

fn expected_backend_abi(backend: RuntimeBackend) -> &'static str {
    match backend {
        RuntimeBackend::Cpu => "cpu",
        RuntimeBackend::Metal => "metal",
        RuntimeBackend::Cuda => "cuda-13.5",
        RuntimeBackend::Rocm => "rocm-10.0",
        RuntimeBackend::Vulkan => "vulkan-driver",
        RuntimeBackend::Openvino => "openvino-2026.4.1",
    }
}

fn ensure_runtime_root(data_dir: &Path) -> Result<PathBuf> {
    ensure_real_directory(data_dir)?;
    let root = data_dir.join("runtimes");
    create_private_dir(&root)?;
    ensure_real_directory(&root)?;
    Ok(root)
}

/// Delete what an install killed part-way left behind: up to the archives plus
/// the whole expanded runtime. Requires the mutation lock, which proves that no
/// other install is still using its staging directory.
fn remove_abandoned_staging(runtime_root: &Path) -> Result<()> {
    for entry in fs::read_dir(runtime_root)? {
        let entry = entry?;
        let abandoned = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(".staging-"))
            .is_some_and(|id| Uuid::parse_str(id).is_ok());
        if abandoned && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path()).context("failed to remove abandoned staging")?;
        }
    }
    Ok(())
}

fn create_private_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "refusing non-directory or symlink at {}",
                path.display()
            );
            set_private_dir_permissions(path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path)
                .with_context(|| format!("failed to create directory {}", path.display()))?;
            set_private_dir_permissions(path)?;
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", path.display()));
        }
    }
    Ok(())
}

fn ensure_real_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("directory does not exist: {}", path.display()))?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "refusing non-directory or symlink at {}",
        path.display()
    );
    Ok(())
}

fn ensure_regular_file_no_follow(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("file does not exist: {}", path.display()))?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "refusing non-regular file or symlink at {}",
        path.display()
    );
    Ok(())
}

fn path_exists_no_follow(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

fn verify_and_copy_archive(
    source: &Path,
    destination: &Path,
    expected: &RuntimeArchive,
    is_cancelled: &impl Fn() -> bool,
) -> Result<()> {
    ensure_regular_file_no_follow(source)?;
    let metadata = fs::symlink_metadata(source)?;
    ensure!(
        metadata.len() == expected.size_bytes,
        "archive size mismatch for {}",
        expected.name
    );
    let mut input = open_read_nofollow(source)?;
    let mut output = create_new_file(destination)?;
    let mut hasher = Sha256::new();
    let mut copied = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        ensure!(
            !is_cancelled(),
            "runtime installation cancelled while verifying archive"
        );
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        copied = copied
            .checked_add(read as u64)
            .ok_or_else(|| anyhow::anyhow!("archive size overflow"))?;
        ensure!(
            copied <= expected.size_bytes,
            "archive grew while being verified"
        );
        hasher.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
    ensure!(
        copied == expected.size_bytes,
        "archive size changed while being verified"
    );
    ensure!(
        hex_lower(&hasher.finalize()) == expected.sha256,
        "SHA-256 mismatch for runtime archive {}",
        expected.name
    );
    output.sync_all()?;
    Ok(())
}

fn extract_tar_gz(
    archive_path: &Path,
    destination: &Path,
    state: &mut ExtractionState,
    omit_terminfo: bool,
    is_cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let decoder = GzDecoder::new(open_read_nofollow(archive_path)?);
    let mut archive = tar::Archive::new(decoder);
    for entry in archive.entries().context("invalid tar.gz archive")? {
        ensure!(
            !is_cancelled(),
            "runtime installation cancelled during extraction"
        );
        let mut entry = entry.context("invalid tar entry")?;
        let entry_type = entry.header().entry_type();
        let path = entry
            .path()
            .context("invalid tar entry path")?
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("runtime archive contains a non-UTF8 path"))?
            .to_string();
        let is_directory = entry_type.is_dir();
        ensure!(
            !entry_type.is_hard_link(),
            "runtime archive contains an unsupported hard link"
        );
        ensure!(
            is_directory || entry_type.is_file() || entry_type.is_symlink(),
            "runtime archive contains unsupported link or special entry"
        );
        let relative = validate_archive_path(&path, is_directory)?;
        // The pinned CPython build ships case-distinct terminal database
        // entries. Headless model workers do not need a bundled terminfo
        // database. Keep validating paths and counting all archive entries.
        if omit_terminfo && relative.starts_with("python/share/terminfo") {
            state.count_entry()?;
            if entry_type.is_file() {
                state.reserve_file(entry.size())?;
            }
            continue;
        }
        state.register(&relative, is_directory)?;
        if entry_type.is_symlink() {
            let link_target = entry
                .link_name()
                .context("invalid tar symlink target")?
                .ok_or_else(|| anyhow::anyhow!("tar symlink target is missing"))?
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("tar symlink target is non-UTF8"))?
                .to_string();
            state.links.push(PendingLink {
                path: relative,
                target: link_target,
            });
            continue;
        }
        let target = destination.join(&relative);
        if is_directory {
            create_archive_directory(destination, &relative)?;
            continue;
        }
        let size = entry.size();
        state.reserve_file(size)?;
        create_archive_parent_directories(destination, &relative)?;
        let mut output = create_new_file(&target)?;
        let copied = copy_cancellable(&mut entry, &mut output, is_cancelled)?;
        ensure!(copied == size, "truncated runtime archive member");
        set_archive_file_permissions(&target, entry.header().mode().unwrap_or(0o644))?;
    }
    Ok(())
}

fn extract_zip(
    archive_path: &Path,
    destination: &Path,
    state: &mut ExtractionState,
    is_cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let file = open_read_nofollow(archive_path)?;
    let mut archive = zip::ZipArchive::new(file).context("invalid ZIP archive")?;
    ensure!(
        archive.len() <= MAX_ARCHIVE_ENTRIES,
        "ZIP contains too many entries"
    );
    for index in 0..archive.len() {
        ensure!(
            !is_cancelled(),
            "runtime installation cancelled during extraction"
        );
        let mut entry = archive.by_index(index).context("invalid ZIP entry")?;
        let is_symlink = entry.is_symlink();
        let is_directory = entry.is_dir();
        let raw_path = entry
            .name()
            .map(|name| name.into_owned())
            .context("ZIP entry name is invalid")?;
        if is_symlink {
            ensure!(
                entry.size() <= MAX_PATH_BYTES as u64,
                "ZIP symlink target exceeds path size limit"
            );
            let mut target_bytes = Vec::with_capacity(entry.size() as usize);
            (&mut entry)
                .take(MAX_PATH_BYTES as u64 + 1)
                .read_to_end(&mut target_bytes)?;
            ensure!(
                target_bytes.len() as u64 == entry.size(),
                "truncated ZIP symbolic link target"
            );
            let link_target =
                String::from_utf8(target_bytes).context("ZIP symlink target is non-UTF8")?;
            let relative = validate_archive_path(&raw_path, false)?;
            state.register(&relative, false)?;
            state.links.push(PendingLink {
                path: relative,
                target: link_target,
            });
            continue;
        }
        let relative = validate_archive_path(&raw_path, is_directory)?;
        state.register(&relative, is_directory)?;
        let target = destination.join(&relative);
        if is_directory {
            create_archive_directory(destination, &relative)?;
            continue;
        }
        let size = entry.size();
        state.reserve_file(size)?;
        create_archive_parent_directories(destination, &relative)?;
        let mut output = create_new_file(&target)?;
        let copied = copy_cancellable(&mut entry, &mut output, is_cancelled)?;
        ensure!(copied == size, "truncated runtime archive member");
        set_archive_file_permissions(&target, entry.unix_mode().unwrap_or(0o644))?;
    }
    Ok(())
}

fn materialize_internal_links(
    destination: &Path,
    state: &mut ExtractionState,
    is_cancelled: &impl Fn() -> bool,
) -> Result<()> {
    if state.links.is_empty() {
        return Ok(());
    }
    let mut link_indexes = BTreeMap::new();
    for (index, link) in state.links.iter().enumerate() {
        let key = link
            .path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("runtime link path is non-UTF8"))?
            .to_ascii_lowercase();
        ensure!(
            link_indexes.insert(key, index).is_none(),
            "runtime archive contains duplicate symbolic links"
        );
    }

    let mut targets = Vec::with_capacity(state.links.len());
    for index in 0..state.links.len() {
        ensure!(
            !is_cancelled(),
            "runtime installation cancelled during link validation"
        );
        let mut visiting = HashSet::new();
        targets.push(resolve_link_target_file(
            index,
            &state.links,
            &link_indexes,
            &state.nodes,
            destination,
            &mut visiting,
            0,
        )?);
    }

    let pending_files = state
        .links
        .iter()
        .map(|link| link.path.clone())
        .zip(targets)
        .collect::<Vec<_>>();
    for (link_path, source) in pending_files {
        ensure!(
            !is_cancelled(),
            "runtime installation cancelled while materializing links"
        );
        ensure_regular_file_no_follow(&source)
            .context("runtime symlink target is not a regular file")?;
        let metadata = fs::symlink_metadata(&source)?;
        state.reserve_file(metadata.len())?;
        create_archive_parent_directories(destination, &link_path)?;
        let target = destination.join(&link_path);
        let mut input = open_read_nofollow(&source)?;
        let mut output = create_new_file(&target)?;
        let copied = copy_cancellable(&mut input, &mut output, is_cancelled)?;
        ensure!(
            copied == metadata.len(),
            "runtime symlink target changed during materialization"
        );
        set_archive_file_permissions(&target, file_mode(&metadata))?;
    }
    Ok(())
}

fn resolve_link_target_file(
    index: usize,
    links: &[PendingLink],
    link_indexes: &BTreeMap<String, usize>,
    nodes: &BTreeMap<String, (String, bool)>,
    destination: &Path,
    visiting: &mut HashSet<String>,
    depth: usize,
) -> Result<PathBuf> {
    ensure!(
        depth < MAX_LINK_CHAIN_DEPTH,
        "runtime symbolic link chain is too deep"
    );
    let link = &links[index];
    let link_key = link
        .path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("runtime link path is non-UTF8"))?
        .to_ascii_lowercase();
    ensure!(
        visiting.insert(link_key.clone()),
        "runtime symbolic links contain a cycle"
    );

    let target = normalize_link_target(&link.path, &link.target)?;
    let target_key = target
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("runtime symlink target is non-UTF8"))?
        .to_ascii_lowercase();
    let resolved = if let Some(target_index) = link_indexes.get(&target_key) {
        resolve_link_target_file(
            *target_index,
            links,
            link_indexes,
            nodes,
            destination,
            visiting,
            depth + 1,
        )?
    } else {
        let (registered_path, is_directory) = nodes
            .get(&target_key)
            .ok_or_else(|| anyhow::anyhow!("runtime symbolic link target is dangling"))?;
        ensure!(
            !is_directory,
            "runtime symbolic links to directories are unsupported"
        );
        let target_path = destination.join(registered_path);
        ensure_regular_file_no_follow(&target_path)
            .context("runtime symbolic link target is not a regular file")?;
        target_path
    };
    visiting.remove(&link_key);
    Ok(resolved)
}

fn normalize_link_target(link_path: &Path, target: &str) -> Result<PathBuf> {
    ensure!(
        !target.is_empty()
            && target.len() <= MAX_PATH_BYTES
            && !target.starts_with('/')
            && !target.starts_with('\\')
            && !target.contains('\\')
            && !target.contains(':')
            && !target.chars().any(char::is_control),
        "runtime symbolic link target is absolute or unsafe"
    );
    let mut segments = link_path
        .parent()
        .and_then(Path::to_str)
        .filter(|parent| !parent.is_empty())
        .map(|parent| parent.split('/').map(str::to_owned).collect::<Vec<_>>())
        .unwrap_or_default();
    for segment in target.split('/') {
        match segment {
            "" => bail!("runtime symbolic link target contains an empty path segment"),
            "." => {}
            ".." => {
                ensure!(
                    segments.pop().is_some(),
                    "runtime symbolic link target escapes the runtime directory"
                );
            }
            _ => {
                validate_archive_path(segment, false)?;
                segments.push(segment.to_owned());
            }
        }
    }
    ensure!(
        !segments.is_empty(),
        "runtime symbolic link targets a directory root"
    );
    ensure!(
        segments.len() <= MAX_PATH_DEPTH,
        "runtime symbolic link target is too deep"
    );
    validate_archive_path(&segments.join("/"), false)
}

fn file_mode(metadata: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0o644
    }
}

impl ExtractionState {
    fn count_entry(&mut self) -> Result<()> {
        self.entry_count = self
            .entry_count
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("runtime archive entry count overflow"))?;
        ensure!(
            self.entry_count <= MAX_ARCHIVE_ENTRIES,
            "runtime archive contains too many entries"
        );
        Ok(())
    }

    fn register(&mut self, relative: &Path, is_directory: bool) -> Result<()> {
        self.count_entry()?;
        let path = relative
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("runtime archive contains a non-UTF8 path"))?;
        let segments = path.split('/').collect::<Vec<_>>();
        let mut prefix = String::new();
        for (index, segment) in segments.iter().enumerate() {
            if index > 0 {
                prefix.push('/');
            }
            prefix.push_str(segment);
            let is_current_directory = index < segments.len() - 1 || is_directory;
            let folded = prefix.to_ascii_lowercase();
            if let Some((existing_path, existing_is_directory)) = self.nodes.get(&folded) {
                ensure!(
                    existing_path == &prefix && *existing_is_directory && is_current_directory,
                    "runtime archive contains duplicate or case-colliding paths"
                );
            } else {
                ensure!(
                    !self
                        .nodes
                        .keys()
                        .any(|existing| existing.starts_with(&(folded.clone() + "/"))),
                    "runtime archive contains a file-versus-directory path collision"
                );
                self.nodes
                    .insert(folded, (prefix.clone(), is_current_directory));
            }
        }
        Ok(())
    }

    fn reserve_file(&mut self, size: u64) -> Result<()> {
        self.expanded_bytes = self
            .expanded_bytes
            .checked_add(size)
            .ok_or_else(|| anyhow::anyhow!("runtime extraction size overflow"))?;
        ensure!(
            self.expanded_bytes <= MAX_EXPANDED_BYTES,
            "runtime archive expands beyond the configured size limit"
        );
        Ok(())
    }
}

fn copy_cancellable(
    reader: &mut impl Read,
    writer: &mut impl Write,
    is_cancelled: &impl Fn() -> bool,
) -> Result<u64> {
    let mut copied = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        ensure!(
            !is_cancelled(),
            "runtime installation cancelled during extraction"
        );
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(copied);
        }
        writer.write_all(&buffer[..read])?;
        copied = copied
            .checked_add(read as u64)
            .ok_or_else(|| anyhow::anyhow!("runtime extraction size overflow"))?;
    }
}

fn validate_archive_path(path: &str, is_directory: bool) -> Result<PathBuf> {
    ensure!(
        !path.is_empty()
            && path.len() <= MAX_PATH_BYTES
            && !path.starts_with('/')
            && !path.starts_with('\\')
            && !path.contains('\\')
            && !path.contains(':')
            && !path.chars().any(char::is_control),
        "runtime archive path is unsafe"
    );
    let without_directory_suffix = if is_directory {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    ensure!(
        !without_directory_suffix.is_empty(),
        "runtime archive path is empty"
    );
    let segments = without_directory_suffix.split('/').collect::<Vec<_>>();
    ensure!(
        segments.len() <= MAX_PATH_DEPTH,
        "runtime archive path is too deep"
    );
    for segment in &segments {
        ensure!(
            !segment.is_empty()
                && *segment != "."
                && *segment != ".."
                && segment.len() <= 128
                && segment.is_ascii()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-+ ()".contains(&byte))
                && !segment.ends_with('.')
                && !segment.ends_with(' ')
                && !is_windows_reserved_name(segment),
            "runtime archive path contains an unsafe segment"
        );
    }
    let path = PathBuf::from(without_directory_suffix);
    ensure!(
        path.components()
            .all(|component| matches!(component, Component::Normal(_))),
        "runtime archive path is not relative"
    );
    Ok(path)
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let basename = segment
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(basename.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (basename.len() == 4
            && (basename.starts_with("COM") || basename.starts_with("LPT"))
            && basename.as_bytes()[3].is_ascii_digit()
            && basename.as_bytes()[3] != b'0')
}

fn create_archive_parent_directories(destination: &Path, relative: &Path) -> Result<()> {
    if let Some(parent) = relative.parent() {
        create_archive_directory(destination, parent)?;
    }
    Ok(())
}

fn create_archive_directory(destination: &Path, relative: &Path) -> Result<()> {
    let mut current = destination.to_path_buf();
    for component in relative.components() {
        let Component::Normal(segment) = component else {
            bail!("runtime archive directory path is unsafe");
        };
        current.push(segment);
        create_private_dir(&current)?;
    }
    Ok(())
}

fn create_new_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("failed to create file {}", path.display()))
}

fn open_read_nofollow(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options
        .open(path)
        .with_context(|| format!("failed to open file {}", path.display()))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = create_new_file(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn set_private_dir_permissions(path: &Path) -> Result<()> {
    #[cfg(not(unix))]
    let _ = path;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn set_archive_file_permissions(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o755))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

fn remove_dir_if_empty(path: &Path) -> Result<()> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("failed to remove {}", path.display())),
    }
}

fn is_safe_archive_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.is_ascii()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn is_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value.is_ascii()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !value.starts_with('.')
}

fn is_safe_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value.is_ascii()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !value.starts_with('.')
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, io::Cursor};

    use flate2::{Compression, write::GzEncoder};
    use tar::{Builder, EntryType, Header};
    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::*;

    #[test]
    fn python_bootstrap_pins_supported_hosts_without_an_interpreter() {
        for (os, arch, expected_size, entrypoint) in [
            (
                RuntimeOperatingSystem::Macos,
                RuntimeArchitecture::Aarch64,
                27_111_938,
                "python/bin/python3.11",
            ),
            (
                RuntimeOperatingSystem::Macos,
                RuntimeArchitecture::X86_64,
                27_011_510,
                "python/bin/python3.11",
            ),
            (
                RuntimeOperatingSystem::Linux,
                RuntimeArchitecture::Aarch64,
                49_469_868,
                "python/bin/python3.11",
            ),
            (
                RuntimeOperatingSystem::Linux,
                RuntimeArchitecture::X86_64,
                49_244_720,
                "python/bin/python3.11",
            ),
            (
                RuntimeOperatingSystem::Windows,
                RuntimeArchitecture::X86_64,
                49_079_288,
                "python/python.exe",
            ),
        ] {
            let plan = RuntimeInstallPlan::python_bootstrap(os, arch).expect("pinned bootstrap");
            assert_eq!(plan.platform(), (os, arch));
            assert_eq!(plan.version(), "3.11.18-20261110");
            assert_eq!(plan.required_executable(), Some(Path::new(entrypoint)));
            let pins = plan.archives().collect::<Vec<_>>();
            assert_eq!(pins.len(), 1);
            assert_eq!(pins[0].size_bytes, expected_size);
            assert!(pins[0].url.starts_with(
                "https://github.com/astral-sh/python-build-standalone/releases/download/20261110/"
            ));
            assert!(pins[0].url.contains("3.11.18%2B20261110"));
        }
        assert!(
            RuntimeInstallPlan::python_bootstrap(
                RuntimeOperatingSystem::Windows,
                RuntimeArchitecture::Aarch64
            )
            .is_err()
        );
    }

    #[test]
    fn bootstrap_missing_interpreter_is_never_published() {
        let bytes = tar_fixture(&[("python/README", b"synthetic incomplete archive")]);
        let mut plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        plan.required_executable = Some(PathBuf::from("python/bin/python3.11"));
        let directory = tempfile::tempdir().unwrap();
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        let data = directory.path().join("data");
        fs::create_dir(&data).unwrap();
        let error = install_runtime(&plan, &[archive], &data, || false).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("required executable entry point")
        );
        assert!(!data.join("runtimes").exists());
    }

    #[cfg(unix)]
    #[test]
    fn bootstrap_requires_interpreter_execute_permission_for_its_owner() {
        for mode in [0o644, 0o010] {
            let encoder = GzEncoder::new(Vec::new(), Compression::fast());
            let mut tar = Builder::new(encoder);
            let mut header = Header::new_gnu();
            let content = b"synthetic non-executable interpreter";
            header.set_size(content.len() as u64);
            header.set_mode(mode);
            header.set_cksum();
            tar.append_data(&mut header, "python/bin/python3.11", content.as_slice())
                .unwrap();
            let bytes = tar.into_inner().unwrap().finish().unwrap();
            let mut plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
            plan.required_executable = Some(PathBuf::from("python/bin/python3.11"));
            let directory = tempfile::tempdir().unwrap();
            let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
            let error = install_runtime(&plan, &[archive], directory.path(), || false).unwrap_err();
            assert!(error.to_string().contains("lacks executable permissions"));
            assert!(!directory.path().join("runtimes").exists());
        }
    }

    #[test]
    fn bootstrap_materializes_verified_interpreter_and_uninstalls_without_residue() {
        let bytes = tar_fixture(&[(
            "python/bin/python3.11",
            b"synthetic interpreter; never execute",
        )]);
        let mut plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        plan.required_executable = Some(PathBuf::from("python/bin/python3.11"));
        let directory = tempfile::tempdir().unwrap();
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        let data = directory.path().join("data");
        fs::create_dir(&data).unwrap();
        let installed = install_runtime(&plan, &[archive], &data, || false).unwrap();
        assert_eq!(
            fs::read(installed.path.join(plan.required_executable().unwrap())).unwrap(),
            b"synthetic interpreter; never execute"
        );
        uninstall_runtime(&data, &installed.id, &installed.version).unwrap();
        assert!(!data.join("runtimes").exists());
    }

    #[test]
    fn install_removes_staging_left_by_a_killed_install() {
        let bytes = tar_fixture(&[("bin/server", b"synthetic")]);
        let plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        let directory = tempfile::tempdir().unwrap();
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        let data = directory.path().join("data");
        let root = data.join("runtimes");
        let abandoned = root.join(format!(".staging-{}", Uuid::new_v4()));
        let unrelated = root.join(".staging-notes");
        fs::create_dir_all(abandoned.join("payload")).unwrap();
        fs::write(abandoned.join("payload/server"), b"half extracted").unwrap();
        fs::create_dir(&unrelated).unwrap();

        let installed = install_runtime(&plan, &[archive], &data, || false).unwrap();
        assert!(installed.path.exists());
        assert!(!abandoned.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn native_plans_require_the_publisher_server_entrypoint() {
        let registry = RuntimeRegistry::bundled().unwrap();
        let mut checked = 0;
        for package in registry
            .packages
            .iter()
            .filter(|package| package.installable)
        {
            let host = RuntimeHostProfile {
                os: package.platform.os,
                architecture: package.platform.architecture,
                verified_backend_abi: Some(package.backend_abi.clone()),
                driver_major: Some(999),
            };
            let plan = registry.resolve(&host, package.backend).unwrap();
            let expected = if package.platform.os == RuntimeOperatingSystem::Windows {
                PathBuf::from("llama-server.exe")
            } else {
                PathBuf::from(format!("llama-{}/llama-server", package.version))
            };
            assert_eq!(
                plan.required_executable(),
                Some(expected.as_path()),
                "{}",
                package.id
            );
            checked += 1;
        }
        assert!(checked > 0);
    }

    #[test]
    fn native_install_refuses_an_archive_without_its_server_entrypoint() {
        let registry = RuntimeRegistry::bundled().unwrap();
        let host = RuntimeHostProfile {
            os: RuntimeOperatingSystem::Linux,
            architecture: RuntimeArchitecture::X86_64,
            verified_backend_abi: None,
            driver_major: None,
        };
        let mut plan = registry.resolve(&host, RuntimeBackend::Cpu).unwrap();
        let bytes = tar_fixture(&[("unrelated-file", b"synthetic payload")]);
        plan.package.archives = synthetic_plan(ArchiveFormat::TarGz, &bytes)
            .package
            .archives;
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        assert!(install_runtime(&plan, &[archive], &data, || false).is_err());
        assert!(!data.join("runtimes").exists());
    }

    #[test]
    fn native_runtime_use_lease_prevents_mutation_and_releases_on_drop() {
        let bytes = tar_fixture(&[("bin/llama-server", b"synthetic runtime; never execute")]);
        let plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        assert!(RuntimeUseLease::open(&plan, &data).unwrap().is_none());
        assert!(!data.join(".cortana-native-runtime.lock").exists());
        let missing = data.join("missing");
        assert!(RuntimeUseLease::open(&plan, &missing).unwrap().is_none());
        assert!(!missing.exists());
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        let installed =
            install_runtime(&plan, std::slice::from_ref(&archive), &data, || false).unwrap();
        let inspection = RuntimeInspectionPlan(plan.clone());
        let status = inspection.inspect(&data).unwrap().unwrap();
        assert_eq!(status.directory, installed.path);
        let writer = runtime_mutation_lock(&data).unwrap();
        assert!(RuntimeUseLease::open(&plan, &data).is_err());
        drop(writer);
        let lease = RuntimeUseLease::open(&plan, &data).unwrap().unwrap();
        assert_eq!(lease.runtime(), &installed);
        let second = RuntimeUseLease::open(&plan, &data).unwrap().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                data.join(".cortana-native-runtime.lock"),
                fs::Permissions::from_mode(0o640),
            )
            .unwrap();
        }
        assert!(uninstall_runtime(&data, &installed.id, &installed.version).is_err());
        assert!(inspection.remove(&data, &status.receipt_digest).is_err());
        assert!(installed.path.exists());
        assert!(install_runtime(&plan, std::slice::from_ref(&archive), &data, || false).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(data.join(".cortana-native-runtime.lock"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o640,
                "busy mutations must not change lock permissions"
            );
        }
        drop(lease);
        assert!(uninstall_runtime(&data, &installed.id, &installed.version).is_err());
        drop(second);
        assert!(inspection.remove(&data, &"a".repeat(64)).is_err());
        assert!(installed.path.exists());
        inspection.remove(&data, &status.receipt_digest).unwrap();
        assert!(!installed.path.exists());
        assert!(RuntimeUseLease::open(&plan, &data).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn runtime_locks_refuse_symlinks_and_hardlinks_without_modifying_the_target() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        let target = data.join("outside-lock");
        let lock = data.join(".cortana-native-runtime.lock");
        fs::write(&target, b"synthetic marker").unwrap();
        symlink(&target, &lock).unwrap();
        assert!(runtime_mutation_lock(&data).is_err());
        assert!(open_runtime_lock(&data, false).is_err());
        fs::remove_file(&lock).unwrap();
        fs::hard_link(&target, &lock).unwrap();
        assert!(runtime_mutation_lock(&data).is_err());
        assert!(open_runtime_lock(&data, false).is_err());
        assert_eq!(fs::read(target).unwrap(), b"synthetic marker");
    }

    #[cfg(windows)]
    #[test]
    fn windows_runtime_lock_ownership_rejects_hardlinks() {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        let target = data.join("outside-lock");
        fs::write(&target, b"synthetic marker").unwrap();
        fs::hard_link(&target, data.join(".cortana-native-runtime.lock")).unwrap();
        assert!(runtime_mutation_lock(&data).is_err());
        assert!(open_runtime_lock(&data, false).is_err());
        assert_eq!(fs::read(target).unwrap(), b"synthetic marker");
    }

    #[test]
    fn older_runtime_receipts_require_explicit_reinstallation_before_leasing() {
        let bytes = tar_fixture(&[("bin/llama-server", b"synthetic runtime")]);
        let plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        let installed =
            install_runtime(&plan, std::slice::from_ref(&archive), &data, || false).unwrap();
        let lock = data.join(".cortana-native-runtime.lock");
        fs::remove_file(&lock).unwrap();
        assert!(find_installed_runtime(&plan, &data).unwrap().is_some());
        assert!(RuntimeUseLease::open(&plan, &data).is_err());
        assert!(
            !lock.exists(),
            "read-only use checks never adopt old installations"
        );
        uninstall_runtime(&data, &installed.id, &installed.version).unwrap();
        install_runtime(&plan, &[archive], &data, || false).unwrap();
        assert!(RuntimeUseLease::open(&plan, &data).unwrap().is_some());
    }

    #[test]
    fn installed_runtime_lookup_is_read_only_and_checks_receipt_pins() {
        let bytes = tar_fixture(&[("python/bin/python3.11", b"synthetic interpreter")]);
        let mut plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        plan.required_executable = Some(PathBuf::from("python/bin/python3.11"));
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        assert!(find_installed_runtime(&plan, &data).unwrap().is_none());
        assert!(!directory.path().join("runtimes").exists());
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        let installed = install_runtime(&plan, &[archive], &data, || false).unwrap();
        assert_eq!(
            find_installed_runtime(&plan, &data).unwrap(),
            Some(installed.clone())
        );
        let receipt_path = installed.path.join(RECEIPT_FILE);
        let mut receipt: InstallReceipt =
            serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        receipt.archives[0].sha256 = "0".repeat(64);
        fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert!(find_installed_runtime(&plan, &data).is_err());
        assert!(installed.path.exists());
    }

    #[test]
    fn installed_runtime_lookup_rejects_missing_interpreter() {
        let bytes = tar_fixture(&[("python/bin/python3.11", b"synthetic interpreter")]);
        let mut plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        plan.required_executable = Some(PathBuf::from("python/bin/python3.11"));
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        let installed = install_runtime(&plan, &[archive], &data, || false).unwrap();
        fs::remove_file(installed.path.join(plan.required_executable().unwrap())).unwrap();
        assert!(find_installed_runtime(&plan, &data).is_err());
        assert!(installed.path.join(RECEIPT_FILE).exists());
    }

    #[cfg(unix)]
    #[test]
    fn installed_runtime_lookup_rejects_a_symlink_above_the_data_directory() {
        use std::os::unix::fs::symlink;
        let bytes = tar_fixture(&[("fixture", b"synthetic runtime")]);
        let plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let actual = root.join("actual");
        let data = actual.join("data");
        fs::create_dir_all(&data).unwrap();
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        install_runtime(&plan, &[archive], &data, || false).unwrap();
        let alias = root.join("alias");
        symlink(&actual, &alias).unwrap();
        assert!(find_installed_runtime(&plan, &alias.join("data")).is_err());
        assert!(find_installed_runtime(&plan, &data).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn installed_runtime_lookup_rejects_links_and_lost_execute_permission() {
        use std::os::unix::{fs::PermissionsExt, fs::symlink};
        let bytes = tar_fixture(&[("python/bin/python3.11", b"synthetic interpreter")]);
        let mut plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        plan.required_executable = Some(PathBuf::from("python/bin/python3.11"));
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        let archive = write_archive(directory.path(), "fixture.tar.gz", &bytes);
        let installed = install_runtime(&plan, &[archive], &data, || false).unwrap();
        let receipt = installed.path.join(RECEIPT_FILE);
        let saved_receipt = directory.path().join("saved-receipt");
        fs::rename(&receipt, &saved_receipt).unwrap();
        symlink(&saved_receipt, &receipt).unwrap();
        assert!(find_installed_runtime(&plan, &data).is_err());
        fs::remove_file(&receipt).unwrap();
        fs::rename(&saved_receipt, &receipt).unwrap();
        let python = installed.path.join("python");
        let saved_python = directory.path().join("saved-python");
        fs::rename(&python, &saved_python).unwrap();
        symlink(&saved_python, &python).unwrap();
        assert!(find_installed_runtime(&plan, &data).is_err());
        fs::remove_file(&python).unwrap();
        fs::rename(&saved_python, &python).unwrap();
        fs::set_permissions(
            installed.path.join(plan.required_executable().unwrap()),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert!(find_installed_runtime(&plan, &data).is_err());
        assert!(receipt.exists());
    }

    fn synthetic_plan(format: ArchiveFormat, bytes: &[u8]) -> RuntimeInstallPlan {
        RuntimeInstallPlan {
            required_executable: None,
            package: RuntimePackage {
                id: "synthetic-runtime".into(),
                version: "1.0.0".into(),
                release_channel: "test".into(),
                publisher: "test-fixture".into(),
                platform: RuntimePlatform {
                    os: RuntimeOperatingSystem::Linux,
                    architecture: RuntimeArchitecture::X86_64,
                },
                backend: RuntimeBackend::Cpu,
                backend_abi: "cpu".into(),
                minimum_driver_major: None,
                installable: true,
                unsupported_reason: None,
                archives: vec![RuntimeArchive {
                    name: match format {
                        ArchiveFormat::TarGz => "fixture.tar.gz",
                        ArchiveFormat::Zip => "fixture.zip",
                    }
                    .into(),
                    url: "https://example.invalid/fixture".into(),
                    size_bytes: bytes.len() as u64,
                    sha256: hex_lower(&Sha256::digest(bytes)),
                    format,
                    role: ArchiveRole::Runtime,
                }],
            },
        }
    }

    #[test]
    fn fresh_native_receipts_distinguish_reinstalls_with_the_same_timestamp() {
        let plan = RuntimeRegistry::bundled()
            .unwrap()
            .lookup(
                RuntimeOperatingSystem::Linux,
                RuntimeArchitecture::X86_64,
                RuntimeBackend::Cpu,
            )
            .unwrap();
        let first = InstallReceipt::for_install(&plan, 1234);
        let second = InstallReceipt::for_install(&plan, 1234);
        assert!(first.installation_id.is_some());
        assert_ne!(first.installation_id, second.installation_id);
        let mut legacy = serde_json::to_value(&first).unwrap();
        legacy.as_object_mut().unwrap().remove("installation_id");
        let decoded: InstallReceipt = serde_json::from_value(legacy).unwrap();
        assert_eq!(decoded.installation_id, None);
        assert_eq!(decoded.archives, first.archives);
    }

    fn write_archive(directory: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = directory.join(name);
        fs::write(&path, bytes).expect("write archive fixture");
        path
    }

    fn tar_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut archive = Builder::new(encoder);
        for (path, content) in entries {
            let mut header = Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            archive
                .append_data(&mut header, path, *content)
                .expect("append tar fixture file");
        }
        archive
            .into_inner()
            .expect("finish tar archive")
            .finish()
            .expect("finish gzip stream")
    }

    fn tar_symlink_fixture(path: &str, target: &str) -> Vec<u8> {
        tar_symlink_set_fixture(&[(path, target)])
    }

    fn tar_symlink_set_fixture(links: &[(&str, &str)]) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut archive = Builder::new(encoder);
        for (path, target) in links {
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_cksum();
            archive
                .append_link(&mut header, path, target)
                .expect("append tar symlink fixture");
        }
        archive
            .into_inner()
            .expect("finish tar archive")
            .finish()
            .expect("finish gzip stream")
    }

    fn tar_relative_link_chain_fixture() -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut archive = Builder::new(encoder);
        for (path, target) in [
            ("llama-b12374/libllama.dylib", "libllama.1.dylib"),
            ("llama-b12374/libllama.1.dylib", "libllama.1.0.0.dylib"),
        ] {
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_cksum();
            archive
                .append_link(&mut header, path, target)
                .expect("append tar symlink fixture");
        }
        let bytes = b"synthetic dylib payload";
        let mut header = Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(
                &mut header,
                "llama-b12374/libllama.1.0.0.dylib",
                bytes.as_slice(),
            )
            .expect("append tar link target");
        archive
            .into_inner()
            .expect("finish tar archive")
            .finish()
            .expect("finish gzip stream")
    }

    fn tar_traversal_fixture() -> Vec<u8> {
        let safe_tar = tar_fixture(&[("escape", b"escape")]);
        let mut raw_tar = Vec::new();
        GzDecoder::new(Cursor::new(safe_tar))
            .read_to_end(&mut raw_tar)
            .expect("decompress tar fixture");
        raw_tar[..100].fill(0);
        raw_tar[..9].copy_from_slice(b"../escape");
        raw_tar[148..156].fill(b' ');
        let checksum = raw_tar[..512]
            .iter()
            .map(|byte| u64::from(*byte))
            .sum::<u64>();
        let checksum_field = format!("{checksum:06o}\0 ");
        raw_tar[148..156].copy_from_slice(checksum_field.as_bytes());
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder
            .write_all(&raw_tar)
            .expect("compress traversal fixture");
        encoder.finish().expect("finish traversal gzip")
    }

    fn zip_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut archive = ZipWriter::new(cursor);
        for (path, content) in entries {
            archive
                .start_file(
                    *path,
                    SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated)
                        .unix_permissions(0o755),
                )
                .expect("start ZIP fixture member");
            archive
                .write_all(content)
                .expect("write ZIP fixture member");
        }
        archive.finish().expect("finish ZIP fixture").into_inner()
    }

    fn install_temp_archive(
        plan: RuntimeInstallPlan,
        archive: &[u8],
    ) -> (tempfile::TempDir, InstalledRuntime) {
        let directory = tempfile::tempdir().expect("temp directory");
        let path = write_archive(directory.path(), "runtime.archive", archive);
        let installed = install_runtime(&plan, &[path], directory.path(), || false)
            .expect("install synthetic runtime");
        (directory, installed)
    }

    #[test]
    fn apple_silicon_cpu_plan_needs_no_accelerator_abi() {
        let registry = RuntimeRegistry::bundled().unwrap();
        let plan = registry
            .resolve(
                &RuntimeHostProfile {
                    os: RuntimeOperatingSystem::Macos,
                    architecture: RuntimeArchitecture::Aarch64,
                    verified_backend_abi: None,
                    driver_major: None,
                },
                RuntimeBackend::Cpu,
            )
            .expect("Apple Silicon has a pinned CPU fallback");
        assert_eq!(plan.id(), "llama.cpp-macos-aarch64-cpu");
        assert_eq!(plan.backend(), RuntimeBackend::Cpu);
        let archives = plan.archives().collect::<Vec<_>>();
        assert_eq!(archives.len(), 1);
        assert_eq!(archives[0].size_bytes, 16_914_602);
        assert_eq!(
            archives[0].sha256,
            "952eeaf63ff612eec37a00f9bf2775a2de40c4f21724632c314fac12985781e8"
        );
    }

    #[test]
    fn intel_macos_and_arm_linux_resolve_their_own_cpu_archives_only() {
        let registry = RuntimeRegistry::bundled().unwrap();
        for (os, architecture, id, size_bytes) in [
            (
                RuntimeOperatingSystem::Macos,
                RuntimeArchitecture::X86_64,
                "llama.cpp-macos-x86_64-cpu",
                12_664_849,
            ),
            (
                RuntimeOperatingSystem::Linux,
                RuntimeArchitecture::Aarch64,
                "llama.cpp-linux-aarch64-cpu",
                18_963_646,
            ),
        ] {
            let host = RuntimeHostProfile {
                os,
                architecture,
                verified_backend_abi: None,
                driver_major: None,
            };
            let plan = registry.resolve(&host, RuntimeBackend::Cpu).unwrap();
            assert_eq!(plan.id(), id);
            assert_eq!(plan.archives().next().unwrap().size_bytes, size_bytes);
            assert!(registry.resolve(&host, RuntimeBackend::Metal).is_err());
        }
    }

    #[test]
    fn bundled_registry_resolves_only_host_compatible_pinned_packages() {
        let registry = RuntimeRegistry::bundled().expect("validate bundled registry");
        assert_eq!(registry.packages.len(), 14);
        assert_eq!(
            registry
                .packages
                .iter()
                .map(|package| package.archives.len())
                .sum::<usize>(),
            16
        );
        let cpu = registry
            .resolve(
                &RuntimeHostProfile {
                    os: RuntimeOperatingSystem::Linux,
                    architecture: RuntimeArchitecture::X86_64,
                    verified_backend_abi: None,
                    driver_major: None,
                },
                RuntimeBackend::Cpu,
            )
            .expect("CPU plan is available without accelerator claims");
        assert_eq!(cpu.id(), "llama.cpp-linux-x86_64-cpu");

        let mac_metal = registry
            .resolve(
                &RuntimeHostProfile {
                    os: RuntimeOperatingSystem::Macos,
                    architecture: RuntimeArchitecture::Aarch64,
                    verified_backend_abi: Some("metal".into()),
                    driver_major: None,
                },
                RuntimeBackend::Metal,
            )
            .expect("Apple Silicon Metal bundle is pinned");
        let metal_archive = mac_metal.archives().next().unwrap();
        assert_eq!(metal_archive.size_bytes, 16_914_602);
        assert_eq!(
            metal_archive.sha256,
            "952eeaf63ff612eec37a00f9bf2775a2de40c4f21724632c314fac12985781e8"
        );
        assert!(
            metal_archive
                .url
                .ends_with("llama-b12374-bin-macos-arm64.tar.gz")
        );

        let unknown_cuda = RuntimeHostProfile {
            os: RuntimeOperatingSystem::Linux,
            architecture: RuntimeArchitecture::X86_64,
            verified_backend_abi: None,
            driver_major: Some(620),
        };
        assert!(
            registry
                .resolve(&unknown_cuda, RuntimeBackend::Cuda)
                .is_err()
        );

        let old_cuda = RuntimeHostProfile {
            verified_backend_abi: Some("cuda-13.5".into()),
            driver_major: Some(619),
            ..unknown_cuda
        };
        assert!(registry.resolve(&old_cuda, RuntimeBackend::Cuda).is_err());

        let compatible_cuda = RuntimeHostProfile {
            driver_major: Some(620),
            ..old_cuda
        };
        let cuda = registry
            .resolve(&compatible_cuda, RuntimeBackend::Cuda)
            .expect("CUDA 13.5 R620 driver requirement is met");
        assert_eq!(cuda.archive_count(), 2);
        let cuda_archives: Vec<_> = cuda.archives().collect();
        assert_eq!(cuda_archives[0].size_bytes, 201_728_855);
        assert_eq!(cuda_archives[1].size_bytes, 444_078_980);
        assert!(cuda_archives[1].name.starts_with("cudart-"));

        let unsupported_rocm_windows = RuntimeHostProfile {
            os: RuntimeOperatingSystem::Windows,
            architecture: RuntimeArchitecture::X86_64,
            verified_backend_abi: Some("rocm-10.0".into()),
            driver_major: None,
        };
        assert!(
            registry
                .resolve(&unsupported_rocm_windows, RuntimeBackend::Rocm)
                .expect_err("Windows ROCm is explicitly unsupported")
                .to_string()
                .contains("official ROCm support matrix")
        );
    }

    fn probed(
        raw: &str,
        change: impl FnOnce(&mut serde_json::Value),
    ) -> crate::hardware::HardwareReport {
        let mut evidence: serde_json::Value = serde_json::from_str(raw).unwrap();
        change(&mut evidence);
        let backends = |names: &[(&str, Option<&str>)]| {
            names
                .iter()
                .map(|(name, version)| {
                    serde_json::json!({"name": name, "availability": "available", "version": version})
                })
                .collect::<Vec<_>>()
        };
        let os = evidence["os"].as_str().unwrap().to_owned();
        let available: Vec<(&str, Option<&str>)> = match evidence["backend"].as_str().unwrap() {
            "metal" => vec![("cpu", None), ("metal", None), ("mlx", None)],
            "vulkan" => vec![("cpu", None), ("vulkan", None)],
            "rocm" => vec![("cpu", None), ("rocm", evidence["rocm_version"].as_str())],
            "openvino" => vec![("cpu", None), ("openvino", None)],
            _ => vec![("cpu", None)],
        };
        serde_json::from_value(serde_json::json!({
            "contract_version": crate::hardware::HARDWARE_CONTRACT_VERSION,
            "os": os,
            "arch": evidence["arch"],
            "cpu": {"model": null, "logical_cores": 8},
            "memory": {"total_bytes": null, "available_bytes": null},
            "disk_available_bytes": null,
            "gpus": if evidence["gpus"].is_null() { serde_json::json!([]) } else { evidence["gpus"].clone() },
            "backends": backends(&available),
            "warnings": [],
        }))
        .unwrap()
    }

    #[test]
    fn each_accelerator_backend_has_a_probe_verified_install_plan() {
        let registry = RuntimeRegistry::bundled().unwrap();
        let gpu = |vendor: &str, unified: bool| {
            serde_json::json!([{"vendor": vendor, "model": "Synthetic GPU",
                "total_memory_bytes": null, "available_memory_bytes": null,
                "unified_memory": unified}])
        };
        let cases = [
            (
                "linux",
                RuntimeBackend::Vulkan,
                "vulkan",
                gpu("amd", false),
                None,
                "llama.cpp-linux-x86_64-vulkan",
                "llama-b12374-bin-ubuntu-vulkan-x64.tar.gz",
            ),
            (
                "windows",
                RuntimeBackend::Vulkan,
                "vulkan",
                gpu("nvidia", false),
                None,
                "llama.cpp-windows-x86_64-vulkan",
                "llama-b12374-bin-win-vulkan-x64.zip",
            ),
            (
                "linux",
                RuntimeBackend::Rocm,
                "rocm",
                gpu("amd", false),
                Some("10.0.1-70"),
                "llama.cpp-linux-x86_64-rocm",
                "llama-b12374-bin-ubuntu-rocm-10.0-x64.tar.gz",
            ),
            (
                "linux",
                RuntimeBackend::Openvino,
                "openvino",
                gpu("intel", false),
                None,
                "llama.cpp-linux-x86_64-openvino",
                "llama-b12374-bin-ubuntu-openvino-2026.4.1-x64.tar.gz",
            ),
            (
                "windows",
                RuntimeBackend::Openvino,
                "openvino",
                gpu("intel", false),
                None,
                "llama.cpp-windows-x86_64-openvino",
                "llama-b12374-bin-win-openvino-2026.4.1-x64.zip",
            ),
        ];
        for (os, backend, probe, gpus, rocm_version, id, archive) in cases {
            let report = probed(r#"{"arch": "x86_64"}"#, |value| {
                value["os"] = os.into();
                value["backend"] = probe.into();
                value["gpus"] = gpus.clone();
                value["rocm_version"] = rocm_version.into();
            });
            let host = registry.verified_host(&report, backend).unwrap();
            let plan = registry
                .resolve(&host, backend)
                .unwrap_or_else(|error| panic!("{id}: {error}"));
            assert_eq!(plan.id(), id);
            let pins: Vec<_> = plan.archives().collect();
            assert_eq!(pins.len(), 1, "{id}");
            assert_eq!(pins[0].name, archive);
            assert!(is_sha256(&pins[0].sha256));
            let executable = plan
                .required_executable()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            assert!(executable.ends_with(if os == "windows" {
                "llama-server.exe"
            } else {
                "llama-server"
            }));

            let cpu_only = probed(r#"{"arch": "x86_64"}"#, |value| {
                value["os"] = os.into();
                value["backend"] = "cpu".into();
                value["gpus"] = gpus.clone();
            });
            let unverified = registry.verified_host(&cpu_only, backend).unwrap();
            assert_eq!(unverified.verified_backend_abi, None, "{id}");
            assert!(
                registry.resolve(&unverified, backend).is_err(),
                "{id} without probe evidence"
            );
        }

        let mac = probed(
            r#"{"os": "macos", "arch": "aarch64", "backend": "metal"}"#,
            |value| {
                value["gpus"] = gpu("apple", true);
            },
        );
        let metal = registry.verified_host(&mac, RuntimeBackend::Metal).unwrap();
        assert_eq!(
            registry
                .resolve(&metal, RuntimeBackend::Metal)
                .unwrap()
                .id(),
            "llama.cpp-macos-aarch64-metal"
        );
        let external = probed(
            r#"{"os": "macos", "arch": "aarch64", "backend": "metal"}"#,
            |value| {
                value["gpus"] = gpu("amd", false);
            },
        );
        assert_eq!(
            registry
                .verified_host(&external, RuntimeBackend::Metal)
                .unwrap()
                .verified_backend_abi,
            None
        );
    }

    #[test]
    fn rocm_plans_require_the_bundle_release_line_and_a_supported_os() {
        let registry = RuntimeRegistry::bundled().unwrap();
        let amd = serde_json::json!([{"vendor": "amd", "model": "Synthetic GPU",
            "total_memory_bytes": null, "available_memory_bytes": null, "unified_memory": false}]);
        for (version, accepted) in [
            (Some("10.0"), true),
            (Some("10.0.1-70"), true),
            (Some("10.01"), false),
            (Some("6.4.1"), false),
            (Some("10.1.0"), false),
            (None, false),
        ] {
            let report = probed(
                r#"{"os": "linux", "arch": "x86_64", "backend": "rocm"}"#,
                |value| {
                    value["gpus"] = amd.clone();
                    value["rocm_version"] = version.into();
                },
            );
            let host = registry
                .verified_host(&report, RuntimeBackend::Rocm)
                .unwrap();
            assert_eq!(
                registry.resolve(&host, RuntimeBackend::Rocm).is_ok(),
                accepted,
                "{version:?}"
            );
        }
        let windows = probed(
            r#"{"os": "windows", "arch": "x86_64", "backend": "rocm"}"#,
            |value| {
                value["gpus"] = amd.clone();
                value["rocm_version"] = "10.0.1".into();
            },
        );
        assert!(
            registry
                .verified_host(&windows, RuntimeBackend::Rocm)
                .expect_err("Windows ROCm stays unpublished")
                .to_string()
                .contains("official ROCm support matrix")
        );
        let unknown = probed(
            r#"{"os": "freebsd", "arch": "x86_64", "backend": "cpu"}"#,
            |_| {},
        );
        assert!(
            registry
                .verified_host(&unknown, RuntimeBackend::Cpu)
                .is_err()
        );
    }

    #[test]
    fn install_verifies_hash_extracts_zip_and_uninstall_removes_only_owned_version() {
        let zip = zip_fixture(&[("bin/llama-server.exe", b"synthetic runtime")]);
        let plan = synthetic_plan(ArchiveFormat::Zip, &zip);
        let (directory, installed) = install_temp_archive(plan, &zip);
        assert_eq!(
            fs::read(installed.path.join("bin/llama-server.exe")).unwrap(),
            b"synthetic runtime"
        );
        assert!(installed.path.join(RECEIPT_FILE).is_file());

        let other_version = directory.path().join("runtimes/synthetic-runtime/2.0.0");
        fs::create_dir_all(&other_version).unwrap();
        fs::write(other_version.join("keep.txt"), b"keep").unwrap();
        uninstall_runtime(directory.path(), &installed.id, &installed.version)
            .expect("uninstall owned version");
        assert!(!installed.path.exists());
        assert_eq!(fs::read(other_version.join("keep.txt")).unwrap(), b"keep");
    }

    #[test]
    fn install_rejects_wrong_hash_before_publishing_any_runtime() {
        let zip = zip_fixture(&[("bin/server", b"bytes")]);
        let mut plan = synthetic_plan(ArchiveFormat::Zip, &zip);
        plan.package.archives[0].sha256 = "0".repeat(64);
        let directory = tempfile::tempdir().unwrap();
        let source = write_archive(directory.path(), "runtime.zip", &zip);
        assert!(install_runtime(&plan, &[source], directory.path(), || false).is_err());
        assert!(
            !directory
                .path()
                .join("runtimes/synthetic-runtime/1.0.0")
                .exists()
        );
    }

    #[test]
    fn tar_extraction_rejects_traversal_and_rolls_back() {
        let directory = tempfile::tempdir().unwrap();
        let archive = tar_traversal_fixture();
        let plan = synthetic_plan(ArchiveFormat::TarGz, &archive);
        let source = write_archive(directory.path(), "runtime.tar.gz", &archive);
        assert!(install_runtime(&plan, &[source], directory.path(), || false).is_err());
        assert!(
            !directory
                .path()
                .join("runtimes/synthetic-runtime/1.0.0")
                .exists()
        );
        assert!(!directory.path().join("outside").exists());
    }

    #[test]
    fn tar_links_reject_escape_absolute_dangling_cycle_and_hardlink_targets() {
        let directory = tempfile::tempdir().unwrap();
        for (index, target) in ["../../outside", "/etc/passwd", "missing.dylib"]
            .into_iter()
            .enumerate()
        {
            let archive = tar_symlink_fixture("bundle/libalias.dylib", target);
            let plan = synthetic_plan(ArchiveFormat::TarGz, &archive);
            let source = write_archive(directory.path(), &format!("link-{index}.tar.gz"), &archive);
            assert!(install_runtime(&plan, &[source], directory.path(), || false).is_err());
            assert!(!directory.path().join("outside").exists());
        }

        let cycle = tar_symlink_set_fixture(&[
            ("bundle/first.dylib", "second.dylib"),
            ("bundle/second.dylib", "first.dylib"),
        ]);
        let plan = synthetic_plan(ArchiveFormat::TarGz, &cycle);
        let source = write_archive(directory.path(), "cycle.tar.gz", &cycle);
        let error = install_runtime(&plan, &[source], directory.path(), || false).unwrap_err();
        assert!(format!("{error:#}").contains("cycle"));

        let encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut archive = Builder::new(encoder);
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Link);
        header.set_size(0);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_link(&mut header, "bundle/hardlink.dylib", "bundle/target.dylib")
            .unwrap();
        let hardlink = archive.into_inner().unwrap().finish().unwrap();
        let plan = synthetic_plan(ArchiveFormat::TarGz, &hardlink);
        let source = write_archive(directory.path(), "hardlink.tar.gz", &hardlink);
        let error = install_runtime(&plan, &[source], directory.path(), || false).unwrap_err();
        assert!(format!("{error:#}").contains("unsupported hard link"));
    }

    #[test]
    fn tar_symbolic_links_to_directories_are_rejected() {
        let encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut archive = Builder::new(encoder);
        let mut directory_header = Header::new_gnu();
        directory_header.set_entry_type(EntryType::Directory);
        directory_header.set_size(0);
        directory_header.set_mode(0o755);
        directory_header.set_cksum();
        archive
            .append_data(&mut directory_header, "bundle/lib", Cursor::new([]))
            .unwrap();
        let mut link_header = Header::new_gnu();
        link_header.set_entry_type(EntryType::Symlink);
        link_header.set_size(0);
        link_header.set_mode(0o777);
        link_header.set_cksum();
        archive
            .append_link(&mut link_header, "bundle/libalias", "lib")
            .unwrap();
        let archive = archive.into_inner().unwrap().finish().unwrap();
        let plan = synthetic_plan(ArchiveFormat::TarGz, &archive);
        let directory = tempfile::tempdir().unwrap();
        let source = write_archive(directory.path(), "directory-link.tar.gz", &archive);
        assert!(install_runtime(&plan, &[source], directory.path(), || false).is_err());
    }

    #[test]
    fn tar_internal_relative_link_chains_are_materialized_as_regular_files() {
        let archive = tar_relative_link_chain_fixture();
        let plan = synthetic_plan(ArchiveFormat::TarGz, &archive);
        let (directory, installed) = install_temp_archive(plan, &archive);
        let expected = b"synthetic dylib payload";
        for name in [
            "llama-b12374/libllama.dylib",
            "llama-b12374/libllama.1.dylib",
            "llama-b12374/libllama.1.0.0.dylib",
        ] {
            let path = installed.path.join(name);
            assert_eq!(fs::read(&path).unwrap(), expected);
            assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
        }
        uninstall_runtime(directory.path(), &installed.id, &installed.version).unwrap();
    }

    #[test]
    fn zip_extraction_rejects_case_collisions_and_file_directory_collisions() {
        let directory = tempfile::tempdir().unwrap();
        for entries in [
            vec![
                ("bin/server", b"one".as_slice()),
                ("BIN/SERVER", b"two".as_slice()),
            ],
            vec![
                ("bin", b"file".as_slice()),
                ("bin/server", b"child".as_slice()),
            ],
            vec![
                ("bin/server", b"one".as_slice()),
                ("BIN/other", b"two".as_slice()),
            ],
        ] {
            let archive = zip_fixture(&entries);
            let plan = synthetic_plan(ArchiveFormat::Zip, &archive);
            let source = write_archive(directory.path(), "runtime.zip", &archive);
            assert!(install_runtime(&plan, &[source], directory.path(), || false).is_err());
            assert!(
                !directory
                    .path()
                    .join("runtimes/synthetic-runtime/1.0.0")
                    .exists()
            );
        }
    }

    #[test]
    fn cancelled_install_cleans_staging_and_uninstall_requires_matching_receipt() {
        let archive = tar_fixture(&[("bin/server", b"synthetic")]);
        let plan = synthetic_plan(ArchiveFormat::TarGz, &archive);
        let directory = tempfile::tempdir().unwrap();
        let source = write_archive(directory.path(), "runtime.tar.gz", &archive);
        let calls = Cell::new(0_usize);
        assert!(
            install_runtime(&plan, &[source], directory.path(), || {
                calls.set(calls.get() + 1);
                calls.get() > 1
            })
            .is_err()
        );
        assert!(!directory.path().join("runtimes").exists());

        let (root, installed) = install_temp_archive(plan, &archive);
        let receipt_path = installed.path.join(RECEIPT_FILE);
        let mut receipt: InstallReceipt =
            serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        receipt.package_id = "another-package".into();
        fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert!(uninstall_runtime(root.path(), &installed.id, &installed.version).is_err());
        assert!(installed.path.exists());
    }

    #[test]
    fn cancellation_during_member_extraction_rolls_back_the_partial_tree() {
        let content = vec![b'x'; 256 * 1024];
        let archive = tar_fixture(&[("bin/server", &content)]);
        let plan = synthetic_plan(ArchiveFormat::TarGz, &archive);
        let directory = tempfile::tempdir().unwrap();
        let source = write_archive(directory.path(), "runtime.tar.gz", &archive);
        let calls = Cell::new(0_usize);
        assert!(
            install_runtime(&plan, &[source], directory.path(), || {
                calls.set(calls.get() + 1);
                calls.get() > 5
            })
            .is_err()
        );
        assert!(!directory.path().join("runtimes").exists());
    }

    #[test]
    fn cancellation_during_link_materialization_rolls_back_regular_target_and_alias() {
        let content = vec![b'x'; 256 * 1024];
        let encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut archive = Builder::new(encoder);
        let mut link = Header::new_gnu();
        link.set_entry_type(EntryType::Symlink);
        link.set_size(0);
        link.set_mode(0o777);
        link.set_cksum();
        archive
            .append_link(&mut link, "bundle/alias.dylib", "target.dylib")
            .unwrap();
        let mut file = Header::new_gnu();
        file.set_size(content.len() as u64);
        file.set_mode(0o644);
        file.set_cksum();
        archive
            .append_data(&mut file, "bundle/target.dylib", content.as_slice())
            .unwrap();
        let bytes = archive.into_inner().unwrap().finish().unwrap();
        let plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        let directory = tempfile::tempdir().unwrap();
        let source = write_archive(directory.path(), "linked-runtime.tar.gz", &bytes);
        let calls = Cell::new(0_usize);
        assert!(
            install_runtime(&plan, &[source], directory.path(), || {
                calls.set(calls.get() + 1);
                calls.get() > 11
            })
            .is_err()
        );
        assert!(!directory.path().join("runtimes").exists());
    }

    #[test]
    fn tar_install_preserves_python_data_filenames() {
        let paths = [
            "python/lib/site-packages/jaraco/text/Lorem ipsum.txt",
            "python/lib/site-packages/setuptools/launcher manifest.xml",
            "python/lib/site-packages/setuptools/script (dev).tmpl",
        ];
        let mut entries = paths
            .map(|path| (path, b"synthetic data".as_slice()))
            .to_vec();
        entries.extend([
            ("python/share/terminfo/E/Eterm", b"one".as_slice()),
            ("python/share/terminfo/e/eterm", b"two".as_slice()),
        ]);
        let bytes = tar_fixture(&entries);
        let mut plan = synthetic_plan(ArchiveFormat::TarGz, &bytes);
        let unowned = tempfile::tempdir().unwrap();
        let source = write_archive(unowned.path(), "terminal-data.tar.gz", &bytes);
        assert!(install_runtime(&plan, &[source], unowned.path(), || false).is_err());
        plan.package.publisher = "astral-sh/python-build-standalone".into();
        let (_directory, installed) = install_temp_archive(plan, &bytes);
        assert!(!installed.path.join("python/share/terminfo").exists());
        for path in paths {
            assert_eq!(
                fs::read(installed.path.join(path)).unwrap(),
                b"synthetic data"
            );
        }
    }

    #[test]
    fn archive_paths_reject_platform_reserved_and_traversal_names() {
        for path in [
            "../escape",
            "/absolute",
            "C:/drive",
            "bin\\server",
            "CON.txt",
            "CON .txt",
            "COM1 .dll",
            "lpt9 .log",
            "COM1.dll",
            "LPT9",
            "dir/../escape",
            "foo//bar",
            "dir/trailing ",
            "dir/trailing.",
            "dir/file:stream",
            "dir/tab\tname",
        ] {
            assert!(
                validate_archive_path(path, false).is_err(),
                "accepted {path}"
            );
        }
        assert!(validate_archive_path("models/module/export.onnx", false).is_ok());
        assert!(validate_archive_path("python/Lib/zoneinfo/Etc/GMT+1", false).is_ok());
    }

    #[test]
    fn tar_install_preserves_executable_mode_and_refuses_existing_version() {
        let archive = tar_fixture(&[("bin/llama-server", b"runtime")]);
        let plan = synthetic_plan(ArchiveFormat::TarGz, &archive);
        let (directory, installed) = install_temp_archive(plan.clone(), &archive);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(installed.path.join("bin/llama-server"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
        let source = write_archive(directory.path(), "again.tar.gz", &archive);
        assert!(install_runtime(&plan, &[source], directory.path(), || false).is_err());
        assert!(installed.path.join("bin/llama-server").is_file());
    }

    #[test]
    fn registry_rejects_unknown_fields_and_trusts_no_caller_constructed_document() {
        let mut document: RuntimeRegistryDocument = serde_json::from_str(REGISTRY_JSON).unwrap();
        document.contract_version = "cortana.runtime-registry.v999".into();
        assert!(validate_registry(&document).is_err());
        let unknown: serde_json::Value = serde_json::from_str(REGISTRY_JSON).unwrap();
        let mut object = unknown.as_object().unwrap().clone();
        object.insert("unexpected".into(), serde_json::Value::Bool(true));
        assert!(serde_json::from_value::<RuntimeRegistryDocument>(object.into()).is_err());
        let mut nested_unknown = unknown;
        nested_unknown["packages"][0]["unexpected"] = serde_json::Value::Bool(true);
        assert!(serde_json::from_value::<RuntimeRegistryDocument>(nested_unknown).is_err());
    }
}
