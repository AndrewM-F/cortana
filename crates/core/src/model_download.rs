use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use reqwest::{Client, Response, Url, header};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use tokio::sync::watch;

use crate::{
    addon,
    model_catalog::{ModelPlatform, VerifiedModelCatalog},
    oauth_common,
};

mod catalog_cache;

const STATE_DIRECTORY: &str = ".cortana-state";
const STATE_FILE: &str = "store.json";
const LOCK_FILE: &str = "store.lock";
const PARTIAL_DIRECTORY: &str = "partials";
const ARTIFACT_DIRECTORY: &str = "files";
const STATE_VERSION: u8 = 1;
const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_AUDIT_EVENTS: usize = 256;
const MAX_ACCEPTANCES: usize = 512;
const MAX_RECEIPTS: usize = 4096;
const MAX_PARTIAL_METADATA_BYTES: u64 = 32 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_URL_LENGTH: usize = 4096;
const MAX_ETAG_LENGTH: usize = 512;
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const CHUNK_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const DOWNLOAD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug)]
pub struct ModelDownloadStore {
    data_dir: PathBuf,
    models_dir: PathBuf,
    reserve_bytes: u64,
    #[cfg(test)]
    test_origin: Option<reqwest::Url>,
}

#[derive(Clone, Debug)]
pub struct DownloadCancellation {
    sender: watch::Sender<bool>,
    flag: Arc<AtomicBool>,
}

impl DownloadCancellation {
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self {
            sender,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.sender.send_replace(true);
    }

    pub async fn cancelled(&self) {
        let mut receiver = self.sender.subscribe();
        while !*receiver.borrow() {
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

impl Default for DownloadCancellation {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDownloadPlan {
    pub catalog_digest: String,
    pub model_id: String,
    pub source_revision: String,
    pub quantization: String,
    pub platform: ModelPlatform,
    pub size_bytes: u64,
    pub requires_license_acceptance: bool,
    pub license_accepted: bool,
    pub license_accepted_at_unix_ms: Option<u64>,
    pub installed: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDownloadStatus {
    pub catalog_digest: String,
    pub model_id: String,
    pub source_revision: String,
    pub license_id: String,
    pub requires_license_acceptance: bool,
    pub license_accepted_at_unix_ms: Option<u64>,
    pub quantizations: Vec<QuantizationDownloadStatus>,
}

/// Resource limits for one read-only catalog model integrity inspection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModelIntegrityBudget {
    pub max_bytes: u64,
    pub max_duration: Duration,
}

/// Stable outcome for a read-only signed-model integrity inspection.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelIntegrityCode {
    Verified,
    ModelMissing,
    QuantizationMissing,
    PlatformUnsupported,
    LicenseMissing,
    ReceiptMissing,
    ArtifactMissing,
    HashMismatch,
    SizeMismatch,
    BudgetNotChecked,
    TimedOut,
    Cancelled,
    IoUnknown,
}

/// Public, path-free summary of one model integrity inspection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelIntegrityReport {
    pub code: ModelIntegrityCode,
    pub model_id: Option<String>,
    pub source_revision: Option<String>,
    pub quantization: Option<String>,
    pub platform: ModelPlatform,
    pub bytes_inspected: u64,
    pub byte_budget: u64,
    pub files_checked: usize,
    pub files_total: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedInstalledFile {
    name: String,
    path: PathBuf,
    size_bytes: u64,
    sha256: String,
}

impl VerifiedInstalledFile {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedInstalledModel {
    catalog_digest: String,
    model_id: String,
    source_revision: String,
    quantization: String,
    platform: ModelPlatform,
    artifact_directory: PathBuf,
    files: Vec<VerifiedInstalledFile>,
}

impl VerifiedInstalledModel {
    pub fn catalog_digest(&self) -> &str {
        &self.catalog_digest
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    pub fn source_revision(&self) -> &str {
        &self.source_revision
    }

    pub fn quantization(&self) -> &str {
        &self.quantization
    }

    pub fn platform(&self) -> ModelPlatform {
        self.platform
    }

    pub fn artifact_directory(&self) -> &Path {
        &self.artifact_directory
    }

    pub fn files(&self) -> &[VerifiedInstalledFile] {
        &self.files
    }
}

#[must_use = "retain this guard throughout runtime model use"]
pub struct VerifiedModelUse {
    model: VerifiedInstalledModel,
    _lease: StoreLock,
}

impl VerifiedModelUse {
    pub fn model(&self) -> &VerifiedInstalledModel {
        &self.model
    }

    /// Keep the shared lock until the last child descriptor closes after inheritance.
    #[cfg(unix)]
    pub fn inherited_lease_fd(&mut self) -> std::os::fd::RawFd {
        self._lease.unlock_on_drop = false;
        std::os::fd::AsRawFd::as_raw_fd(&self._lease._file)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct QuantizationDownloadStatus {
    pub name: String,
    pub size_bytes: u64,
    pub installed: bool,
    pub installed_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct StoreState {
    version: u8,
    acceptances: Vec<LicenseAcceptance>,
    receipts: Vec<InstalledReceipt>,
    audit: Vec<AuditEvent>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LicenseAcceptance {
    catalog_digest: String,
    model_id: String,
    source_revision: String,
    license_id: String,
    license_url: String,
    accepted_at_unix_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InstalledReceipt {
    catalog_digest: String,
    model_id: String,
    source_revision: String,
    quantization: String,
    platform: ModelPlatform,
    installed_at_unix_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AuditEvent {
    action: String,
    catalog_digest: String,
    model_id: String,
    source_revision: String,
    quantization: Option<String>,
    reason: Option<String>,
    occurred_at_unix_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PartialMetadata {
    catalog_digest: String,
    model_id: String,
    source_revision: String,
    quantization: String,
    file_name: String,
    size_bytes: u64,
    sha256: String,
    etag: Option<String>,
}

struct DownloadContext<'a> {
    catalog: &'a VerifiedModelCatalog,
    model: &'a crate::model_catalog::CatalogModel,
    variant: &'a crate::model_catalog::ModelQuantization,
    platform: ModelPlatform,
    cancellation: &'a DownloadCancellation,
    bearer_token: Option<&'a str>,
}

#[derive(Debug)]
struct StoreLock {
    _file: File,
    unlock_on_drop: bool,
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        if self.unlock_on_drop {
            let _ = fs2::FileExt::unlock(&self._file);
        }
    }
}

impl ModelDownloadStore {
    /// Construct a store handle without creating directories or files.
    pub fn open(data_dir: impl AsRef<Path>, reserve_bytes: u64) -> Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        anyhow::ensure!(
            data_dir.is_absolute()
                && !data_dir
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir)),
            "model_download_store_path_invalid"
        );
        Ok(Self {
            models_dir: data_dir.join("models"),
            data_dir,
            reserve_bytes,
            #[cfg(test)]
            test_origin: None,
        })
    }

    pub async fn download(
        &self,
        catalog: &VerifiedModelCatalog,
        model_id: &str,
        quantization: &str,
        platform: ModelPlatform,
        cancellation: &DownloadCancellation,
        bearer_token: Option<&str>,
    ) -> Result<ModelDownloadPlan> {
        let model = find_model(catalog, model_id)?;
        let variant = find_quantization(model, quantization)?;
        anyhow::ensure!(
            variant.platforms.contains(&platform),
            "model_download_platform_unsupported"
        );
        validate_bearer_token(bearer_token)?;
        if !model.license.requires_acceptance {
            self.initialize_data_directory()?;
        }

        let lock = self.lock_store()?;
        let mut state = self.read_state()?;
        let context = DownloadContext {
            catalog,
            model,
            variant,
            platform,
            cancellation,
            bearer_token,
        };
        let result = match tokio::time::timeout(
            DOWNLOAD_DEADLINE,
            self.install_variant(&context, &mut state),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!("model_download_deadline")),
        };
        if let Err(error) = &result {
            record_download_failure(&mut state, catalog, model, quantization, error)?;
            self.write_state(&state)?;
        }
        drop(lock);
        result
    }

    /// Persist the user's explicit acceptance for this exact signed license identity.
    pub fn accept_license(&self, catalog: &VerifiedModelCatalog, model_id: &str) -> Result<u64> {
        let model = find_model(catalog, model_id)?;
        self.initialize_data_directory()?;
        let lock = self.lock_store()?;
        let mut state = self.read_state()?;
        self.cache_catalog(catalog)?;
        let accepted_at_unix_ms = now_unix_ms()?;
        let acceptance = LicenseAcceptance {
            catalog_digest: catalog.digest().to_owned(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            license_id: model.license.id.clone(),
            license_url: model.license.url.clone(),
            accepted_at_unix_ms,
        };
        state.acceptances.retain(|stored| {
            stored.catalog_digest != acceptance.catalog_digest
                || stored.model_id != acceptance.model_id
                || stored.source_revision != acceptance.source_revision
                || stored.license_id != acceptance.license_id
        });
        state.acceptances.push(acceptance);
        state.audit.push(AuditEvent {
            action: "license_accepted".into(),
            catalog_digest: catalog.digest().to_owned(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            quantization: None,
            reason: None,
            occurred_at_unix_ms: accepted_at_unix_ms,
        });
        trim_state(&mut state);
        self.write_state(&state)?;
        drop(lock);
        Ok(accepted_at_unix_ms)
    }

    /// Describe a download without creating any store-owned paths.
    ///
    /// The installed flag reflects a matching receipt and file presence/size. Use
    /// verify_for_use before treating the artifacts as currently intact.
    pub fn plan(
        &self,
        catalog: &VerifiedModelCatalog,
        model_id: &str,
        quantization: &str,
        platform: ModelPlatform,
    ) -> Result<ModelDownloadPlan> {
        let model = find_model(catalog, model_id)?;
        let variant = find_quantization(model, quantization)?;
        if !variant.platforms.contains(&platform) {
            anyhow::bail!("model_download_platform_unsupported");
        }
        let state = self.read_state()?;
        let acceptance = matching_acceptance(&state, catalog, model);
        let receipt = matching_receipt(&state, catalog, model, quantization, platform);
        let installed = receipt.is_some() && self.receipt_files_present(model, variant)?;
        Ok(ModelDownloadPlan {
            catalog_digest: catalog.digest().to_owned(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            quantization: variant.name.clone(),
            platform,
            size_bytes: variant.size_bytes,
            requires_license_acceptance: model.license.requires_acceptance,
            license_accepted: acceptance.is_some(),
            license_accepted_at_unix_ms: acceptance.map(|entry| entry.accepted_at_unix_ms),
            installed,
        })
    }

    /// Return receipt and license state for a model from this verified catalog.
    ///
    /// Installed flags are a cheap receipt and file presence/size check, not a
    /// current artifact-integrity proof. Use verify_for_use before use.
    pub fn status(
        &self,
        catalog: &VerifiedModelCatalog,
        model_id: &str,
    ) -> Result<ModelDownloadStatus> {
        let model = find_model(catalog, model_id)?;
        let state = self.read_state()?;
        let acceptance = matching_acceptance(&state, catalog, model);
        let quantizations = model
            .quantizations
            .iter()
            .map(|variant| -> Result<QuantizationDownloadStatus> {
                let receipt = state.receipts.iter().find(|receipt| {
                    receipt.catalog_digest == catalog.digest()
                        && receipt.model_id == model.id
                        && receipt.source_revision == model.source_revision
                        && receipt.quantization == variant.name
                });
                let files_present =
                    receipt.is_some() && self.receipt_files_present(model, variant)?;
                Ok(QuantizationDownloadStatus {
                    name: variant.name.clone(),
                    size_bytes: variant.size_bytes,
                    installed: files_present,
                    installed_at_unix_ms: if files_present {
                        receipt.map(|entry| entry.installed_at_unix_ms)
                    } else {
                        None
                    },
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(ModelDownloadStatus {
            catalog_digest: catalog.digest().to_owned(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            license_id: model.license.id.clone(),
            requires_license_acceptance: model.license.requires_acceptance,
            license_accepted_at_unix_ms: acceptance.map(|entry| entry.accepted_at_unix_ms),
            quantizations,
        })
    }

    /// Inspect the signed artifacts behind one exact install receipt without
    /// changing store state or repairing/removing files.
    pub async fn inspect_integrity(
        &self,
        catalog: &VerifiedModelCatalog,
        model_id: &str,
        quantization: &str,
        platform: ModelPlatform,
        budget: ModelIntegrityBudget,
        cancellation: &DownloadCancellation,
    ) -> ModelIntegrityReport {
        let deadline = Instant::now().checked_add(budget.max_duration);
        let empty_report_context = ModelIntegrityReportContext {
            model: None,
            quantization: None,
            platform,
            byte_budget: budget.max_bytes,
            files_total: 0,
        };
        if cancellation.is_cancelled() {
            return empty_report_context.report(ModelIntegrityCode::Cancelled, 0, 0);
        }
        let model = match find_model(catalog, model_id) {
            Ok(model) => model,
            Err(_) => {
                return empty_report_context.report(ModelIntegrityCode::ModelMissing, 0, 0);
            }
        };
        let variant = match find_quantization(model, quantization) {
            Ok(variant) => variant,
            Err(_) => {
                return ModelIntegrityReportContext {
                    model: Some(model),
                    ..empty_report_context
                }
                .report(ModelIntegrityCode::QuantizationMissing, 0, 0);
            }
        };
        let report_context = ModelIntegrityReportContext {
            model: Some(model),
            quantization: Some(&variant.name),
            files_total: variant.files.len(),
            ..empty_report_context
        };
        let report = |code, bytes_inspected, files_checked| {
            report_context.report(code, bytes_inspected, files_checked)
        };

        if !variant.platforms.contains(&platform) {
            return report(ModelIntegrityCode::PlatformUnsupported, 0, 0);
        }
        let Some(deadline) = deadline else {
            return report(ModelIntegrityCode::TimedOut, 0, 0);
        };
        if Instant::now() >= deadline {
            return report(ModelIntegrityCode::TimedOut, 0, 0);
        }
        let store = self.clone();
        let flag = Arc::clone(&cancellation.flag);
        let state = tokio::task::spawn_blocking(move || {
            let mut check = || {
                anyhow::ensure!(!flag.load(Ordering::SeqCst), "model_integrity_cancelled");
                anyhow::ensure!(Instant::now() < deadline, "model_integrity_timed_out");
                Ok(())
            };
            check()?;
            let lease = store.lock_store_shared()?;
            let state = store.read_state_checked(&mut check)?;
            anyhow::Ok((state, Arc::new(lease)))
        })
        .await;
        if cancellation.is_cancelled() {
            return report(ModelIntegrityCode::Cancelled, 0, 0);
        }
        if Instant::now() >= deadline {
            return report(ModelIntegrityCode::TimedOut, 0, 0);
        }
        let (state, lease) = match state {
            Ok(Ok(state)) => state,
            _ => return report(ModelIntegrityCode::IoUnknown, 0, 0),
        };
        if model.license.requires_acceptance
            && matching_acceptance(&state, catalog, model).is_none()
        {
            return report(ModelIntegrityCode::LicenseMissing, 0, 0);
        }
        if matching_receipt(&state, catalog, model, &variant.name, platform).is_none() {
            return report(ModelIntegrityCode::ReceiptMissing, 0, 0);
        }
        let expected_bytes = match variant
            .files
            .iter()
            .try_fold(0_u64, |total, file| total.checked_add(file.size_bytes))
        {
            Some(total) => total,
            None => return report(ModelIntegrityCode::BudgetNotChecked, 0, 0),
        };
        if expected_bytes > budget.max_bytes {
            return report(ModelIntegrityCode::BudgetNotChecked, 0, 0);
        }
        let mut bytes_inspected = 0_u64;
        let mut files_checked = 0;
        for file in &variant.files {
            if cancellation.is_cancelled() {
                return report(
                    ModelIntegrityCode::Cancelled,
                    bytes_inspected,
                    files_checked,
                );
            }
            if Instant::now() >= deadline {
                return report(ModelIntegrityCode::TimedOut, bytes_inspected, files_checked);
            }
            let path = match self.artifact_path(model, variant, file) {
                Ok(path) => path,
                Err(_) => {
                    return report(
                        ModelIntegrityCode::IoUnknown,
                        bytes_inspected,
                        files_checked,
                    );
                }
            };
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {}
                Ok(_) => {
                    return report(
                        ModelIntegrityCode::IoUnknown,
                        bytes_inspected,
                        files_checked,
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return report(
                        ModelIntegrityCode::ArtifactMissing,
                        bytes_inspected,
                        files_checked,
                    );
                }
                Err(_) => {
                    return report(
                        ModelIntegrityCode::IoUnknown,
                        bytes_inspected,
                        files_checked,
                    );
                }
            }
            let flag = Arc::clone(&cancellation.flag);
            let path_for_worker = path.clone();
            let expected_size = file.size_bytes;
            let expected_sha256 = file.sha256.clone();
            let worker_lease = Arc::clone(&lease);
            let outcome = match tokio::task::spawn_blocking(move || {
                let _lease = worker_lease;
                inspect_integrity_file(
                    &path_for_worker,
                    expected_size,
                    &expected_sha256,
                    &flag,
                    deadline,
                )
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(_) => IntegrityFileOutcome::IoUnknown(0),
            };
            match outcome {
                IntegrityFileOutcome::Verified(inspected) => {
                    bytes_inspected = bytes_inspected.saturating_add(inspected);
                    files_checked += 1;
                }
                IntegrityFileOutcome::ArtifactMissing(inspected) => {
                    bytes_inspected = bytes_inspected.saturating_add(inspected);
                    return report(
                        ModelIntegrityCode::ArtifactMissing,
                        bytes_inspected,
                        files_checked,
                    );
                }
                IntegrityFileOutcome::HashMismatch(inspected) => {
                    bytes_inspected = bytes_inspected.saturating_add(inspected);
                    return report(
                        ModelIntegrityCode::HashMismatch,
                        bytes_inspected,
                        files_checked,
                    );
                }
                IntegrityFileOutcome::SizeMismatch(inspected) => {
                    bytes_inspected = bytes_inspected.saturating_add(inspected);
                    return report(
                        ModelIntegrityCode::SizeMismatch,
                        bytes_inspected,
                        files_checked,
                    );
                }
                IntegrityFileOutcome::TimedOut(inspected) => {
                    bytes_inspected = bytes_inspected.saturating_add(inspected);
                    return report(ModelIntegrityCode::TimedOut, bytes_inspected, files_checked);
                }
                IntegrityFileOutcome::Cancelled(inspected) => {
                    bytes_inspected = bytes_inspected.saturating_add(inspected);
                    return report(
                        ModelIntegrityCode::Cancelled,
                        bytes_inspected,
                        files_checked,
                    );
                }
                IntegrityFileOutcome::IoUnknown(inspected) => {
                    bytes_inspected = bytes_inspected.saturating_add(inspected);
                    return report(
                        ModelIntegrityCode::IoUnknown,
                        bytes_inspected,
                        files_checked,
                    );
                }
            }
        }
        if cancellation.is_cancelled() {
            return report(
                ModelIntegrityCode::Cancelled,
                bytes_inspected,
                files_checked,
            );
        }
        if Instant::now() >= deadline {
            return report(ModelIntegrityCode::TimedOut, bytes_inspected, files_checked);
        }
        report(ModelIntegrityCode::Verified, bytes_inspected, files_checked)
    }

    /// Verify a receipt, required license acceptance, and every signed artifact hash.
    ///
    /// The returned paths are verified at this call's completion; callers must not
    /// treat the plan or status installed flags as an integrity proof.
    pub async fn verify_for_use(
        &self,
        catalog: &VerifiedModelCatalog,
        model_id: &str,
        quantization: &str,
        platform: ModelPlatform,
        cancellation: &DownloadCancellation,
    ) -> Result<VerifiedInstalledModel> {
        self.verify_with_lock(
            catalog,
            model_id,
            quantization,
            platform,
            cancellation,
            false,
        )
        .await
        .map(|(model, _lease)| model)
    }

    /// Keep a shared model-store lease until the runtime owner drops the result.
    pub async fn verify_for_runtime(
        &self,
        catalog: &VerifiedModelCatalog,
        model_id: &str,
        quantization: &str,
        platform: ModelPlatform,
        cancellation: &DownloadCancellation,
    ) -> Result<VerifiedModelUse> {
        self.verify_with_lock(
            catalog,
            model_id,
            quantization,
            platform,
            cancellation,
            true,
        )
        .await
        .map(|(model, _lease)| VerifiedModelUse { model, _lease })
    }

    async fn verify_with_lock(
        &self,
        catalog: &VerifiedModelCatalog,
        model_id: &str,
        quantization: &str,
        platform: ModelPlatform,
        cancellation: &DownloadCancellation,
        shared: bool,
    ) -> Result<(VerifiedInstalledModel, StoreLock)> {
        let model = find_model(catalog, model_id)?;
        let variant = find_quantization(model, quantization)?;
        anyhow::ensure!(
            variant.platforms.contains(&platform),
            "model_download_platform_unsupported"
        );

        let lock = if shared {
            self.lock_store_shared()?
        } else {
            self.lock_store()?
        };
        let mut state = self.read_state()?;
        let result = async {
            if cancellation.is_cancelled() {
                anyhow::bail!("model_download_cancelled");
            }
            if model.license.requires_acceptance
                && matching_acceptance(&state, catalog, model).is_none()
            {
                anyhow::bail!("model_download_license_not_accepted");
            }
            anyhow::ensure!(
                matching_receipt(&state, catalog, model, quantization, platform).is_some(),
                "model_download_receipt_missing"
            );

            let artifact_directory = self.artifact_directory(model, variant)?;
            let mut files = Vec::with_capacity(variant.files.len());
            for file in &variant.files {
                if cancellation.is_cancelled() {
                    anyhow::bail!("model_download_cancelled");
                }
                let path = self.artifact_path(model, variant, file)?;
                self.verify_artifact_integrity(&path, file, cancellation)
                    .await?;
                files.push(VerifiedInstalledFile {
                    name: file.name.clone(),
                    path,
                    size_bytes: file.size_bytes,
                    sha256: file.sha256.clone(),
                });
            }

            Ok(VerifiedInstalledModel {
                catalog_digest: catalog.digest().to_owned(),
                model_id: model.id.clone(),
                source_revision: model.source_revision.clone(),
                quantization: variant.name.clone(),
                platform,
                artifact_directory,
                files,
            })
        }
        .await;
        if let Err(error) = &result
            && !shared
        {
            record_verification_failure(&mut state, catalog, model, quantization, error)?;
            self.write_state(&state)?;
        }
        result.map(|model| (model, lock))
    }

    fn initialize_data_directory(&self) -> Result<()> {
        anyhow::ensure!(
            self.data_dir.components().count() <= 64,
            "model_download_store_path_invalid"
        );
        oauth_common::reject_symlink_components(&self.data_dir)
            .map_err(|_| anyhow::anyhow!("model_download_store_path_invalid"))?;
        let mut missing = Vec::new();
        let mut current = self.data_dir.as_path();
        loop {
            match fs::symlink_metadata(current) {
                Ok(metadata) => {
                    anyhow::ensure!(
                        metadata.is_dir() && !metadata.file_type().is_symlink(),
                        "model_download_store_path_invalid"
                    );
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    missing.push(current.to_path_buf());
                    current = current
                        .parent()
                        .ok_or_else(|| anyhow::anyhow!("model_download_store_path_invalid"))?;
                }
                Err(_) => anyhow::bail!("model_download_store_io"),
            }
        }
        for directory in missing.into_iter().rev() {
            oauth_common::reject_symlink_components(&directory)
                .map_err(|_| anyhow::anyhow!("model_download_store_path_invalid"))?;
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                builder
            };
            #[cfg(not(unix))]
            let builder = fs::DirBuilder::new();
            let created = match builder.create(&directory) {
                Ok(()) => true,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(_) => anyhow::bail!("model_download_store_io"),
            };
            let metadata = fs::symlink_metadata(&directory)
                .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
            anyhow::ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "model_download_store_path_invalid"
            );
            if created {
                oauth_common::set_directory_owner_only(&directory)?;
            }
        }
        Ok(())
    }

    fn lock_store_shared(&self) -> Result<StoreLock> {
        let path = self.state_dir().join(LOCK_FILE);
        reject_store_path(&self.data_dir, &path)?;
        let file =
            open_regular_readonly(&path).map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
        match fs2::FileExt::try_lock_shared(&file) {
            Ok(()) => Ok(StoreLock {
                _file: file,
                unlock_on_drop: true,
            }),
            Err(error) if is_lock_contention(&error) => {
                anyhow::bail!("model_download_store_busy")
            }
            Err(_) => anyhow::bail!("model_download_store_io"),
        }
    }

    fn lock_store(&self) -> Result<StoreLock> {
        create_private_directory(&self.data_dir, &self.models_dir)?;
        create_private_directory(&self.data_dir, &self.state_dir())?;
        let path = self.state_dir().join(LOCK_FILE);
        reject_store_path(&self.data_dir, &path)?;
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true);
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
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options
            .open(&path)
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
        let metadata = file
            .metadata()
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
        anyhow::ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "model_download_store_path_invalid"
        );
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => {
                let guard = StoreLock {
                    _file: file,
                    unlock_on_drop: true,
                };
                self.ensure_store_directories()?;
                oauth_common::set_owner_only(&path)?;
                Ok(guard)
            }
            Err(error) if is_lock_contention(&error) => {
                // Running models share the lock for as long as they run; an
                // operation that will finish holds it alone.
                let shared = fs2::FileExt::try_lock_shared(&file).is_ok();
                if shared {
                    let _ = fs2::FileExt::unlock(&file);
                    anyhow::bail!("model_download_store_in_use")
                }
                anyhow::bail!("model_download_store_busy")
            }
            Err(_) => anyhow::bail!("model_download_store_io"),
        }
    }

    fn ensure_store_directories(&self) -> Result<()> {
        oauth_common::reject_symlink_components(&self.data_dir)?;
        let metadata = fs::symlink_metadata(&self.data_dir)
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
        anyhow::ensure!(metadata.is_dir(), "model_download_store_path_invalid");
        ensure_private_directory(&self.data_dir, &self.models_dir)?;
        ensure_private_directory(&self.data_dir, &self.state_dir())?;
        ensure_private_directory(&self.data_dir, &self.partials_dir())?;
        ensure_private_directory(&self.data_dir, &self.artifacts_dir())?;
        Ok(())
    }

    fn read_state(&self) -> Result<StoreState> {
        self.read_state_checked(|| Ok(()))
    }

    fn read_state_checked(&self, mut check: impl FnMut() -> Result<()>) -> Result<StoreState> {
        check()?;
        let path = self.state_dir().join(STATE_FILE);
        reject_store_path(&self.data_dir, &path)?;
        let file = match open_regular_readonly(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(StoreState {
                    version: STATE_VERSION,
                    ..StoreState::default()
                });
            }
            Err(_) => anyhow::bail!("model_download_store_io"),
        };
        oauth_common::ensure_owner_only(
            &file
                .metadata()
                .map_err(|_| anyhow::anyhow!("model_download_store_io"))?,
            "model download metadata",
        )?;
        let mut bytes = Vec::new();
        let mut file = file.take(MAX_STATE_BYTES + 1);
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            check()?;
            let count = match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => anyhow::bail!("model_download_store_io"),
            };
            bytes.extend_from_slice(&buffer[..count]);
        }
        check()?;
        anyhow::ensure!(
            bytes.len() as u64 <= MAX_STATE_BYTES,
            "model_download_state_too_large"
        );
        let state: StoreState = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("model_download_state_invalid"))?;
        check()?;
        anyhow::ensure!(
            state.version == STATE_VERSION,
            "model_download_state_version_unsupported"
        );
        anyhow::ensure!(
            state.acceptances.len() <= MAX_ACCEPTANCES
                && state.receipts.len() <= MAX_RECEIPTS
                && state.audit.len() <= MAX_AUDIT_EVENTS,
            "model_download_state_invalid"
        );
        Ok(state)
    }

    fn write_state(&self, state: &StoreState) -> Result<()> {
        let path = self.state_dir().join(STATE_FILE);
        reject_store_path(&self.data_dir, &path)?;
        let serialized = serde_json::to_vec_pretty(state)
            .map_err(|_| anyhow::anyhow!("model_download_state_invalid"))?;
        anyhow::ensure!(
            serialized.len() as u64 <= MAX_STATE_BYTES,
            "model_download_state_too_large"
        );
        addon::write_json_atomic(&path, state)
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))
    }

    fn state_dir(&self) -> PathBuf {
        self.models_dir.join(STATE_DIRECTORY)
    }

    fn partials_dir(&self) -> PathBuf {
        self.state_dir().join(PARTIAL_DIRECTORY)
    }

    fn artifacts_dir(&self) -> PathBuf {
        self.models_dir.join(ARTIFACT_DIRECTORY)
    }

    async fn install_variant(
        &self,
        context: &DownloadContext<'_>,
        state: &mut StoreState,
    ) -> Result<ModelDownloadPlan> {
        let catalog = context.catalog;
        let model = context.model;
        let variant = context.variant;
        let platform = context.platform;
        let cancellation = context.cancellation;
        if model.license.requires_acceptance && matching_acceptance(state, catalog, model).is_none()
        {
            anyhow::bail!("model_download_license_not_accepted");
        }
        if cancellation.is_cancelled() {
            anyhow::bail!("model_download_cancelled");
        }

        self.cache_catalog(catalog)?;

        let mut ready = HashMap::new();
        let mut remaining = 0_u64;
        for file in &variant.files {
            validate_relative_artifact_path(&file.name)?;
            let artifact = self.artifact_path(model, variant, file)?;
            if self
                .artifact_is_valid(&artifact, file, cancellation)
                .await?
            {
                ready.insert(file.name.clone(), true);
                continue;
            }
            let offset = self.partial_offset(catalog, model, variant, file)?;
            remaining = remaining
                .checked_add(file.size_bytes.saturating_sub(offset))
                .ok_or_else(|| anyhow::anyhow!("model_download_disk_space"))?;
            ready.insert(file.name.clone(), false);
        }
        let required = remaining
            .checked_add(self.reserve_bytes)
            .ok_or_else(|| anyhow::anyhow!("model_download_disk_space"))?;
        let available = fs2::available_space(&self.data_dir)
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
        if available < required {
            anyhow::bail!("model_download_disk_space");
        }

        for file in &variant.files {
            let artifact = self.artifact_path(model, variant, file)?;
            if !ready.get(&file.name).copied().unwrap_or(false) {
                self.download_file(context, file, &artifact).await?;
            }
        }

        let installed_at_unix_ms = now_unix_ms()?;
        state.receipts.retain(|receipt| {
            receipt.catalog_digest != catalog.digest()
                || receipt.model_id != model.id
                || receipt.source_revision != model.source_revision
                || receipt.quantization != variant.name
                || receipt.platform != platform
        });
        state.receipts.push(InstalledReceipt {
            catalog_digest: catalog.digest().to_owned(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            quantization: variant.name.clone(),
            platform,
            installed_at_unix_ms,
        });
        state.audit.push(AuditEvent {
            action: "model_installed".into(),
            catalog_digest: catalog.digest().to_owned(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            quantization: Some(variant.name.clone()),
            reason: None,
            occurred_at_unix_ms: installed_at_unix_ms,
        });
        trim_state(state);
        self.write_state(state)?;
        let acceptance = matching_acceptance(state, catalog, model);
        Ok(ModelDownloadPlan {
            catalog_digest: catalog.digest().to_owned(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            quantization: variant.name.clone(),
            platform,
            size_bytes: variant.size_bytes,
            requires_license_acceptance: model.license.requires_acceptance,
            license_accepted: acceptance.is_some(),
            license_accepted_at_unix_ms: acceptance.map(|entry| entry.accepted_at_unix_ms),
            installed: true,
        })
    }

    async fn artifact_is_valid(
        &self,
        path: &Path,
        file: &crate::model_catalog::ModelFile,
        cancellation: &DownloadCancellation,
    ) -> Result<bool> {
        reject_store_path(&self.data_dir, path)?;
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => anyhow::bail!("model_download_store_io"),
        };
        anyhow::ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "model_download_store_path_invalid"
        );
        if metadata.len() != file.size_bytes {
            fs::remove_file(path).map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
            return Ok(false);
        }
        let (size, digest) =
            hash_file_cancellable(path.to_path_buf(), file.size_bytes, cancellation).await?;
        if size == file.size_bytes && digest == file.sha256 {
            Ok(true)
        } else {
            fs::remove_file(path).map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
            Ok(false)
        }
    }

    async fn verify_artifact_integrity(
        &self,
        path: &Path,
        file: &crate::model_catalog::ModelFile,
        cancellation: &DownloadCancellation,
    ) -> Result<()> {
        reject_store_path(&self.data_dir, path)?;
        let metadata = fs::symlink_metadata(path)
            .map_err(|_| anyhow::anyhow!("model_download_artifact_integrity"))?;
        anyhow::ensure!(
            metadata.is_file() && !metadata.file_type().is_symlink(),
            "model_download_store_path_invalid"
        );
        anyhow::ensure!(
            metadata.len() == file.size_bytes,
            "model_download_artifact_integrity"
        );
        let (size, digest) =
            hash_file_cancellable(path.to_path_buf(), file.size_bytes, cancellation).await?;
        anyhow::ensure!(
            size == file.size_bytes && digest == file.sha256,
            "model_download_artifact_integrity"
        );
        Ok(())
    }

    fn receipt_files_present(
        &self,
        model: &crate::model_catalog::CatalogModel,
        variant: &crate::model_catalog::ModelQuantization,
    ) -> Result<bool> {
        for file in &variant.files {
            let path = self.artifact_path(model, variant, file)?;
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    anyhow::ensure!(
                        metadata.is_file() && !metadata.file_type().is_symlink(),
                        "model_download_store_path_invalid"
                    );
                    if metadata.len() != file.size_bytes {
                        return Ok(false);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(_) => anyhow::bail!("model_download_store_io"),
            }
        }
        Ok(true)
    }

    fn artifact_path(
        &self,
        model: &crate::model_catalog::CatalogModel,
        variant: &crate::model_catalog::ModelQuantization,
        file: &crate::model_catalog::ModelFile,
    ) -> Result<PathBuf> {
        validate_relative_artifact_path(&file.name)?;
        let mut path = self.artifact_directory(model, variant)?;
        for segment in file.name.split('/') {
            path.push(segment);
        }
        reject_store_path(&self.data_dir, &path)?;
        Ok(path)
    }

    fn artifact_directory(
        &self,
        model: &crate::model_catalog::CatalogModel,
        variant: &crate::model_catalog::ModelQuantization,
    ) -> Result<PathBuf> {
        validate_relative_artifact_path(&model.id)?;
        validate_relative_artifact_path(&model.source_revision)?;
        validate_relative_artifact_path(&variant.name)?;
        let path = self
            .artifacts_dir()
            .join(&model.id)
            .join(&model.source_revision)
            .join(&variant.name);
        reject_store_path(&self.data_dir, &path)?;
        Ok(path)
    }

    fn partial_paths(
        &self,
        model: &crate::model_catalog::CatalogModel,
        variant: &crate::model_catalog::ModelQuantization,
        file: &crate::model_catalog::ModelFile,
    ) -> Result<(PathBuf, PathBuf)> {
        let identity = format!(
            "{}\0{}\0{}\0{}",
            model.id, model.source_revision, variant.name, file.name
        );
        let key = crate::util::sha256_hex(identity.as_bytes());
        let part_path = self.partials_dir().join(format!("{key}.part"));
        let metadata_path = self.partials_dir().join(format!("{key}.json"));
        reject_store_path(&self.data_dir, &part_path)?;
        reject_store_path(&self.data_dir, &metadata_path)?;
        Ok((part_path, metadata_path))
    }

    fn partial_offset(
        &self,
        catalog: &VerifiedModelCatalog,
        model: &crate::model_catalog::CatalogModel,
        variant: &crate::model_catalog::ModelQuantization,
        file: &crate::model_catalog::ModelFile,
    ) -> Result<u64> {
        let (part_path, metadata_path) = self.partial_paths(model, variant, file)?;
        let Some(_metadata) =
            self.load_partial_metadata(catalog, model, variant, file, &part_path, &metadata_path)?
        else {
            return Ok(0);
        };
        fs::metadata(&part_path)
            .map(|metadata| metadata.len())
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))
    }

    fn load_partial_metadata(
        &self,
        catalog: &VerifiedModelCatalog,
        model: &crate::model_catalog::CatalogModel,
        variant: &crate::model_catalog::ModelQuantization,
        file: &crate::model_catalog::ModelFile,
        part_path: &Path,
        metadata_path: &Path,
    ) -> Result<Option<PartialMetadata>> {
        let part_exists = safe_file_exists(&self.data_dir, part_path)?;
        let metadata_exists = safe_file_exists(&self.data_dir, metadata_path)?;
        if !part_exists && !metadata_exists {
            return Ok(None);
        }
        if !part_exists || !metadata_exists {
            self.remove_partial(part_path, metadata_path)?;
            return Ok(None);
        }
        let metadata =
            match read_small_json::<PartialMetadata>(metadata_path, MAX_PARTIAL_METADATA_BYTES) {
                Ok(metadata) => metadata,
                Err(_) => {
                    self.remove_partial(part_path, metadata_path)?;
                    return Ok(None);
                }
            };
        let matches_identity = metadata.catalog_digest == catalog.digest()
            && metadata.model_id == model.id
            && metadata.source_revision == model.source_revision
            && metadata.quantization == variant.name
            && metadata.file_name == file.name
            && metadata.size_bytes == file.size_bytes
            && metadata.sha256 == file.sha256;
        let part = fs::symlink_metadata(part_path)
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
        if !matches_identity || !part.is_file() || part.len() > file.size_bytes {
            self.remove_partial(part_path, metadata_path)?;
            return Ok(None);
        }
        oauth_common::ensure_owner_only(&part, "model download partial")?;
        if metadata
            .etag
            .as_deref()
            .is_some_and(|etag| !valid_etag(etag))
        {
            self.remove_partial(part_path, metadata_path)?;
            return Ok(None);
        }
        Ok(Some(metadata))
    }

    fn remove_partial(&self, part_path: &Path, metadata_path: &Path) -> Result<()> {
        for path in [part_path, metadata_path] {
            reject_store_path(&self.data_dir, path)?;
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => anyhow::bail!("model_download_store_io"),
            }
        }
        Ok(())
    }

    async fn download_file(
        &self,
        context: &DownloadContext<'_>,
        file: &crate::model_catalog::ModelFile,
        artifact: &Path,
    ) -> Result<()> {
        let catalog = context.catalog;
        let model = context.model;
        let variant = context.variant;
        let cancellation = context.cancellation;
        let bearer_token = context.bearer_token;
        let (part_path, metadata_path) = self.partial_paths(model, variant, file)?;
        let mut partial =
            self.load_partial_metadata(catalog, model, variant, file, &part_path, &metadata_path)?;
        let mut offset = if partial.is_some() {
            fs::metadata(&part_path)
                .map_err(|_| anyhow::anyhow!("model_download_store_io"))?
                .len()
        } else {
            0
        };
        let original_url = validate_source_url(&file.url)?;
        let mut restarts = 0;

        loop {
            if cancellation.is_cancelled() {
                anyhow::bail!("model_download_cancelled");
            }
            if offset == file.size_bytes {
                self.verify_and_publish_partial(
                    &part_path,
                    &metadata_path,
                    artifact,
                    file,
                    cancellation,
                )
                .await?;
                return Ok(());
            }
            let mut response = self
                .send_with_redirects(
                    &original_url,
                    offset,
                    partial
                        .as_ref()
                        .and_then(|metadata| metadata.etag.as_deref()),
                    bearer_token,
                )
                .await?;
            let status = response.status();
            let etag = response_etag(&response)?;
            let mut segment_start = offset;
            let segment_bytes = if status == reqwest::StatusCode::OK {
                if offset > 0 {
                    let file_handle = open_partial(&self.data_dir, &part_path, true)?;
                    file_handle
                        .set_len(0)
                        .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
                    offset = 0;
                    segment_start = 0;
                    partial = None;
                }
                file.size_bytes
            } else if status == reqwest::StatusCode::PARTIAL_CONTENT {
                let range = response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_content_range);
                let Some((start, end, total)) = range else {
                    self.remove_partial(&part_path, &metadata_path)?;
                    anyhow::bail!("model_download_invalid_range");
                };
                if start != offset || total != file.size_bytes || end < start || end >= total {
                    self.remove_partial(&part_path, &metadata_path)?;
                    anyhow::bail!("model_download_invalid_range");
                }
                segment_start = start;
                end - start + 1
            } else {
                if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                    self.remove_partial(&part_path, &metadata_path)?;
                    anyhow::bail!("model_download_invalid_range");
                }
                anyhow::bail!("model_download_http_status");
            };

            if status == reqwest::StatusCode::PARTIAL_CONTENT
                && offset > 0
                && let Some(previous_etag) = partial
                    .as_ref()
                    .and_then(|metadata| metadata.etag.as_deref())
                && etag.as_deref() != Some(previous_etag)
            {
                self.remove_partial(&part_path, &metadata_path)?;
                if restarts == 0 {
                    restarts += 1;
                    offset = 0;
                    partial = None;
                    continue;
                }
                anyhow::bail!("model_download_invalid_range");
            }
            if let Some(content_length) = response.content_length()
                && content_length != segment_bytes
            {
                self.remove_partial(&part_path, &metadata_path)?;
                anyhow::bail!("model_download_invalid_range");
            }
            if etag.as_deref().is_some_and(|value| !valid_etag(value)) {
                self.remove_partial(&part_path, &metadata_path)?;
                anyhow::bail!("model_download_invalid_range");
            }

            let metadata = self.partial_metadata(catalog, model, variant, file, etag);
            self.write_partial_metadata(&metadata_path, &metadata)?;
            let mut part = open_partial(&self.data_dir, &part_path, segment_start == 0)?;
            let current_length = part
                .metadata()
                .map_err(|_| anyhow::anyhow!("model_download_store_io"))?
                .len();
            anyhow::ensure!(
                current_length == segment_start,
                "model_download_invalid_range"
            );
            part.seek(SeekFrom::Start(segment_start))
                .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
            let mut received = 0_u64;
            loop {
                let next = tokio::select! {
                    _ = cancellation.cancelled() => {
                        part.sync_data().map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
                        anyhow::bail!("model_download_cancelled");
                    },
                    result = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, response.chunk()) => {
                        match result {
                            Ok(Ok(chunk)) => chunk,
                            Ok(Err(_)) | Err(_) => {
                                part.sync_data().map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
                                anyhow::bail!("model_download_transport");
                            },
                        }
                    }
                };
                let Some(chunk) = next else { break };
                received = received
                    .checked_add(chunk.len() as u64)
                    .ok_or_else(|| anyhow::anyhow!("model_download_invalid_range"))?;
                if received > segment_bytes
                    || segment_start.saturating_add(received) > file.size_bytes
                {
                    self.remove_partial(&part_path, &metadata_path)?;
                    anyhow::bail!("model_download_invalid_range");
                }
                if part.write_all(&chunk).is_err() {
                    let _ = part.sync_data();
                    anyhow::bail!("model_download_store_io");
                }
            }
            part.sync_data()
                .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
            anyhow::ensure!(received == segment_bytes, "model_download_transport");
            offset = segment_start + received;
            partial = Some(metadata);
            if offset == file.size_bytes {
                self.verify_and_publish_partial(
                    &part_path,
                    &metadata_path,
                    artifact,
                    file,
                    cancellation,
                )
                .await?;
                return Ok(());
            }
        }
    }

    fn partial_metadata(
        &self,
        catalog: &VerifiedModelCatalog,
        model: &crate::model_catalog::CatalogModel,
        variant: &crate::model_catalog::ModelQuantization,
        file: &crate::model_catalog::ModelFile,
        etag: Option<String>,
    ) -> PartialMetadata {
        PartialMetadata {
            catalog_digest: catalog.digest().to_owned(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            quantization: variant.name.clone(),
            file_name: file.name.clone(),
            size_bytes: file.size_bytes,
            sha256: file.sha256.clone(),
            etag,
        }
    }

    fn write_partial_metadata(&self, path: &Path, metadata: &PartialMetadata) -> Result<()> {
        reject_store_path(&self.data_dir, path)?;
        addon::write_json_atomic(path, metadata)
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))
    }

    async fn verify_and_publish_partial(
        &self,
        part_path: &Path,
        metadata_path: &Path,
        artifact: &Path,
        file: &crate::model_catalog::ModelFile,
        cancellation: &DownloadCancellation,
    ) -> Result<()> {
        let (size, digest) =
            hash_file_cancellable(part_path.to_path_buf(), file.size_bytes, cancellation).await?;
        if size != file.size_bytes || digest != file.sha256 {
            self.remove_partial(part_path, metadata_path)?;
            anyhow::bail!("model_download_hash_mismatch");
        }
        self.ensure_artifact_parent(artifact)?;
        reject_store_path(&self.data_dir, artifact)?;
        fs::rename(part_path, artifact).map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
        oauth_common::set_owner_only(artifact)?;
        match fs::remove_file(metadata_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => anyhow::bail!("model_download_store_io"),
        }
        Ok(())
    }

    fn ensure_artifact_parent(&self, artifact: &Path) -> Result<()> {
        let parent = artifact
            .parent()
            .ok_or_else(|| anyhow::anyhow!("model_download_store_path_invalid"))?;
        let relative = parent
            .strip_prefix(self.artifacts_dir())
            .map_err(|_| anyhow::anyhow!("model_download_store_path_invalid"))?;
        let mut current = self.artifacts_dir();
        for component in relative.components() {
            let std::path::Component::Normal(segment) = component else {
                anyhow::bail!("model_download_store_path_invalid");
            };
            current.push(segment);
            ensure_private_directory(&self.data_dir, &current)?;
        }
        Ok(())
    }

    async fn send_with_redirects(
        &self,
        original_url: &Url,
        offset: u64,
        etag: Option<&str>,
        bearer_token: Option<&str>,
    ) -> Result<Response> {
        let mut current = original_url.clone();
        for redirect_count in 0..=MAX_REDIRECTS {
            let (client, request_url) = self.client_for_url(&current).await?;
            let mut request = client.get(request_url);
            if offset > 0 {
                request = request.header(header::RANGE, format!("bytes={offset}-"));
                if let Some(etag) = etag.filter(|etag| !etag.starts_with("W/")) {
                    request = request.header(header::IF_RANGE, etag);
                }
            }
            if let Some(token) = bearer_token
                && same_origin(original_url, &current)
            {
                let mut authorization =
                    header::HeaderValue::from_str(&format!("Bearer {token}"))
                        .map_err(|_| anyhow::anyhow!("model_download_authorization_invalid"))?;
                authorization.set_sensitive(true);
                request = request.header(header::AUTHORIZATION, authorization);
            }
            let response = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, request.send())
                .await
                .map_err(|_| anyhow::anyhow!("model_download_transport"))?
                .map_err(|_| anyhow::anyhow!("model_download_transport"))?;
            if !response.status().is_redirection() {
                return Ok(response);
            }
            if redirect_count == MAX_REDIRECTS {
                anyhow::bail!("model_download_redirect_invalid");
            }
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| anyhow::anyhow!("model_download_redirect_invalid"))?;
            if location.len() > MAX_URL_LENGTH {
                anyhow::bail!("model_download_redirect_invalid");
            }
            current = current
                .join(location)
                .map_err(|_| anyhow::anyhow!("model_download_redirect_invalid"))?;
            validate_redirect_url(&current)?;
        }
        anyhow::bail!("model_download_redirect_invalid")
    }

    async fn client_for_url(&self, url: &Url) -> Result<(Client, Url)> {
        #[cfg(test)]
        if let Some(origin) = &self.test_origin {
            let client = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .connect_timeout(CONNECT_TIMEOUT)
                .timeout(DOWNLOAD_DEADLINE)
                .build()
                .map_err(|_| anyhow::anyhow!("model_download_transport"))?;
            return Ok((client, origin.clone()));
        }

        let host = url
            .host_str()
            .ok_or_else(|| anyhow::anyhow!("model_download_unsafe_origin"))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| anyhow::anyhow!("model_download_unsafe_origin"))?;
        if let Some(proxy) = configured_proxy_host() {
            return Ok((client_with_proxy(url, proxy)?, url.clone()));
        }
        let addresses = if let Ok(address) = host.parse::<IpAddr>() {
            vec![SocketAddr::new(address, port)]
        } else {
            tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, port)))
                .await
                .map_err(|_| anyhow::anyhow!("model_download_unsafe_origin"))?
                .map_err(|_| anyhow::anyhow!("model_download_unsafe_origin"))?
                .collect::<Vec<_>>()
        };
        anyhow::ensure!(
            !addresses.is_empty() && addresses.iter().all(|address| is_public_ip(address.ip())),
            "model_download_unsafe_origin"
        );
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(DOWNLOAD_DEADLINE)
            .resolve_to_addrs(host, &addresses)
            .build()
            .map_err(|_| anyhow::anyhow!("model_download_transport"))?;
        Ok((client, url.clone()))
    }

    #[cfg(test)]
    fn with_test_origin(mut self, origin: reqwest::Url) -> Self {
        self.test_origin = Some(origin);
        self
    }
}

/// The host of the proxy that HTTPS requests are configured to use, if any. The
/// address can hold a password, so only its host leaves this function.
fn configured_proxy_host() -> Option<String> {
    let value = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))?;
    let url = if value.contains("://") {
        Url::parse(&value)
    } else {
        Url::parse(&format!("http://{value}"))
    };
    Some(url.ok()?.host_str()?.to_owned())
}

/// A client that reaches `url` through the configured proxy, or directly when
/// `NO_PROXY` names its host. The proxy looks the host up itself, so only an
/// address written in the URL can be checked for it. Every host reached
/// directly must still be public.
fn client_with_proxy(url: &Url, proxy: String) -> Result<Client> {
    let host = url.host_str().unwrap_or_default();
    let public = host
        .trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .map_or(host != "localhost", is_public_ip);
    anyhow::ensure!(
        public && !host.eq_ignore_ascii_case(&proxy),
        "model_download_unsafe_origin"
    );
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_DEADLINE)
        .dns_resolver(PublicHosts { proxy })
        .build()
        .map_err(|_| anyhow::anyhow!("model_download_transport"))
}

/// Finds only public addresses, except for the proxy, which is usually inside
/// the person's own network.
struct PublicHosts {
    proxy: String,
}

impl reqwest::dns::Resolve for PublicHosts {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let is_proxy = name.as_str().eq_ignore_ascii_case(&self.proxy);
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .collect::<Vec<_>>();
            if !is_proxy && !addresses.iter().all(|address| is_public_ip(address.ip())) {
                return Err("model_download_unsafe_origin".into());
            }
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn ensure_private_directory(data_dir: &Path, path: &Path) -> Result<()> {
    create_private_directory(data_dir, path)?;
    oauth_common::set_directory_owner_only(path)?;
    Ok(())
}

fn create_private_directory(data_dir: &Path, path: &Path) -> Result<()> {
    reject_store_path(data_dir, path)?;
    #[cfg(unix)]
    let result = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let result = fs::create_dir(path);
    match result {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => anyhow::bail!("model_download_store_io"),
    }
    let metadata =
        fs::symlink_metadata(path).map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
    anyhow::ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "model_download_store_path_invalid"
    );
    Ok(())
}

fn reject_store_path(data_dir: &Path, path: &Path) -> Result<()> {
    anyhow::ensure!(
        path.starts_with(data_dir),
        "model_download_store_path_invalid"
    );
    oauth_common::reject_symlink_components(path)
        .map_err(|_| anyhow::anyhow!("model_download_store_path_invalid"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IntegrityFileOutcome {
    Verified(u64),
    ArtifactMissing(u64),
    HashMismatch(u64),
    SizeMismatch(u64),
    TimedOut(u64),
    Cancelled(u64),
    IoUnknown(u64),
}

#[derive(Clone, Copy)]
struct ModelIntegrityReportContext<'a> {
    model: Option<&'a crate::model_catalog::CatalogModel>,
    quantization: Option<&'a str>,
    platform: ModelPlatform,
    byte_budget: u64,
    files_total: usize,
}

impl ModelIntegrityReportContext<'_> {
    fn report(
        self,
        code: ModelIntegrityCode,
        bytes_inspected: u64,
        files_checked: usize,
    ) -> ModelIntegrityReport {
        ModelIntegrityReport {
            code,
            model_id: self.model.map(|model| model.id.clone()),
            source_revision: self.model.map(|model| model.source_revision.clone()),
            quantization: self.quantization.map(str::to_owned),
            platform: self.platform,
            bytes_inspected,
            byte_budget: self.byte_budget,
            files_checked,
            files_total: self.files_total,
        }
    }
}

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

fn open_regular_readonly(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(std::io::Error::other("path is not a regular file"));
    }
    Ok(file)
}

fn inspect_integrity_file(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
    cancellation: &AtomicBool,
    deadline: Instant,
) -> IntegrityFileOutcome {
    inspect_integrity_file_with_chunk_hook(
        path,
        expected_size,
        expected_sha256,
        cancellation,
        deadline,
        || {},
    )
}

fn inspect_integrity_file_with_chunk_hook(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
    cancellation: &AtomicBool,
    deadline: Instant,
    mut after_chunk: impl FnMut(),
) -> IntegrityFileOutcome {
    if cancellation.load(Ordering::SeqCst) {
        return IntegrityFileOutcome::Cancelled(0);
    }
    if Instant::now() >= deadline {
        return IntegrityFileOutcome::TimedOut(0);
    }
    let mut file = match open_regular_readonly(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return IntegrityFileOutcome::ArtifactMissing(0);
        }
        Err(_) => return IntegrityFileOutcome::IoUnknown(0),
    };
    let initial_length = match file.metadata() {
        Ok(metadata) => metadata.len(),
        Err(_) => return IntegrityFileOutcome::IoUnknown(0),
    };
    if initial_length != expected_size {
        return IntegrityFileOutcome::SizeMismatch(0);
    }

    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut bytes_inspected = 0_u64;
    while bytes_inspected < expected_size {
        if cancellation.load(Ordering::SeqCst) {
            return IntegrityFileOutcome::Cancelled(bytes_inspected);
        }
        if Instant::now() >= deadline {
            return IntegrityFileOutcome::TimedOut(bytes_inspected);
        }
        let remaining = expected_size - bytes_inspected;
        let read_length = usize::try_from(remaining.min(buffer.len() as u64))
            .expect("bounded integrity read length");
        let count = match file.read(&mut buffer[..read_length]) {
            Ok(0) => return IntegrityFileOutcome::SizeMismatch(bytes_inspected),
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return IntegrityFileOutcome::IoUnknown(bytes_inspected),
        };
        bytes_inspected = match bytes_inspected.checked_add(count as u64) {
            Some(total) => total,
            None => return IntegrityFileOutcome::SizeMismatch(bytes_inspected),
        };
        sha2::Digest::update(&mut hasher, &buffer[..count]);
        after_chunk();
    }
    if cancellation.load(Ordering::SeqCst) {
        return IntegrityFileOutcome::Cancelled(bytes_inspected);
    }
    if Instant::now() >= deadline {
        return IntegrityFileOutcome::TimedOut(bytes_inspected);
    }
    match file.metadata() {
        Ok(metadata) if metadata.len() == expected_size => {}
        Ok(_) => return IntegrityFileOutcome::SizeMismatch(bytes_inspected),
        Err(_) => return IntegrityFileOutcome::IoUnknown(bytes_inspected),
    }
    let digest = sha2::Digest::finalize(hasher)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if digest == expected_sha256 {
        IntegrityFileOutcome::Verified(bytes_inspected)
    } else {
        IntegrityFileOutcome::HashMismatch(bytes_inspected)
    }
}

fn find_model<'a>(
    catalog: &'a VerifiedModelCatalog,
    model_id: &str,
) -> Result<&'a crate::model_catalog::CatalogModel> {
    catalog
        .catalog()
        .models
        .iter()
        .find(|model| model.id == model_id)
        .ok_or_else(|| anyhow::anyhow!("model_download_model_not_found"))
}

fn find_quantization<'a>(
    model: &'a crate::model_catalog::CatalogModel,
    quantization: &str,
) -> Result<&'a crate::model_catalog::ModelQuantization> {
    model
        .quantizations
        .iter()
        .find(|variant| variant.name == quantization)
        .ok_or_else(|| anyhow::anyhow!("model_download_quantization_not_found"))
}

fn matching_acceptance<'a>(
    state: &'a StoreState,
    catalog: &VerifiedModelCatalog,
    model: &crate::model_catalog::CatalogModel,
) -> Option<&'a LicenseAcceptance> {
    state.acceptances.iter().find(|acceptance| {
        acceptance.catalog_digest == catalog.digest()
            && acceptance.model_id == model.id
            && acceptance.source_revision == model.source_revision
            && acceptance.license_id == model.license.id
            && acceptance.license_url == model.license.url
    })
}

fn matching_receipt<'a>(
    state: &'a StoreState,
    catalog: &VerifiedModelCatalog,
    model: &crate::model_catalog::CatalogModel,
    quantization: &str,
    platform: ModelPlatform,
) -> Option<&'a InstalledReceipt> {
    state.receipts.iter().find(|receipt| {
        receipt.catalog_digest == catalog.digest()
            && receipt.model_id == model.id
            && receipt.source_revision == model.source_revision
            && receipt.quantization == quantization
            && receipt.platform == platform
    })
}

fn trim_state(state: &mut StoreState) {
    if state.acceptances.len() > MAX_ACCEPTANCES {
        let excess = state.acceptances.len() - MAX_ACCEPTANCES;
        state.acceptances.drain(..excess);
    }
    if state.receipts.len() > MAX_RECEIPTS {
        let excess = state.receipts.len() - MAX_RECEIPTS;
        state.receipts.drain(..excess);
    }
    if state.audit.len() > MAX_AUDIT_EVENTS {
        let excess = state.audit.len() - MAX_AUDIT_EVENTS;
        state.audit.drain(..excess);
    }
}

fn record_download_failure(
    state: &mut StoreState,
    catalog: &VerifiedModelCatalog,
    model: &crate::model_catalog::CatalogModel,
    quantization: &str,
    error: &anyhow::Error,
) -> Result<()> {
    let text = error.to_string();
    let reason = match text.as_str() {
        "model_download_license_not_accepted" => "license_not_accepted",
        "model_download_disk_space" => "insufficient_disk_space",
        "model_download_cancelled" => "cancelled",
        "model_download_hash_mismatch" => "hash_mismatch",
        "model_download_invalid_range" => "invalid_range",
        "model_download_http_status" => "http_status",
        "model_download_redirect_invalid" => "redirect_invalid",
        "model_download_unsafe_origin" => "unsafe_origin",
        "model_download_transport" => "transport",
        "model_download_store_path_invalid" => "unsafe_store_path",
        _ => "download_failed",
    };
    state.audit.push(AuditEvent {
        action: "download_failed".into(),
        catalog_digest: catalog.digest().to_owned(),
        model_id: model.id.clone(),
        source_revision: model.source_revision.clone(),
        quantization: Some(quantization.to_owned()),
        reason: Some(reason.into()),
        occurred_at_unix_ms: now_unix_ms()?,
    });
    trim_state(state);
    Ok(())
}

fn record_verification_failure(
    state: &mut StoreState,
    catalog: &VerifiedModelCatalog,
    model: &crate::model_catalog::CatalogModel,
    quantization: &str,
    error: &anyhow::Error,
) -> Result<()> {
    let reason = match error.to_string().as_str() {
        "model_download_license_not_accepted" => "license_not_accepted",
        "model_download_receipt_missing" => "receipt_missing",
        "model_download_artifact_integrity" => "artifact_integrity",
        "model_download_store_path_invalid" => "unsafe_store_path",
        "model_download_cancelled" => "cancelled",
        _ => "verification_failed",
    };
    state.audit.push(AuditEvent {
        action: "verification_failed".into(),
        catalog_digest: catalog.digest().to_owned(),
        model_id: model.id.clone(),
        source_revision: model.source_revision.clone(),
        quantization: Some(quantization.to_owned()),
        reason: Some(reason.into()),
        occurred_at_unix_ms: now_unix_ms()?,
    });
    trim_state(state);
    Ok(())
}

fn validate_bearer_token(token: Option<&str>) -> Result<()> {
    if let Some(token) = token {
        anyhow::ensure!(
            !token.is_empty()
                && token.len() <= 8192
                && !token.bytes().any(|byte| byte.is_ascii_control()),
            "model_download_authorization_invalid"
        );
    }
    Ok(())
}

fn validate_relative_artifact_path(value: &str) -> Result<()> {
    anyhow::ensure!(
        !value.is_empty() && value.len() <= 512,
        "model_download_store_path_invalid"
    );
    let segments = value.split('/').collect::<Vec<_>>();
    anyhow::ensure!(segments.len() <= 16, "model_download_store_path_invalid");
    for segment in segments {
        anyhow::ensure!(
            !segment.is_empty()
                && segment.len() <= 128
                && segment != "."
                && segment != ".."
                && !segment.ends_with('.')
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte)),
            "model_download_store_path_invalid"
        );
        let basename = segment
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        anyhow::ensure!(
            !matches!(basename.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !["COM", "LPT"].iter().any(|prefix| {
                    basename.len() == 4
                        && basename.starts_with(prefix)
                        && matches!(basename.as_bytes()[3], b'1'..=b'9')
                }),
            "model_download_store_path_invalid"
        );
    }
    Ok(())
}

fn validate_source_url(value: &str) -> Result<Url> {
    anyhow::ensure!(
        !value.is_empty() && value.len() <= MAX_URL_LENGTH,
        "model_download_unsafe_origin"
    );
    let url = Url::parse(value).map_err(|_| anyhow::anyhow!("model_download_unsafe_origin"))?;
    anyhow::ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "model_download_unsafe_origin"
    );
    Ok(url)
}

fn validate_redirect_url(url: &Url) -> Result<()> {
    anyhow::ensure!(
        url.as_str().len() <= MAX_URL_LENGTH
            && url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "model_download_redirect_invalid"
    );
    Ok(())
}

fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str().is_some_and(|host| {
            right
                .host_str()
                .is_some_and(|other| host.eq_ignore_ascii_case(other))
        })
        && left.port_or_known_default() == right.port_or_known_default()
}

fn response_etag(response: &Response) -> Result<Option<String>> {
    let Some(value) = response.headers().get(header::ETAG) else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| anyhow::anyhow!("model_download_invalid_range"))?;
    anyhow::ensure!(valid_etag(value), "model_download_invalid_range");
    Ok(Some(value.to_owned()))
}

fn valid_etag(value: &str) -> bool {
    if value.len() < 2
        || value.len() > MAX_ETAG_LENGTH
        || value.bytes().any(|byte| byte.is_ascii_control())
    {
        return false;
    }
    let tag = value.strip_prefix("W/").unwrap_or(value);
    tag.starts_with('"')
        && tag.ends_with('"')
        && tag.len() >= 2
        && !tag[1..tag.len() - 1].contains('"')
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.parse().ok()?;
    let end = end.parse().ok()?;
    let total = total.parse().ok()?;
    (end >= start && total > 0).then_some((start, end, total))
}

fn safe_file_exists(data_dir: &Path, path: &Path) -> Result<bool> {
    reject_store_path(data_dir, path)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            anyhow::ensure!(
                !metadata.file_type().is_symlink() && metadata.is_file(),
                "model_download_store_path_invalid"
            );
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => anyhow::bail!("model_download_store_io"),
    }
}

fn read_small_json<T: for<'de> Deserialize<'de>>(path: &Path, maximum: u64) -> Result<T> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
    oauth_common::ensure_owner_only(
        &file
            .metadata()
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))?,
        "model download metadata",
    )?;
    let mut bytes = Vec::new();
    file.take(maximum + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
    anyhow::ensure!(
        bytes.len() as u64 <= maximum,
        "model_download_state_too_large"
    );
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("model_download_state_invalid"))
}

fn open_partial(data_dir: &Path, path: &Path, truncate: bool) -> Result<File> {
    reject_store_path(data_dir, path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|_| anyhow::anyhow!("model_download_store_path_invalid"))?;
    oauth_common::set_owner_only(path)?;
    if truncate {
        file.set_len(0)
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
    }
    Ok(file)
}

async fn hash_file_cancellable(
    path: PathBuf,
    maximum_bytes: u64,
    cancellation: &DownloadCancellation,
) -> Result<(u64, String)> {
    let flag = Arc::clone(&cancellation.flag);
    tokio::task::spawn_blocking(move || {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options
            .open(path)
            .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
        let mut hasher = sha2::Sha256::new();
        let mut buffer = vec![0_u8; 1024 * 1024];
        let mut total = 0_u64;
        loop {
            if flag.load(Ordering::SeqCst) {
                anyhow::bail!("model_download_cancelled");
            }
            let count = file
                .read(&mut buffer)
                .map_err(|_| anyhow::anyhow!("model_download_store_io"))?;
            if count == 0 {
                break;
            }
            total = total.saturating_add(count as u64);
            if total > maximum_bytes {
                return Ok((total, String::new()));
            }
            sha2::Digest::update(&mut hasher, &buffer[..count]);
        }
        let digest = sha2::Digest::finalize(hasher)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok((total, digest))
    })
    .await
    .map_err(|_| anyhow::anyhow!("model_download_store_io"))?
}

fn is_public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_broadcast()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && octets[0] != 0
                && octets[0] < 224
                && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
                && !(octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                && !(octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
                && !(octets[0] == 192 && octets[1] == 88 && octets[2] == 99)
                && !(octets[0] == 198 && (18..=19).contains(&octets[1]))
                && !(octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
                && !(octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            (segments[0] & 0xe000) == 0x2000
                && !ip.is_loopback()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && !(segments[0] == 0x2001 && segments[1] <= 0x01ff)
                && !(segments[0] == 0x2001 && (0x0010..=0x001f).contains(&segments[1]))
                && !(segments[0] == 0x2001 && (0x0020..=0x002f).contains(&segments[1]))
                && !(segments[0] == 0x2001 && segments[1] == 0x0db8)
                && segments[0] != 0x2002
                && !(segments[0] == 0x3fff && (segments[1] & 0xf000) == 0)
        }
    }
}

fn is_lock_contention(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error
            .raw_os_error()
            .is_some_and(|code| Some(code) == fs2::lock_contended_error().raw_os_error())
}

fn now_unix_ms() -> Result<u64> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| anyhow::anyhow!("model_download_clock_invalid"))?;
    u64::try_from(duration.as_millis()).map_err(|_| anyhow::anyhow!("model_download_clock_invalid"))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        fs::{self, OpenOptions},
        io::{Read, Seek, SeekFrom},
        path::Path,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
    use ed25519_dalek::SigningKey;
    use tempfile::tempdir;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        task::JoinHandle,
    };

    use crate::{
        addon::AddonSigningKeyConfig,
        model_catalog::{
            ModelCatalog, ModelPlatform, SignedModelCatalog, sign_model_catalog,
            verify_signed_model_catalog,
        },
        util::sha256_hex,
    };

    #[test]
    fn native_lock_contention_has_a_stable_busy_classification() {
        assert!(super::is_lock_contention(&fs2::lock_contended_error()));
        assert!(super::is_lock_contention(&std::io::Error::from(
            std::io::ErrorKind::WouldBlock
        )));
        assert!(!super::is_lock_contention(&std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )));
    }

    #[test]
    fn partial_progress_observes_growth_after_capturing_a_directory_entry() {
        use std::io::Write;
        let root = tempdir().unwrap();
        let path = root.path().join("synthetic.part");
        let mut writer = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        let entry = fs::read_dir(root.path()).unwrap().next().unwrap().unwrap();
        assert_eq!(entry.metadata().unwrap().len(), 0);
        writer.write_all(b"he").unwrap();
        writer.sync_data().unwrap();
        assert_eq!(partial_entry_length(&entry).unwrap(), 2);
    }

    use super::{
        DownloadCancellation, IntegrityFileOutcome, ModelDownloadStore, ModelIntegrityBudget,
        ModelIntegrityCode, inspect_integrity_file_with_chunk_hook,
    };

    const SYNTHETIC_CATALOG: &str =
        include_str!("../../../tests/fixtures/model-catalog-v1.synthetic.json");
    const MODEL_ID: &str = "Synthetic/Embed-Small";
    const QUANTIZATION: &str = "q4_k_m";
    const LICENSE_REQUIRED: &str = "Synthetic-License-1.0";
    const MODEL_REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
    const MODEL_BYTES: &[u8] = b"hello";
    fn fixture_ledger_path() -> &'static Path {
        static PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        PATH.get_or_init(|| {
            tempfile::Builder::new()
                .prefix("cortana-model-download-ledger-")
                .tempdir()
                .expect("create private fixture ledger directory")
                .keep()
                .join("servers.json")
        })
    }

    fn verified_catalog() -> crate::model_catalog::VerifiedModelCatalog {
        verified_catalog_with_acceptance(true)
    }

    fn verified_catalog_with_acceptance(
        requires_acceptance: bool,
    ) -> crate::model_catalog::VerifiedModelCatalog {
        verified_catalog_with_context(requires_acceptance, 8192)
    }

    fn verified_catalog_with_context(
        requires_acceptance: bool,
        max_tokens: usize,
    ) -> crate::model_catalog::VerifiedModelCatalog {
        let mut catalog: ModelCatalog =
            serde_json::from_str(SYNTHETIC_CATALOG).expect("synthetic catalog parses");
        catalog.models[0].license.requires_acceptance = requires_acceptance;
        catalog.models[0].max_tokens = max_tokens;
        let file = &mut catalog.models[0].quantizations[0].files[0];
        file.size_bytes = MODEL_BYTES.len() as u64;
        file.sha256 = sha256_hex(MODEL_BYTES);
        catalog.models[0].quantizations[0].size_bytes = MODEL_BYTES.len() as u64;

        let mut seed = [0_u8; 32];
        getrandom::fill(&mut seed).expect("ephemeral test signing key");
        let key = SigningKey::from_bytes(&seed);
        let config = AddonSigningKeyConfig {
            key_id: "synthetic-model-download-key".into(),
            public_key: BASE64.encode(key.verifying_key().to_bytes()),
        };
        let signed: SignedModelCatalog =
            sign_model_catalog(catalog, &config, &key).expect("sign test catalog");
        verify_signed_model_catalog(&signed, &[config.trusted_key().unwrap()])
            .expect("verified catalog")
    }

    fn platform() -> ModelPlatform {
        ModelPlatform {
            os: crate::model_catalog::ModelOperatingSystem::Linux,
            architecture: crate::model_catalog::ModelArchitecture::X86_64,
        }
    }

    fn integrity_fixture(
        directory: &Path,
        include_receipt: bool,
        include_artifact: bool,
    ) -> (
        ModelDownloadStore,
        crate::model_catalog::VerifiedModelCatalog,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let store = ModelDownloadStore::open(directory, 0).expect("open synthetic store");
        let catalog = verified_catalog();
        let model = super::find_model(&catalog, MODEL_ID).expect("synthetic model");
        let variant =
            super::find_quantization(model, QUANTIZATION).expect("synthetic quantization");
        let artifact = store
            .artifact_path(model, variant, &variant.files[0])
            .expect("synthetic artifact path");
        let state_path = store.state_dir().join(super::STATE_FILE);
        drop(store.lock_store().expect("initialize synthetic store lock"));
        let state = super::StoreState {
            version: super::STATE_VERSION,
            acceptances: vec![super::LicenseAcceptance {
                catalog_digest: catalog.digest().to_owned(),
                model_id: model.id.clone(),
                source_revision: model.source_revision.clone(),
                license_id: model.license.id.clone(),
                license_url: model.license.url.clone(),
                accepted_at_unix_ms: 1,
            }],
            receipts: if include_receipt {
                vec![super::InstalledReceipt {
                    catalog_digest: catalog.digest().to_owned(),
                    model_id: model.id.clone(),
                    source_revision: model.source_revision.clone(),
                    quantization: variant.name.clone(),
                    platform: platform(),
                    installed_at_unix_ms: 2,
                }]
            } else {
                Vec::new()
            },
            audit: Vec::new(),
        };
        store
            .write_state(&state)
            .expect("write synthetic receipt state");
        if include_artifact {
            fs::create_dir_all(artifact.parent().expect("artifact parent"))
                .expect("create synthetic artifact directory");
            fs::write(&artifact, MODEL_BYTES).expect("write synthetic artifact");
        }
        (store, catalog, artifact, state_path)
    }

    #[derive(Clone)]
    struct FixtureReply {
        status: &'static str,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
        stall_after: Option<usize>,
    }

    impl FixtureReply {
        fn ok(body: &[u8]) -> Self {
            Self {
                status: "200 OK",
                headers: Vec::new(),
                body: body.to_vec(),
                stall_after: None,
            }
        }
    }

    #[derive(Clone, Debug, Default)]
    struct CapturedRequest {
        authorization: Option<String>,
        range: Option<String>,
        if_range: Option<String>,
    }

    struct FixtureServer {
        address: std::net::SocketAddr,
        ledger_id: usize,
        task: JoinHandle<()>,
        requests: Arc<Mutex<Vec<CapturedRequest>>>,
    }

    impl FixtureServer {
        async fn start(name: &str, replies: Vec<FixtureReply>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind cfg(test) loopback listener");
            let address = listener.local_addr().expect("loopback address");
            let ledger_id = record_fixture_server(name, address.port(), "prepared");
            let requests = Arc::new(Mutex::new(Vec::new()));
            let captured = Arc::clone(&requests);
            let mut replies = VecDeque::from(replies);
            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        return;
                    };
                    let request = read_request(&mut stream).await;
                    captured.lock().unwrap().push(request);
                    let Some(reply) = replies.pop_front() else {
                        let _ = write_reply(&mut stream, FixtureReply::ok(b""), None).await;
                        continue;
                    };
                    if write_reply(&mut stream, reply.clone(), reply.stall_after)
                        .await
                        .is_err()
                    {
                        continue;
                    }
                }
            });
            update_fixture_server(ledger_id, "running");
            Self {
                address,
                ledger_id,
                task,
                requests,
            }
        }

        fn origin(&self) -> reqwest::Url {
            format!("http://{}:{}", self.address.ip(), self.address.port())
                .parse()
                .expect("test origin URL")
        }

        fn requests(&self) -> Vec<CapturedRequest> {
            self.requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }

        async fn stop(self) {
            self.task.abort();
            if let Err(error) = self.task.await {
                assert!(error.is_cancelled(), "fixture server failed: {error}");
            }
            update_fixture_server(self.ledger_id, "stopped_task_joined");
        }
    }

    async fn read_request(stream: &mut TcpStream) -> CapturedRequest {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") && bytes.len() < 32 * 1024 {
            let Ok(count) = stream.read(&mut buffer).await else {
                break;
            };
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
        let headers = String::from_utf8_lossy(&bytes);
        let mut captured = CapturedRequest::default();
        for line in headers.lines().skip(1) {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim().to_owned();
            match name.to_ascii_lowercase().as_str() {
                "authorization" => captured.authorization = Some(value),
                "range" => captured.range = Some(value),
                "if-range" => captured.if_range = Some(value),
                _ => {}
            }
        }
        captured
    }

    fn partial_entry_length(entry: &fs::DirEntry) -> std::io::Result<u64> {
        super::open_regular_readonly(&entry.path())?
            .metadata()
            .map(|metadata| metadata.len())
    }

    async fn wait_for_partial(directory: &Path, minimum_length: u64) -> bool {
        let partials = directory.join("models/.cortana-state/partials");
        for _ in 0..250 {
            if let Ok(entries) = fs::read_dir(&partials) {
                for entry in entries.flatten() {
                    if entry
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == "part")
                        && partial_entry_length(&entry).is_ok_and(|length| length >= minimum_length)
                    {
                        return true;
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    async fn interrupt_after_two_bytes(
        directory: &Path,
        store: &ModelDownloadStore,
        catalog: &crate::model_catalog::VerifiedModelCatalog,
        scenario: &str,
    ) {
        let server = FixtureServer::start(
            scenario,
            vec![FixtureReply {
                headers: vec![("ETag", "\"synthetic-v1\"".into())],
                body: MODEL_BYTES.to_vec(),
                status: "200 OK",
                stall_after: Some(2),
            }],
        )
        .await;
        let store = store.clone().with_test_origin(server.origin());
        let cancellation = DownloadCancellation::new();
        let cancel_handle = cancellation.clone();
        let catalog = catalog.clone();
        let download = tokio::spawn(async move {
            store
                .download(
                    &catalog,
                    MODEL_ID,
                    QUANTIZATION,
                    platform(),
                    &cancellation,
                    None,
                )
                .await
        });
        let preserved_prefix = wait_for_partial(directory, 2).await;
        cancel_handle.cancel();
        let result = download.await.expect("download task joins");
        server.stop().await;
        assert!(
            preserved_prefix,
            "the streamed prefix should reach the partial file"
        );
        assert!(
            result
                .expect_err("cancellation should interrupt the transfer")
                .to_string()
                .contains("model_download_cancelled")
        );
    }

    async fn write_reply(
        stream: &mut TcpStream,
        reply: FixtureReply,
        stall_after: Option<usize>,
    ) -> std::io::Result<()> {
        let mut response = format!(
            "HTTP/1.1 {}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n",
            reply.status,
            reply.body.len()
        );
        for (name, value) in &reply.headers {
            response.push_str(name);
            response.push_str(": ");
            response.push_str(value);
            response.push_str("\r\n");
        }
        response.push_str("\r\n");
        stream.write_all(response.as_bytes()).await?;
        let prefix = stall_after
            .unwrap_or(reply.body.len())
            .min(reply.body.len());
        stream.write_all(&reply.body[..prefix]).await?;
        stream.flush().await?;
        if stall_after.is_some() {
            std::future::pending::<()>().await;
        }
        stream.write_all(&reply.body[prefix..]).await?;
        stream.flush().await
    }

    fn record_fixture_server(name: &str, port: u16, state: &str) -> usize {
        mutate_fixture_ledger(|records| {
            let id = records.len();
            records.push(serde_json::json!({
                "scenario": name,
                "pid": std::process::id(),
                "port": port,
                "working_directory": std::env::current_dir().unwrap().display().to_string(),
                "owner": "model_download unit test",
                "kind": "in_process_loopback_fixture",
                "state": state,
            }));
            id
        })
    }

    fn update_fixture_server(id: usize, state: &str) {
        mutate_fixture_ledger(|records| {
            records[id]["state"] = serde_json::Value::String(state.to_owned());
            id
        });
    }

    fn mutate_fixture_ledger<T>(mutate: impl FnOnce(&mut Vec<serde_json::Value>) -> T) -> T {
        let path = fixture_ledger_path();
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options.open(path).expect("open fixture server ledger");
        fs2::FileExt::lock_exclusive(&file).expect("lock fixture server ledger");
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)
            .expect("read fixture ledger");
        let mut records: Vec<serde_json::Value> = if contents.is_empty() {
            Vec::new()
        } else {
            serde_json::from_slice(&contents).expect("fixture ledger entries")
        };
        let result = mutate(&mut records);
        file.set_len(0).expect("truncate fixture ledger");
        file.seek(SeekFrom::Start(0))
            .expect("rewind fixture ledger");
        serde_json::to_writer_pretty(&mut file, &records).expect("write fixture ledger");
        file.sync_all().expect("sync fixture ledger");
        fs2::FileExt::unlock(&file).expect("unlock fixture ledger");
        result
    }

    #[test]
    fn open_plan_and_status_do_not_create_store_paths() {
        let directory = tempdir().unwrap();
        let models_directory = directory.path().join("models");
        let store = ModelDownloadStore::open(directory.path(), 0).expect("open model store");
        let catalog = verified_catalog();

        let plan = store
            .plan(&catalog, MODEL_ID, QUANTIZATION, platform())
            .expect("plan from verified catalog");
        assert!(plan.requires_license_acceptance);
        assert!(!plan.license_accepted);
        assert_eq!(plan.size_bytes, MODEL_BYTES.len() as u64);
        assert!(!plan.installed);

        let status = store.status(&catalog, MODEL_ID).expect("read model status");
        assert_eq!(status.license_id, LICENSE_REQUIRED);
        assert_eq!(status.source_revision, MODEL_REVISION);
        assert!(status.license_accepted_at_unix_ms.is_none());
        assert!(!status.quantizations[0].installed);
        assert!(!store.state_dir().join("catalogs").exists());
        assert!(!models_directory.exists());
    }

    #[test]
    fn receipt_reads_observe_cancellation_between_chunks() {
        let directory = tempdir().unwrap();
        let (store, _, _, state_path) = integrity_fixture(directory.path(), true, true);
        let mut bytes = fs::read(&state_path).unwrap();
        bytes.extend(vec![b' '; 128 * 1024]);
        fs::write(&state_path, bytes).unwrap();
        let mut checks = 0;
        let result = store.read_state_checked(|| {
            checks += 1;
            anyhow::ensure!(checks < 3, "synthetic cancellation");
            Ok(())
        });
        assert!(
            result.is_err(),
            "cancellation must interrupt the receipt read"
        );
        assert_eq!(checks, 3);
    }

    #[tokio::test]
    async fn bounded_integrity_probe_does_not_classify_an_active_writer_as_corruption() {
        let directory = tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let (store, catalog, artifact, state_path) = integrity_fixture(&root, true, true);
        let writer = store.lock_store().unwrap();
        fs::write(&artifact, b"jello").unwrap();
        let state_before = fs::read(&state_path).unwrap();
        let budget = ModelIntegrityBudget {
            max_bytes: 1024,
            max_duration: Duration::from_secs(2),
        };
        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                budget,
                &DownloadCancellation::new(),
            )
            .await;
        assert_eq!(report.code, ModelIntegrityCode::IoUnknown);
        assert_eq!(report.bytes_inspected, 0);
        assert_eq!(report.files_checked, 0);
        assert_eq!(fs::read(&state_path).unwrap(), state_before);
        assert_eq!(fs::read(&artifact).unwrap(), b"jello");
        drop(writer);
        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                budget,
                &DownloadCancellation::new(),
            )
            .await;
        assert_eq!(report.code, ModelIntegrityCode::HashMismatch);
    }

    #[tokio::test]
    async fn bounded_integrity_probe_verifies_synthetic_artifact_without_writes() {
        let directory = tempdir().expect("temporary directory");
        let (store, catalog, artifact, state_path) =
            integrity_fixture(directory.path(), true, true);
        let artifact_bytes = fs::read(&artifact).expect("artifact bytes");
        let artifact_modified = fs::metadata(&artifact)
            .expect("artifact metadata")
            .modified()
            .expect("artifact modification time");
        let state_bytes = fs::read(&state_path).expect("state bytes");
        let state_modified = fs::metadata(&state_path)
            .expect("state metadata")
            .modified()
            .expect("state modification time");

        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: MODEL_BYTES.len() as u64,
                    max_duration: Duration::from_secs(2),
                },
                &DownloadCancellation::new(),
            )
            .await;

        assert_eq!(report.code, ModelIntegrityCode::Verified);
        assert_eq!(report.model_id.as_deref(), Some(MODEL_ID));
        assert_eq!(report.source_revision.as_deref(), Some(MODEL_REVISION));
        assert_eq!(report.quantization.as_deref(), Some(QUANTIZATION));
        assert_eq!(report.bytes_inspected, MODEL_BYTES.len() as u64);
        assert_eq!(report.files_checked, 1);
        assert_eq!(
            fs::read(&artifact).expect("artifact remains"),
            artifact_bytes
        );
        assert_eq!(
            fs::metadata(&artifact)
                .expect("artifact metadata after probe")
                .modified()
                .expect("artifact modification time after probe"),
            artifact_modified
        );
        assert_eq!(fs::read(&state_path).expect("state remains"), state_bytes);
        assert_eq!(
            fs::metadata(&state_path)
                .expect("state metadata after probe")
                .modified()
                .expect("state modification time after probe"),
            state_modified
        );
    }

    #[tokio::test]
    async fn bounded_integrity_probe_detects_same_size_tampering_without_repair() {
        let directory = tempdir().expect("temporary directory");
        let (store, catalog, artifact, state_path) =
            integrity_fixture(directory.path(), true, true);
        fs::write(&artifact, b"jello").expect("same-size tamper");
        let artifact_bytes = fs::read(&artifact).expect("tampered bytes");
        let artifact_modified = fs::metadata(&artifact)
            .expect("artifact metadata")
            .modified()
            .expect("artifact modification time");
        let state_bytes = fs::read(&state_path).expect("state bytes");
        let state_modified = fs::metadata(&state_path)
            .expect("state metadata")
            .modified()
            .expect("state modification time");

        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: MODEL_BYTES.len() as u64,
                    max_duration: Duration::from_secs(2),
                },
                &DownloadCancellation::new(),
            )
            .await;

        assert_eq!(report.code, ModelIntegrityCode::HashMismatch);
        assert_eq!(report.bytes_inspected, MODEL_BYTES.len() as u64);
        assert_eq!(fs::read(&artifact).expect("tamper remains"), artifact_bytes);
        assert_eq!(
            fs::metadata(&artifact)
                .expect("artifact metadata after probe")
                .modified()
                .expect("artifact modification time after probe"),
            artifact_modified
        );
        assert_eq!(fs::read(&state_path).expect("state remains"), state_bytes);
        assert_eq!(
            fs::metadata(&state_path)
                .expect("state metadata after probe")
                .modified()
                .expect("state modification time after probe"),
            state_modified
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_integrity_probe_does_not_follow_symlinked_artifact() {
        use std::os::unix::fs::symlink;

        let directory = tempdir().expect("temporary directory");
        let outside = tempdir().expect("outside fixture directory");
        let (store, catalog, artifact, state_path) =
            integrity_fixture(directory.path(), true, true);
        let outside_file = outside.path().join("synthetic.weights");
        fs::write(&outside_file, MODEL_BYTES).expect("outside fixture bytes");
        fs::remove_file(&artifact).expect("remove in-store artifact");
        symlink(&outside_file, &artifact).expect("create artifact symlink");
        let outside_bytes = fs::read(&outside_file).expect("outside bytes");
        let state_bytes = fs::read(&state_path).expect("state bytes");

        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: 1024,
                    max_duration: Duration::from_secs(2),
                },
                &DownloadCancellation::new(),
            )
            .await;

        assert_eq!(report.code, ModelIntegrityCode::IoUnknown);
        assert_eq!(report.bytes_inspected, 0);
        assert_eq!(
            fs::read(&outside_file).expect("outside bytes unchanged"),
            outside_bytes
        );
        assert_eq!(fs::read(state_path).expect("state unchanged"), state_bytes);
    }

    #[tokio::test]
    async fn bounded_integrity_probe_reports_size_mismatch_without_repair() {
        let directory = tempdir().expect("temporary directory");
        let (store, catalog, artifact, state_path) =
            integrity_fixture(directory.path(), true, true);
        fs::write(&artifact, b"hello!").expect("size tamper");
        let artifact_bytes = fs::read(&artifact).expect("tampered artifact bytes");
        let artifact_modified = fs::metadata(&artifact)
            .expect("artifact metadata")
            .modified()
            .expect("artifact modification time");
        let state_bytes = fs::read(&state_path).expect("state bytes");

        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: 1024,
                    max_duration: Duration::from_secs(2),
                },
                &DownloadCancellation::new(),
            )
            .await;

        assert_eq!(report.code, ModelIntegrityCode::SizeMismatch);
        assert_eq!(report.bytes_inspected, 0);
        assert_eq!(fs::read(&artifact).expect("tamper remains"), artifact_bytes);
        assert_eq!(
            fs::metadata(&artifact)
                .expect("artifact metadata after probe")
                .modified()
                .expect("artifact modification time after probe"),
            artifact_modified
        );
        assert_eq!(fs::read(state_path).expect("state unchanged"), state_bytes);
    }

    #[tokio::test]
    async fn bounded_integrity_probe_missing_identities_and_receipts_do_not_create_paths() {
        let directory = tempdir().expect("temporary directory");
        let store = ModelDownloadStore::open(directory.path(), 0).expect("open model store");
        let catalog = verified_catalog();
        let budget = ModelIntegrityBudget {
            max_bytes: 1024,
            max_duration: Duration::from_secs(2),
        };
        let missing_model = store
            .inspect_integrity(
                &catalog,
                "not-in-catalog",
                QUANTIZATION,
                platform(),
                budget,
                &DownloadCancellation::new(),
            )
            .await;
        assert_eq!(missing_model.code, ModelIntegrityCode::ModelMissing);
        assert!(missing_model.model_id.is_none());
        assert!(!directory.path().join("models").exists());

        let missing_license = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                budget,
                &DownloadCancellation::new(),
            )
            .await;
        assert_eq!(missing_license.code, ModelIntegrityCode::IoUnknown);
        assert!(!directory.path().join("models").exists());

        let receipt_directory = tempdir().expect("receipt fixture directory");
        let (receipt_store, receipt_catalog, artifact, state_path) =
            integrity_fixture(receipt_directory.path(), false, false);
        let state_before = fs::read(&state_path).expect("state bytes before receipt check");
        let missing_receipt = receipt_store
            .inspect_integrity(
                &receipt_catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                budget,
                &DownloadCancellation::new(),
            )
            .await;
        assert_eq!(missing_receipt.code, ModelIntegrityCode::ReceiptMissing);
        assert!(!artifact.parent().expect("artifact parent").exists());
        assert_eq!(fs::read(state_path).expect("state unchanged"), state_before);
    }

    #[tokio::test]
    async fn bounded_integrity_probe_rejects_directory_store_state_without_writing() {
        let directory = tempdir().expect("temporary directory");
        let (store, catalog, artifact, _) = integrity_fixture(directory.path(), false, false);
        let state_path = store.state_dir().join(super::STATE_FILE);
        fs::remove_file(&state_path).expect("remove fixture state");
        fs::create_dir(&state_path).expect("replace state with directory");

        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: 1024,
                    max_duration: Duration::from_secs(2),
                },
                &DownloadCancellation::new(),
            )
            .await;

        assert_eq!(report.code, ModelIntegrityCode::IoUnknown);
        assert!(
            fs::symlink_metadata(&state_path)
                .expect("state directory remains")
                .is_dir()
        );
        assert!(!artifact.parent().expect("artifact parent").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_integrity_probe_rejects_fifo_store_state_without_blocking_or_writing() {
        use std::os::unix::{ffi::OsStrExt, fs::FileTypeExt};

        let directory = tempdir().expect("temporary directory");
        let store = ModelDownloadStore::open(directory.path(), 0).expect("open model store");
        let catalog = verified_catalog();
        let model = super::find_model(&catalog, MODEL_ID).expect("synthetic model");
        let variant =
            super::find_quantization(model, QUANTIZATION).expect("synthetic quantization");
        let artifact = store
            .artifact_path(model, variant, &variant.files[0])
            .expect("synthetic artifact path");
        fs::create_dir_all(store.state_dir()).expect("create synthetic state directory");
        let state_path = store.state_dir().join(super::STATE_FILE);
        let state_path_c = std::ffi::CString::new(state_path.as_os_str().as_bytes())
            .expect("state path has no nul bytes");
        // The implementation must open nonblocking and reject non-regular files
        // before attempting a read; opening a FIFO without a writer can hang.
        let result = unsafe { libc::mkfifo(state_path_c.as_ptr(), 0o600) };
        assert_eq!(result, 0, "create synthetic FIFO state fixture");

        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: 1024,
                    max_duration: Duration::from_secs(2),
                },
                &DownloadCancellation::new(),
            )
            .await;

        assert_eq!(report.code, ModelIntegrityCode::IoUnknown);
        let metadata = fs::symlink_metadata(&state_path).expect("FIFO remains untouched");
        assert!(metadata.file_type().is_fifo());
        assert!(!artifact.parent().expect("artifact parent").exists());
    }

    #[tokio::test]
    async fn bounded_integrity_probe_budget_and_cancel_are_read_only() {
        let directory = tempdir().expect("temporary directory");
        let (store, catalog, artifact, state_path) =
            integrity_fixture(directory.path(), true, true);
        let artifact_before = fs::read(&artifact).expect("artifact before budget check");
        let artifact_modified = fs::metadata(&artifact)
            .expect("artifact metadata")
            .modified()
            .expect("artifact modification time");
        let state_before = fs::read(&state_path).expect("state before probe");
        let budget = ModelIntegrityBudget {
            max_bytes: MODEL_BYTES.len() as u64 - 1,
            max_duration: Duration::from_secs(2),
        };

        let not_checked = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                budget,
                &DownloadCancellation::new(),
            )
            .await;
        assert_eq!(not_checked.code, ModelIntegrityCode::BudgetNotChecked);
        assert_eq!(not_checked.bytes_inspected, 0);
        assert_eq!(
            fs::read(&artifact).expect("artifact unchanged"),
            artifact_before
        );
        assert_eq!(
            fs::metadata(&artifact)
                .expect("artifact metadata after budget check")
                .modified()
                .expect("artifact modification time after budget check"),
            artifact_modified
        );

        let zero_budget = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: 0,
                    max_duration: Duration::from_secs(2),
                },
                &DownloadCancellation::new(),
            )
            .await;
        assert_eq!(zero_budget.code, ModelIntegrityCode::BudgetNotChecked);
        assert_eq!(zero_budget.bytes_inspected, 0);

        let timed_out = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: 1024,
                    max_duration: Duration::ZERO,
                },
                &DownloadCancellation::new(),
            )
            .await;
        assert_eq!(timed_out.code, ModelIntegrityCode::TimedOut);
        assert_eq!(timed_out.bytes_inspected, 0);

        let cancelled = DownloadCancellation::new();
        cancelled.cancel();
        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: 1024,
                    max_duration: Duration::from_secs(2),
                },
                &cancelled,
            )
            .await;
        assert_eq!(report.code, ModelIntegrityCode::Cancelled);
        assert_eq!(report.bytes_inspected, 0);
        assert_eq!(fs::read(state_path).expect("state remains"), state_before);
    }

    #[test]
    fn integrity_file_worker_checks_cancellation_between_chunks() {
        let directory = tempdir().expect("temporary directory");
        let artifact = directory.path().join("synthetic-large.weights");
        let bytes = vec![0x5a; 64 * 1024 + 1];
        fs::write(&artifact, &bytes).expect("write synthetic worker fixture");
        let cancellation = DownloadCancellation::new();

        let outcome = inspect_integrity_file_with_chunk_hook(
            &artifact,
            bytes.len() as u64,
            "unused-after-cancellation",
            &cancellation.flag,
            std::time::Instant::now() + Duration::from_secs(2),
            || cancellation.cancel(),
        );

        assert_eq!(outcome, IntegrityFileOutcome::Cancelled(64 * 1024));
        assert_eq!(fs::read(&artifact).expect("fixture remains"), bytes);
    }

    #[tokio::test]
    async fn bounded_integrity_probe_missing_artifact_does_not_create_artifact_paths() {
        let directory = tempdir().expect("temporary directory");
        let (store, catalog, artifact, state_path) =
            integrity_fixture(directory.path(), true, false);
        let state_before = fs::read(&state_path).expect("state before probe");

        let report = store
            .inspect_integrity(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                ModelIntegrityBudget {
                    max_bytes: 1024,
                    max_duration: Duration::from_secs(2),
                },
                &DownloadCancellation::new(),
            )
            .await;

        assert_eq!(report.code, ModelIntegrityCode::ArtifactMissing);
        assert!(!artifact.parent().expect("artifact parent").exists());
        assert_eq!(fs::read(state_path).expect("state unchanged"), state_before);
    }

    #[test]
    fn explicit_license_acceptance_is_persisted_and_visible_to_plan_and_status() {
        let directory = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), 0).expect("open model store");
        let catalog = verified_catalog();

        let accepted_at = store
            .accept_license(&catalog, MODEL_ID)
            .expect("persist explicit license acceptance");
        assert!(accepted_at > 0);

        let plan = store
            .plan(&catalog, MODEL_ID, QUANTIZATION, platform())
            .expect("plan after acceptance");
        assert!(plan.license_accepted);
        assert_eq!(plan.license_accepted_at_unix_ms, Some(accepted_at));

        let status = store
            .status(&catalog, MODEL_ID)
            .expect("read accepted status");
        assert_eq!(status.license_accepted_at_unix_ms, Some(accepted_at));
        assert_eq!(status.catalog_digest, catalog.digest());
        let state: serde_json::Value = serde_json::from_slice(
            &fs::read(directory.path().join("models/.cortana-state/store.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(state["audit"][0]["action"], "license_accepted");
        assert_eq!(state["acceptances"][0]["source_revision"], MODEL_REVISION);
        assert_eq!(state["acceptances"][0]["license_id"], LICENSE_REQUIRED);
    }

    #[test]
    fn license_acceptance_initializes_absent_data_directory_after_validation() {
        let root = tempdir().unwrap();
        let data = root
            .path()
            .canonicalize()
            .unwrap()
            .join("new-parent")
            .join("model-data");
        let store = ModelDownloadStore::open(&data, 0).unwrap();
        let catalog = verified_catalog();
        store.status(&catalog, MODEL_ID).unwrap();
        assert!(!data.exists());
        assert!(store.accept_license(&catalog, "Synthetic/Missing").is_err());
        assert!(!data.exists());
        let accepted = store.accept_license(&catalog, MODEL_ID).unwrap();
        assert_eq!(
            store
                .status(&catalog, MODEL_ID)
                .unwrap()
                .license_accepted_at_unix_ms,
            Some(accepted)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&data).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[tokio::test]
    async fn gated_download_does_not_initialize_a_missing_unapproved_store() {
        let root = tempdir().unwrap();
        let data = root.path().canonicalize().unwrap().join("unapproved-store");
        let store = ModelDownloadStore::open(&data, 0).unwrap();
        assert!(
            store
                .download(
                    &verified_catalog(),
                    MODEL_ID,
                    QUANTIZATION,
                    platform(),
                    &DownloadCancellation::new(),
                    None
                )
                .await
                .is_err()
        );
        assert!(!data.exists());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn first_run_initialization_rejects_linked_parents() {
        let root = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        std::os::unix::fs::symlink(outside.path(), base.join("link")).unwrap();
        let store = ModelDownloadStore::open(base.join("link").join("data"), 0).unwrap();
        assert!(store.accept_license(&verified_catalog(), MODEL_ID).is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn first_run_initialization_bounds_directory_depth() {
        let root = tempdir().unwrap();
        let mut data = root.path().canonicalize().unwrap();
        for _ in 0..65 {
            data.push("new-parent");
        }
        let store = ModelDownloadStore::open(data, 0).unwrap();
        assert!(store.accept_license(&verified_catalog(), MODEL_ID).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn ungated_download_initializes_absent_data_directory() {
        let root = tempdir().unwrap();
        let data = root.path().canonicalize().unwrap().join("model-data");
        let catalog = verified_catalog_with_acceptance(false);
        let server = FixtureServer::start(
            "ungated_first_directory",
            vec![FixtureReply::ok(MODEL_BYTES)],
        )
        .await;
        let store = ModelDownloadStore::open(&data, 0)
            .unwrap()
            .with_test_origin(server.origin());
        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
                None,
            )
            .await;
        server.stop().await;
        assert!(result.unwrap().installed);
    }

    #[tokio::test]
    async fn ungated_download_retains_the_exact_verified_signed_catalog() {
        let directory = tempdir().unwrap();
        let catalog = verified_catalog_with_acceptance(false);
        let server =
            FixtureServer::start("ungated_catalog_cache", vec![FixtureReply::ok(MODEL_BYTES)])
                .await;
        let store = ModelDownloadStore::open(directory.path(), 0)
            .unwrap()
            .with_test_origin(server.origin());
        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
                None,
            )
            .await;
        server.stop().await;
        assert!(result.unwrap().installed);
        let path = store
            .state_dir()
            .join("catalogs")
            .join(format!("{}.json", catalog.digest()));
        let cached: SignedModelCatalog = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(&cached, catalog.signed());
        assert!(
            store
                .status(&catalog, MODEL_ID)
                .unwrap()
                .license_accepted_at_unix_ms
                .is_none()
        );
    }

    #[tokio::test]
    async fn download_is_gated_until_the_verified_catalog_license_is_accepted() {
        let directory = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), 0).expect("open model store");
        let catalog = verified_catalog();
        let cancellation = super::DownloadCancellation::new();

        let error = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &cancellation,
                None,
            )
            .await
            .expect_err("a gated model must not fetch before acceptance");
        assert!(
            error
                .to_string()
                .contains("model_download_license_not_accepted")
        );

        let status = store.status(&catalog, MODEL_ID).expect("read gated status");
        assert!(status.license_accepted_at_unix_ms.is_none());
        assert!(!status.quantizations[0].installed);
        assert!(!store.state_dir().join("catalogs").exists());
    }

    #[tokio::test]
    async fn managed_runtime_binding_requires_current_file_hashes_and_signed_runtime_choices() {
        use crate::{
            model_catalog::{ModelBackend, ModelTask},
            model_runtime::{ManagedModelSelection, resolve},
        };
        let directory = tempdir().unwrap();
        let (store, catalog, artifact, _) = integrity_fixture(directory.path(), true, true);
        drop(store.lock_store().unwrap());
        let selection = ManagedModelSelection {
            catalog_digest: catalog.digest().into(),
            model_id: MODEL_ID.into(),
            quantization: QUANTIZATION.into(),
            runtime: "synthetic-runtime".into(),
            backend: ModelBackend::Cpu,
            task: ModelTask::Embed,
            context_tokens: 4096,
        };
        let binding = resolve(
            &store,
            &catalog,
            &selection,
            platform(),
            &DownloadCancellation::new(),
        )
        .await
        .unwrap();
        assert_eq!(binding.identity().model_id, MODEL_ID);
        assert_eq!(binding.identity().source_revision, MODEL_REVISION);
        assert_eq!(binding.identity().dimensions, Some(384));
        assert_eq!(binding.identity().max_tokens, 4096);
        assert_eq!(
            binding.model().artifact_directory(),
            artifact.parent().unwrap()
        );
        assert!(binding.model_alias().starts_with("cortana-managed/"));
        assert_eq!(
            store
                .accept_license(&catalog, MODEL_ID)
                .unwrap_err()
                .to_string(),
            "model_download_store_in_use"
        );
        let second = resolve(
            &store,
            &catalog,
            &selection,
            platform(),
            &DownloadCancellation::new(),
        )
        .await
        .unwrap();
        for altered in [
            ManagedModelSelection {
                runtime: "other-runtime".into(),
                ..selection.clone()
            },
            ManagedModelSelection {
                backend: ModelBackend::Cuda,
                ..selection.clone()
            },
            ManagedModelSelection {
                task: ModelTask::Rerank,
                ..selection.clone()
            },
            ManagedModelSelection {
                catalog_digest: "f".repeat(64),
                ..selection.clone()
            },
            ManagedModelSelection {
                context_tokens: 0,
                ..selection.clone()
            },
            ManagedModelSelection {
                context_tokens: 8193,
                ..selection.clone()
            },
        ] {
            assert!(
                resolve(
                    &store,
                    &catalog,
                    &altered,
                    platform(),
                    &DownloadCancellation::new()
                )
                .await
                .is_err()
            );
        }
        fs::write(artifact, b"other").unwrap();
        assert!(
            resolve(
                &store,
                &catalog,
                &selection,
                platform(),
                &DownloadCancellation::new()
            )
            .await
            .is_err()
        );
        drop(binding);
        assert!(store.accept_license(&catalog, MODEL_ID).is_err());
        drop(second);
        store.accept_license(&catalog, MODEL_ID).unwrap();
    }

    #[tokio::test]
    async fn managed_runtime_context_limit_matches_the_adapter_before_storage_access() {
        use crate::{
            model_catalog::{ModelBackend, ModelTask},
            model_runtime::{ManagedModelSelection, resolve},
        };
        let directory = tempdir().unwrap();
        let missing = directory.path().join("missing");
        let store = ModelDownloadStore::open(&missing, 0).unwrap();
        let catalog = verified_catalog_with_context(true, 1_000_000);
        let selection = ManagedModelSelection {
            catalog_digest: catalog.digest().into(),
            model_id: MODEL_ID.into(),
            quantization: QUANTIZATION.into(),
            runtime: "synthetic-runtime".into(),
            backend: ModelBackend::Cpu,
            task: ModelTask::Embed,
            context_tokens: 32_768,
        };
        let at_limit = resolve(
            &store,
            &catalog,
            &selection,
            platform(),
            &DownloadCancellation::new(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(at_limit.to_string(), "model_download_store_io");
        let over_limit = ManagedModelSelection {
            context_tokens: 32_769,
            ..selection
        };
        let rejected = resolve(
            &store,
            &catalog,
            &over_limit,
            platform(),
            &DownloadCancellation::new(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(rejected.to_string(), "model_runtime_selection_mismatch");
        assert!(!missing.exists());
    }

    #[tokio::test]
    async fn runtime_verification_is_read_only_and_releases_failed_leases() {
        let absent = tempdir().unwrap();
        let missing = absent.path().join("missing");
        let store = ModelDownloadStore::open(&missing, 0).unwrap();
        assert!(
            store
                .verify_for_runtime(
                    &verified_catalog(),
                    MODEL_ID,
                    QUANTIZATION,
                    platform(),
                    &DownloadCancellation::new()
                )
                .await
                .is_err()
        );
        assert!(!missing.exists());
        for include_receipt in [false, true] {
            let root = tempdir().unwrap();
            let (store, catalog, _, state_path) =
                integrity_fixture(root.path(), include_receipt, true);
            drop(store.lock_store().unwrap());
            if include_receipt {
                let mut state = store.read_state().unwrap();
                state.acceptances.clear();
                store.write_state(&state).unwrap();
            }
            let before = fs::read(&state_path).unwrap();
            let result = store
                .verify_for_runtime(
                    &catalog,
                    MODEL_ID,
                    QUANTIZATION,
                    platform(),
                    &DownloadCancellation::new(),
                )
                .await;
            assert!(result.is_err());
            assert_eq!(fs::read(&state_path).unwrap(), before);
            store.accept_license(&catalog, MODEL_ID).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ordinary_runtime_guard_releases_an_unprepared_descriptor_copy() {
        let root = tempdir().unwrap();
        let (store, catalog, _, _) = integrity_fixture(root.path(), true, true);
        drop(store.lock_store().unwrap());
        let binding = store
            .verify_for_runtime(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
            )
            .await
            .unwrap();
        let unprepared = binding._lease._file.try_clone().unwrap();
        drop(binding);
        store.accept_license(&catalog, MODEL_ID).unwrap();
        drop(unprepared);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_inherited_runtime_lease_outlives_the_parent_binding() {
        let root = tempdir().unwrap();
        let (store, catalog, _, _) = integrity_fixture(root.path(), true, true);
        drop(store.lock_store().unwrap());
        let mut binding = store
            .verify_for_runtime(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
            )
            .await
            .unwrap();
        binding.inherited_lease_fd();
        let inherited = binding._lease._file.try_clone().unwrap();
        drop(binding);
        assert_eq!(
            store
                .accept_license(&catalog, MODEL_ID)
                .unwrap_err()
                .to_string(),
            "model_download_store_in_use"
        );
        drop(inherited);
        // Parallel forks can retain a close-on-exec copy until their exec completes.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match store.accept_license(&catalog, MODEL_ID) {
                Ok(_) => break,
                Err(error) => {
                    assert_eq!(error.to_string(), "model_download_store_in_use");
                    assert!(
                        std::time::Instant::now() < deadline,
                        "model lease did not release: {error}"
                    );
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn model_lease_child_fixture() {
        use std::os::fd::FromRawFd;
        let Ok(raw) = std::env::var("CORTANA_TEST_MODEL_LEASE_FD") else {
            return;
        };
        let descriptor: i32 = raw.parse().unwrap();
        assert!(descriptor >= 3);
        // SAFETY: the parent passes one owned descriptor through exec for this fixture only.
        let lease = unsafe { fs::File::from_raw_fd(descriptor) };
        lease.metadata().unwrap();
        fs::write(
            std::env::var("CORTANA_TEST_MODEL_LEASE_READY").unwrap(),
            b"ready",
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_process_keeps_the_model_lease_until_it_is_reaped() {
        use std::os::unix::process::ExitStatusExt;
        let root = tempdir().unwrap();
        let (store, catalog, _, _) = integrity_fixture(root.path(), true, true);
        drop(store.lock_store().unwrap());
        let mut binding = store
            .verify_for_runtime(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
            )
            .await
            .unwrap();
        let descriptor = binding.inherited_lease_fd();
        let marker = root.path().join("child-ready");
        let ledger = fixture_ledger_path().with_file_name("model-lease-child.json");
        fs::write(
            &ledger,
            br#"{"owner":"model lease fixture","state":"planned"}"#,
        )
        .unwrap();
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "model_download::tests::model_lease_child_fixture",
            ])
            .env_clear()
            .env("CORTANA_TEST_MODEL_LEASE_FD", descriptor.to_string())
            .env("CORTANA_TEST_MODEL_LEASE_READY", &marker)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        // SAFETY: only async-signal-safe fcntl touches the still-owned descriptor after fork.
        unsafe {
            command.pre_exec(move || {
                let flags = libc::fcntl(descriptor, libc::F_GETFD);
                if flags == -1
                    || libc::fcntl(descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let recorded = fs::write(
            &ledger,
            serde_json::to_vec(
                &serde_json::json!({"owner":"model lease fixture","state":"running","pid":pid}),
            )
            .unwrap(),
        );
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !marker.exists() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let ready = marker.exists();
        drop(binding);
        let blocked = store
            .accept_license(&catalog, MODEL_ID)
            .err()
            .map(|error| error.to_string());
        let _ = child.start_kill();
        let reaped = child.wait().await;
        fs::write(&ledger, serde_json::to_vec(&serde_json::json!({"owner":"model lease fixture","state":"killed_reaped","pid":pid})).unwrap()).unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match store.accept_license(&catalog, MODEL_ID) {
                Ok(_) => break,
                Err(error) => {
                    assert_eq!(error.to_string(), "model_download_store_in_use");
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "model lease did not release after reaping its child: {error}"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            }
        }
        recorded.unwrap();
        assert_eq!(reaped.unwrap().signal(), Some(libc::SIGKILL));
        assert!(ready);
        assert_eq!(blocked.as_deref(), Some("model_download_store_in_use"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn busy_model_writer_preserves_directory_and_lock_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempdir().unwrap();
        let (store, catalog, _, _) = integrity_fixture(root.path(), true, true);
        drop(store.lock_store().unwrap());
        let directories = [
            store.models_dir.clone(),
            store.state_dir(),
            store.partials_dir(),
            store.artifacts_dir(),
        ];
        for path in &directories {
            fs::set_permissions(path, fs::Permissions::from_mode(0o750)).unwrap();
        }
        let lock = store.state_dir().join(super::LOCK_FILE);
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o640)).unwrap();
        let binding = store
            .verify_for_runtime(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .accept_license(&catalog, MODEL_ID)
                .unwrap_err()
                .to_string(),
            "model_download_store_in_use"
        );
        for path in &directories {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o750
            );
        }
        assert_eq!(
            fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
            0o640
        );
        drop(binding);
        store.accept_license(&catalog, MODEL_ID).unwrap();
        for path in &directories {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert_eq!(
            fs::metadata(lock).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[tokio::test]
    async fn verify_for_use_returns_proof_for_a_verified_install() {
        let directory = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let catalog = verified_catalog();
        store.accept_license(&catalog, MODEL_ID).unwrap();
        let server = FixtureServer::start(
            "verify_for_use_install",
            vec![FixtureReply {
                headers: vec![("ETag", "\"synthetic-v1\"".into())],
                ..FixtureReply::ok(MODEL_BYTES)
            }],
        )
        .await;
        let result = store
            .clone()
            .with_test_origin(server.origin())
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
                None,
            )
            .await;
        server.stop().await;
        assert!(result.expect("synthetic model install").installed);

        let verified = store
            .verify_for_use(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
            )
            .await
            .expect("installed artifact is verified for use");
        assert_eq!(verified.catalog_digest(), catalog.digest());
        assert_eq!(verified.model_id(), MODEL_ID);
        assert_eq!(verified.source_revision(), MODEL_REVISION);
        assert_eq!(verified.quantization(), QUANTIZATION);
        assert_eq!(verified.platform(), platform());
        assert_eq!(verified.files().len(), 1);
        assert_eq!(verified.files()[0].name(), "weights.gguf");
        assert_eq!(verified.files()[0].size_bytes(), MODEL_BYTES.len() as u64);
        assert_eq!(verified.files()[0].sha256(), sha256_hex(MODEL_BYTES));
        assert_eq!(fs::read(verified.files()[0].path()).unwrap(), MODEL_BYTES);
        assert!(verified.artifact_directory().starts_with(directory.path()));

        let artifact = verified.files()[0].path().to_path_buf();
        let cancelled = DownloadCancellation::new();
        cancelled.cancel();
        assert!(
            store
                .verify_for_use(&catalog, MODEL_ID, QUANTIZATION, platform(), &cancelled)
                .await
                .expect_err("cancelled verification must not produce a proof")
                .to_string()
                .contains("model_download_cancelled")
        );

        fs::write(&artifact, b"jello").unwrap();
        assert!(
            store
                .plan(&catalog, MODEL_ID, QUANTIZATION, platform())
                .unwrap()
                .installed
        );
        assert!(store.status(&catalog, MODEL_ID).unwrap().quantizations[0].installed);
        assert!(
            store
                .verify_for_use(
                    &catalog,
                    MODEL_ID,
                    QUANTIZATION,
                    platform(),
                    &DownloadCancellation::new(),
                )
                .await
                .expect_err("same-size content tampering must be detected")
                .to_string()
                .contains("model_download_artifact_integrity")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let outside = tempdir().unwrap();
            let outside_file = outside.path().join("weights.gguf");
            fs::write(&outside_file, MODEL_BYTES).unwrap();
            fs::remove_file(&artifact).unwrap();
            symlink(&outside_file, &artifact).unwrap();
            assert!(
                store
                    .verify_for_use(
                        &catalog,
                        MODEL_ID,
                        QUANTIZATION,
                        platform(),
                        &DownloadCancellation::new(),
                    )
                    .await
                    .expect_err("verification must reject a symlinked artifact")
                    .to_string()
                    .contains("model_download_store_path_invalid")
            );
            assert_eq!(fs::read(&outside_file).unwrap(), MODEL_BYTES);
            fs::remove_file(&artifact).unwrap();
        }

        let repair_server = FixtureServer::start(
            "verify_for_use_repair",
            vec![FixtureReply {
                headers: vec![("ETag", "\"synthetic-v1\"".into())],
                ..FixtureReply::ok(MODEL_BYTES)
            }],
        )
        .await;
        let repair = store
            .clone()
            .with_test_origin(repair_server.origin())
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
                None,
            )
            .await;
        repair_server.stop().await;
        assert!(repair.expect("checksum-verified repair").installed);
        let repaired = store
            .verify_for_use(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
            )
            .await
            .expect("repaired artifact passes signed checksum verification");
        assert_eq!(fs::read(repaired.files()[0].path()).unwrap(), MODEL_BYTES);

        let state: serde_json::Value = serde_json::from_slice(
            &fs::read(directory.path().join("models/.cortana-state/store.json")).unwrap(),
        )
        .unwrap();
        assert!(state["audit"].as_array().unwrap().iter().any(|event| {
            event["action"] == "verification_failed" && event["reason"] == "artifact_integrity"
        }));
    }

    #[tokio::test]
    async fn verify_for_use_requires_gated_license_acceptance_and_matching_receipt() {
        let directory = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let catalog = verified_catalog();
        let cancellation = DownloadCancellation::new();

        let error = store
            .verify_for_use(&catalog, MODEL_ID, QUANTIZATION, platform(), &cancellation)
            .await
            .expect_err("gated model verification requires license acceptance");
        assert!(
            error
                .to_string()
                .contains("model_download_license_not_accepted")
        );

        store.accept_license(&catalog, MODEL_ID).unwrap();
        let error = store
            .verify_for_use(&catalog, MODEL_ID, QUANTIZATION, platform(), &cancellation)
            .await
            .expect_err("accepted license does not substitute for an install receipt");
        assert!(error.to_string().contains("model_download_receipt_missing"));
    }

    #[tokio::test]
    async fn wrong_hash_never_publishes_an_artifact_or_installed_receipt() {
        let directory = tempdir().unwrap();
        let server = FixtureServer::start(
            "wrong_hash",
            vec![FixtureReply {
                headers: vec![("ETag", "\"synthetic-v1\"".into())],
                ..FixtureReply::ok(b"wrong")
            }],
        )
        .await;
        let store = ModelDownloadStore::open(directory.path(), 0)
            .unwrap()
            .with_test_origin(server.origin());
        let catalog = verified_catalog();
        store.accept_license(&catalog, MODEL_ID).unwrap();
        let cancellation = DownloadCancellation::new();

        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &cancellation,
                None,
            )
            .await;
        server.stop().await;

        let error = result.expect_err("wrong content digest must fail closed");
        assert!(error.to_string().contains("model_download_hash_mismatch"));
        let artifact = directory
            .path()
            .join("models/files/Synthetic/Embed-Small")
            .join(MODEL_REVISION)
            .join(QUANTIZATION)
            .join("weights.gguf");
        assert!(!artifact.exists());
        let status = store.status(&catalog, MODEL_ID).unwrap();
        assert!(!status.quantizations[0].installed);
        let partials = directory.path().join("models/.cortana-state/partials");
        assert_eq!(fs::read_dir(partials).unwrap().count(), 0);
        let state: serde_json::Value = serde_json::from_slice(
            &fs::read(directory.path().join("models/.cortana-state/store.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(state["audit"][1]["action"], "download_failed");
        assert_eq!(state["audit"][1]["reason"], "hash_mismatch");
        assert!(!state.to_string().contains("wrong"));
    }

    #[tokio::test]
    async fn interrupted_download_resumes_from_the_verified_partial_range() {
        let directory = tempdir().unwrap();
        let base_store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let catalog = verified_catalog();
        base_store.accept_license(&catalog, MODEL_ID).unwrap();
        interrupt_after_two_bytes(directory.path(), &base_store, &catalog, "resume_cancelled")
            .await;

        let server = FixtureServer::start(
            "resume_range",
            vec![FixtureReply {
                status: "206 Partial Content",
                headers: vec![
                    ("Content-Range", "bytes 2-4/5".into()),
                    ("ETag", "\"synthetic-v1\"".into()),
                ],
                body: b"llo".to_vec(),
                stall_after: None,
            }],
        )
        .await;
        let store = base_store.clone().with_test_origin(server.origin());
        let cancellation = DownloadCancellation::new();
        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &cancellation,
                None,
            )
            .await;
        let requests = server.requests();
        server.stop().await;

        let plan = result.expect("resumed download installs");
        assert!(plan.installed);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].range.as_deref(), Some("bytes=2-"));
        assert_eq!(requests[0].if_range.as_deref(), Some("\"synthetic-v1\""));
        let artifact = directory
            .path()
            .join("models/files/Synthetic/Embed-Small")
            .join(MODEL_REVISION)
            .join(QUANTIZATION)
            .join("weights.gguf");
        assert_eq!(fs::read(artifact).unwrap(), MODEL_BYTES);
        assert!(base_store.status(&catalog, MODEL_ID).unwrap().quantizations[0].installed);
        let state: serde_json::Value = serde_json::from_slice(
            &fs::read(directory.path().join("models/.cortana-state/store.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            state["audit"].as_array().unwrap().last().unwrap()["action"],
            "model_installed"
        );
    }

    #[tokio::test]
    async fn server_ignoring_range_restarts_from_zero_without_concatenating_bytes() {
        let directory = tempdir().unwrap();
        let base_store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let catalog = verified_catalog();
        base_store.accept_license(&catalog, MODEL_ID).unwrap();
        interrupt_after_two_bytes(
            directory.path(),
            &base_store,
            &catalog,
            "ignored_range_cancelled",
        )
        .await;

        let server = FixtureServer::start(
            "ignored_range",
            vec![FixtureReply {
                headers: vec![("ETag", "\"synthetic-v2\"".into())],
                ..FixtureReply::ok(MODEL_BYTES)
            }],
        )
        .await;
        let store = base_store.clone().with_test_origin(server.origin());
        let cancellation = DownloadCancellation::new();
        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &cancellation,
                None,
            )
            .await;
        let requests = server.requests();
        server.stop().await;

        assert!(
            result
                .expect("range-ignoring server restarts safely")
                .installed
        );
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].range.as_deref(), Some("bytes=2-"));
        let artifact = directory
            .path()
            .join("models/files/Synthetic/Embed-Small")
            .join(MODEL_REVISION)
            .join(QUANTIZATION)
            .join("weights.gguf");
        assert_eq!(fs::read(artifact).unwrap(), MODEL_BYTES);
    }

    #[tokio::test]
    async fn changed_etag_discards_the_partial_and_restarts_the_full_file() {
        let directory = tempdir().unwrap();
        let base_store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let catalog = verified_catalog();
        base_store.accept_license(&catalog, MODEL_ID).unwrap();
        interrupt_after_two_bytes(
            directory.path(),
            &base_store,
            &catalog,
            "changed_etag_cancelled",
        )
        .await;

        let server = FixtureServer::start(
            "changed_etag",
            vec![
                FixtureReply {
                    status: "206 Partial Content",
                    headers: vec![
                        ("Content-Range", "bytes 2-4/5".into()),
                        ("ETag", "\"synthetic-v2\"".into()),
                    ],
                    body: b"llo".to_vec(),
                    stall_after: None,
                },
                FixtureReply {
                    headers: vec![("ETag", "\"synthetic-v2\"".into())],
                    ..FixtureReply::ok(MODEL_BYTES)
                },
            ],
        )
        .await;
        let store = base_store.clone().with_test_origin(server.origin());
        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
                None,
            )
            .await;
        let requests = server.requests();
        server.stop().await;

        assert!(
            result
                .expect("changed ETag causes a safe restart")
                .installed
        );
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].range.as_deref(), Some("bytes=2-"));
        assert!(requests[1].range.is_none());
        let artifact = directory
            .path()
            .join("models/files/Synthetic/Embed-Small")
            .join(MODEL_REVISION)
            .join(QUANTIZATION)
            .join("weights.gguf");
        assert_eq!(fs::read(artifact).unwrap(), MODEL_BYTES);
    }

    #[tokio::test]
    async fn malformed_content_range_invalidates_the_partial_and_cannot_install() {
        let directory = tempdir().unwrap();
        let base_store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let catalog = verified_catalog();
        base_store.accept_license(&catalog, MODEL_ID).unwrap();
        interrupt_after_two_bytes(
            directory.path(),
            &base_store,
            &catalog,
            "bad_range_cancelled",
        )
        .await;

        let server = FixtureServer::start(
            "malformed_range",
            vec![FixtureReply {
                status: "206 Partial Content",
                headers: vec![
                    ("Content-Range", "bytes 1-4/5".into()),
                    ("ETag", "\"synthetic-v1\"".into()),
                ],
                body: b"ello".to_vec(),
                stall_after: None,
            }],
        )
        .await;
        let store = base_store.clone().with_test_origin(server.origin());
        let cancellation = DownloadCancellation::new();
        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &cancellation,
                None,
            )
            .await;
        server.stop().await;

        assert!(
            result
                .expect_err("incorrect Content-Range must fail")
                .to_string()
                .contains("model_download_invalid_range")
        );
        assert!(!base_store.status(&catalog, MODEL_ID).unwrap().quantizations[0].installed);
        assert_eq!(
            fs::read_dir(directory.path().join("models/.cortana-state/partials"))
                .unwrap()
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn downloads_use_the_configured_proxy_and_still_refuse_private_hosts() {
        const MARK: &str = "CORTANA_TEST_DOWNLOAD_PROXY";
        let Ok(address) = std::env::var(MARK) else {
            // The proxy variables are process-wide: check them in a child.
            let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = proxy.local_addr().unwrap().to_string();
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            for name in [
                "HTTPS_PROXY",
                "https_proxy",
                "ALL_PROXY",
                "all_proxy",
                "no_proxy",
            ] {
                child.env_remove(name);
            }
            child
                .args([
                    "--exact",
                    "model_download::tests::downloads_use_the_configured_proxy_and_still_refuse_private_hosts",
                ])
                .env(MARK, &address)
                .env(
                    "HTTPS_PROXY",
                    format!("http://person:synthetic-password@{address}"),
                )
                .env("NO_PROXY", "localhost")
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true);
            let child = child.spawn().unwrap();
            let asked = tokio::spawn(async move {
                let (mut stream, _) = proxy.accept().await.unwrap();
                let mut head = [0_u8; 1024];
                let read = stream.read(&mut head).await.unwrap();
                stream
                    .write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n")
                    .await
                    .unwrap();
                String::from_utf8_lossy(&head[..read]).into_owned()
            });
            let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
                .await
                .unwrap()
                .unwrap();
            let shown = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{shown}");
            assert!(shown.contains("1 passed"), "{shown}");
            let asked = tokio::time::timeout(Duration::from_secs(5), asked)
                .await
                .expect("the proxy is asked")
                .unwrap();
            assert!(asked.starts_with("CONNECT models.invalid:443 "), "{asked}");
            return;
        };
        let directory = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let get = async |url: &str| {
            let (client, url) = store
                .client_for_url(&reqwest::Url::parse(url).unwrap())
                .await?;
            client.get(url).send().await.map_err(anyhow::Error::from)
        };
        assert!(get("https://models.invalid/model").await.is_err());
        for private in [
            format!("https://{address}/model"),
            "https://10.0.0.1/model".into(),
            "https://[::1]/model".into(),
            "https://localhost/model".into(),
        ] {
            let error = get(&private).await.unwrap_err();
            assert_eq!(error.to_string(), "model_download_unsafe_origin");
        }
        // A host that `NO_PROXY` names is looked up here, and so is the proxy.
        for (proxy, found) in [("proxy.test", false), ("localhost", true)] {
            let hosts = super::PublicHosts {
                proxy: proxy.into(),
            };
            let name = "localhost".parse().unwrap();
            let result = reqwest::dns::Resolve::resolve(&hosts, name).await;
            assert_eq!(result.is_ok(), found, "{proxy}");
        }
    }

    #[tokio::test]
    async fn redirected_bearer_auth_stays_on_the_catalog_origin_and_errors_are_sanitized() {
        let directory = tempdir().unwrap();
        let base_store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let catalog = verified_catalog();
        base_store.accept_license(&catalog, MODEL_ID).unwrap();
        let server = FixtureServer::start(
            "redirect_auth_redaction",
            vec![
                FixtureReply {
                    status: "302 Found",
                    headers: vec![(
                        "Location",
                        "https://cdn.example.invalid/synthetic/weights.gguf".into(),
                    )],
                    body: Vec::new(),
                    stall_after: None,
                },
                FixtureReply {
                    status: "401 Unauthorized",
                    headers: Vec::new(),
                    body: b"protected synthetic model bytes".to_vec(),
                    stall_after: None,
                },
            ],
        )
        .await;
        let store = base_store.clone().with_test_origin(server.origin());
        let cancellation = DownloadCancellation::new();
        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &cancellation,
                Some("synthetic-bearer-secret"),
            )
            .await;
        let requests = server.requests();
        server.stop().await;

        let error = result.expect_err("401 response is a generic failure");
        let display = format!("{error:#}");
        assert!(display.contains("model_download_http_status"));
        assert!(!display.contains("synthetic-bearer-secret"));
        assert!(!display.contains("protected synthetic model bytes"));
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0]
                .authorization
                .as_deref()
                .is_some_and(|value| value == "Bearer synthetic-bearer-secret")
        );
        assert!(requests[1].authorization.is_none());
        let state =
            fs::read_to_string(directory.path().join("models/.cortana-state/store.json")).unwrap();
        assert!(!state.contains("synthetic-bearer-secret"));
        assert!(!state.contains("protected synthetic model bytes"));
    }

    #[tokio::test]
    async fn disk_precheck_includes_the_reserved_space() {
        let directory = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), u64::MAX).unwrap();
        let catalog = verified_catalog();
        store.accept_license(&catalog, MODEL_ID).unwrap();

        let error = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
                None,
            )
            .await
            .expect_err("reserve must be included in available space check");
        assert!(error.to_string().contains("model_download_disk_space"));
        assert!(!store.status(&catalog, MODEL_ID).unwrap().quantizations[0].installed);
    }

    #[test]
    fn dropping_operation_lock_releases_it_even_if_a_descriptor_was_duplicated() {
        let directory = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let lock = store.lock_store().unwrap();
        let inherited = lock._file.try_clone().unwrap();
        drop(lock);
        let next = store.lock_store();
        drop(inherited);
        assert!(next.is_ok(), "operation lock outlived its guard: {next:?}");
    }

    #[test]
    fn store_lock_is_global_and_exclusive_for_a_model_store() {
        let directory = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let _first = store.lock_store().expect("first store lock");

        let error = store.lock_store().expect_err("second lock must be refused");
        assert!(error.to_string().contains("model_download_store_busy"));
    }

    #[test]
    fn production_origin_filter_rejects_local_and_reserved_addresses() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "192.88.99.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "2001:0::1",
            "2001:db8::1",
            "2002::1",
            "3fff::1",
        ] {
            let address = address.parse().expect("test IP address");
            assert!(!super::is_public_ip(address), "address should be blocked");
        }
        for address in ["8.8.8.8", "2606:4700:4700::1111"] {
            let address = address.parse().expect("test IP address");
            assert!(
                super::is_public_ip(address),
                "public address should be allowed"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_artifact_directory_is_rejected_without_writing_outside_store() {
        use std::os::unix::fs::symlink;

        let directory = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let store = ModelDownloadStore::open(directory.path(), 0).unwrap();
        let catalog = verified_catalog();
        store.accept_license(&catalog, MODEL_ID).unwrap();
        let model_directory = directory.path().join("models/files/Synthetic");
        symlink(outside.path(), &model_directory).unwrap();

        let result = store
            .download(
                &catalog,
                MODEL_ID,
                QUANTIZATION,
                platform(),
                &DownloadCancellation::new(),
                None,
            )
            .await;

        assert!(
            result
                .expect_err("symlinked artifact paths are rejected")
                .to_string()
                .contains("model_download_store_path_invalid")
        );
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}
