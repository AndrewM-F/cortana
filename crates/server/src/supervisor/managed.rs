use anyhow::{Context, Result, ensure};
use cortana_core::{
    config::{Config, ManagedRuntimeConfig},
    model_catalog::{
        ModelArchitecture, ModelBackend, ModelOperatingSystem, ModelPlatform, ModelTask,
    },
    model_download::{DownloadCancellation, ModelDownloadStore},
    model_runtime::{self, VerifiedRuntimeBinding},
    runtime_environment::VerifiedModelEnvironment,
};
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf};

pub(crate) mod native;

#[derive(Clone)]
pub(super) struct ManagedRequest {
    config: ManagedRuntimeConfig,
    data: PathBuf,
    task: ModelTask,
    host: String,
    port: u16,
    token: String,
    alias: String,
    binding: String,
    dimensions: Option<usize>,
    revision: Option<String>,
}

pub(super) struct ManagedLaunch {
    pub program: PathBuf,
    pub arguments: Vec<OsString>,
    pub environment: BTreeMap<OsString, OsString>,
    pub _binding: VerifiedRuntimeBinding,
    pub _worker: WorkerLease,
}

pub(crate) enum WorkerLease {
    Python {
        _environment: VerifiedModelEnvironment,
    },
    // Unix children inherit this lock; Windows keeps it in the parent, whose
    // kill-on-close Job Object ends the child before the lock can be released.
    #[cfg(any(unix, windows))]
    #[cfg_attr(windows, allow(dead_code))]
    Native(cortana_core::runtime_install::RuntimeUseLease),
}

#[cfg(unix)]
impl WorkerLease {
    pub(super) fn inherited_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        match self {
            Self::Python { _environment } => _environment.as_raw_fd(),
            Self::Native(worker) => worker.as_raw_fd(),
        }
    }

    pub(super) fn is_native(&self) -> bool {
        matches!(self, Self::Native(_))
    }
}

impl ManagedRequest {
    pub(super) fn model_alias(&self) -> Option<&str> {
        let digest = self.alias.strip_prefix("cortana-managed/")?;
        (digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        .then_some(self.alias.as_str())
    }

    pub(super) fn runtime_binding(&self) -> &str {
        &self.binding
    }

    pub(super) fn from_config(config: &Config, task: ModelTask) -> Result<Self> {
        let command = match task {
            ModelTask::Embed => &config.embedding.service.command,
            ModelTask::Rerank => &config.runtime.supervision.reranker.command,
        };
        ensure!(command.is_empty(), "managed_runtime_command_conflict");
        let (managed, endpoint, alias, dimensions, revision, token_ref) = match task {
            ModelTask::Embed => (
                config.embedding.service.managed.as_ref(),
                config.embedding.base_url.as_str(),
                config.embedding.model.clone(),
                Some(config.embedding.dimension),
                None,
                config
                    .embedding
                    .api_key_env
                    .as_deref()
                    .context("managed_runtime_token_missing")?,
            ),
            ModelTask::Rerank => {
                let profile = config
                    .query
                    .local_reranker
                    .as_ref()
                    .context("managed_reranker_profile_missing")?;
                (
                    config.runtime.supervision.reranker.managed.as_ref(),
                    profile.endpoint.as_str(),
                    profile.model.clone(),
                    None,
                    Some(profile.revision.clone()),
                    profile.api_key_env.as_str(),
                )
            }
        };
        let managed = managed
            .context("managed_runtime_selection_missing")?
            .clone();
        managed.validate()?;
        ensure!(
            managed.selection.task == task,
            "managed_runtime_task_mismatch"
        );
        let url = reqwest::Url::parse(endpoint)?;
        let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
        ensure!(
            url.scheme() == "http"
                && matches!(host, "127.0.0.1" | "::1")
                && url.port().is_some_and(|port| port != 0)
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path()
                    == if task == ModelTask::Embed {
                        "/v1"
                    } else {
                        "/v1/rerank"
                    },
            "managed_runtime_endpoint_invalid"
        );
        let token = cortana_core::auth::provider_secret(config, token_ref)?
            .context("managed_runtime_token_missing")?;
        ensure!(
            (43..=256).contains(&token.len())
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "managed_runtime_token_invalid"
        );
        let binding = binding_digest(&managed, &alias, endpoint)?;
        Ok(Self {
            config: managed,
            binding,
            data: config.data_dir.clone(),
            task,
            host: host.into(),
            port: url.port().unwrap(),
            token,
            alias,
            dimensions,
            revision,
        })
    }

    pub(super) async fn resolve(
        &self,
        cancellation: &DownloadCancellation,
    ) -> Result<ManagedLaunch> {
        self.resolve_with_keys(&cortana_core::addon::release_trusted_keys(), cancellation)
            .await
    }

    async fn resolve_with_keys(
        &self,
        keys: &[cortana_core::addon::TrustedAddonKey],
        cancellation: &DownloadCancellation,
    ) -> Result<ManagedLaunch> {
        ensure!(
            matches!(
                self.config.selection.runtime.as_str(),
                "sentence-transformers" | "llama-cpp"
            ),
            "managed_runtime_engine_unavailable"
        );
        let store = ModelDownloadStore::open(&self.data, 0)?;
        let catalog = store.cached_catalog(&self.config.selection.catalog_digest, keys)?;
        let binding = model_runtime::resolve(
            &store,
            &catalog,
            &self.config.selection,
            platform()?,
            cancellation,
        )
        .await?;
        ensure!(
            self.alias == binding.model_alias() && self.dimensions == binding.identity().dimensions,
            "managed_runtime_identity_mismatch"
        );
        ensure!(
            self.revision
                .as_ref()
                .is_none_or(|revision| revision == &binding.identity().source_revision),
            "managed_runtime_revision_mismatch"
        );
        if self.config.native.is_some() {
            return native::launch(self, binding).await;
        }
        let (profile, device) =
            python_backend(self.config.selection.backend, self.config.device_index)?;
        let worker = VerifiedModelEnvironment::open(
            &self.data,
            self.config
                .environment
                .as_deref()
                .context("managed_runtime_environment_missing")?,
            profile,
            self.config
                .adapter_sha256
                .as_deref()
                .context("managed_runtime_adapter_missing")?,
        )?;
        let mut environment = BTreeMap::new();
        // Inherit only platform essentials; source credentials and Python injection variables stay out.
        for name in ["SYSTEMROOT", "WINDIR", "COMSPEC", "LANG", "LC_ALL"] {
            if let Some(value) = std::env::var_os(name) {
                environment.insert(name.into(), value);
            }
        }
        for (name, value) in worker.command_environment()? {
            environment.insert(name.into(), value.into_os_string());
        }
        for (name, value) in [
            (
                "CORTANA_MODEL_ROLE",
                if self.task == ModelTask::Embed {
                    "embed".into()
                } else {
                    "rerank".into()
                },
            ),
            ("CORTANA_MODEL_ID", binding.identity().model_id.clone()),
            (
                "CORTANA_MODEL_MAX_TOKENS",
                binding.identity().max_tokens.to_string(),
            ),
            ("CORTANA_MODEL_ENGINE", "sentence-transformers".into()),
            (
                "CORTANA_MODEL_IDENTITY",
                serde_json::to_string(binding.identity())?,
            ),
            ("CORTANA_RUNTIME_TOKEN", self.token.clone()),
            ("CORTANA_RUNTIME_DEVICE", device),
            ("CORTANA_RUNTIME_HOST", self.host.clone()),
            ("CORTANA_RUNTIME_PORT", self.port.to_string()),
            ("HF_HUB_OFFLINE", "1".into()),
            ("TRANSFORMERS_OFFLINE", "1".into()),
            ("HF_HUB_DISABLE_TELEMETRY", "1".into()),
        ] {
            environment.insert(name.into(), value.into());
        }
        environment.insert(
            "CORTANA_MODEL_ARTIFACT_DIR".into(),
            binding.model().artifact_directory().as_os_str().to_owned(),
        );
        #[cfg(windows)]
        {
            environment.insert(
                "CORTANA_MODEL_STORE_LOCK".into(),
                self.data
                    .join("models/.cortana-state/store.lock")
                    .into_os_string(),
            );
            environment.insert(
                "CORTANA_MODEL_ENVIRONMENT_LOCK".into(),
                self.data
                    .join(".cortana-python-runtime.lock")
                    .into_os_string(),
            );
        }
        if let Some(dimensions) = self.dimensions {
            environment.insert(
                "CORTANA_MODEL_DIMENSIONS".into(),
                dimensions.to_string().into(),
            );
        }
        Ok(ManagedLaunch {
            program: worker.program().to_owned(),
            arguments: vec![
                "-I".into(),
                "-B".into(),
                worker.adapter().as_os_str().to_owned(),
            ],
            environment,
            _binding: binding,
            _worker: WorkerLease::Python {
                _environment: worker,
            },
        })
    }
}

pub(crate) fn binding_digest(
    managed: &ManagedRuntimeConfig,
    alias: &str,
    endpoint: &str,
) -> Result<String> {
    managed.validate()?;
    Ok(cortana_core::util::sha256_hex(serde_json::to_vec(&(
        managed, alias, endpoint,
    ))?))
}

pub(crate) fn python_backend(
    backend: ModelBackend,
    index: Option<u16>,
) -> Result<(&'static str, String)> {
    match backend {
        ModelBackend::Cpu => Ok(("cpu", "cpu".into())),
        ModelBackend::Metal if cfg!(target_os = "macos") => Ok(("cpu", "mps".into())),
        ModelBackend::Cuda => Ok(("cuda", device(index))),
        ModelBackend::Rocm if cfg!(target_os = "linux") => Ok(("rocm", device(index))),
        _ => anyhow::bail!("managed_runtime_backend_unavailable"),
    }
}

fn device(index: Option<u16>) -> String {
    index.map_or_else(|| "cuda".into(), |index| format!("cuda:{index}"))
}

pub(crate) fn platform() -> Result<ModelPlatform> {
    let os = match std::env::consts::OS {
        "macos" => ModelOperatingSystem::Macos,
        "linux" => ModelOperatingSystem::Linux,
        "windows" => ModelOperatingSystem::Windows,
        _ => anyhow::bail!("managed_runtime_platform_unavailable"),
    };
    let architecture = match std::env::consts::ARCH {
        "x86_64" => ModelArchitecture::X86_64,
        "aarch64" => ModelArchitecture::Aarch64,
        _ => anyhow::bail!("managed_runtime_platform_unavailable"),
    };
    Ok(ModelPlatform { os, architecture })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cortana_core::{config::ManagedRuntimeConfig, model_catalog::ModelTask};

    fn config() -> cortana_core::config::Config {
        let mut config = cortana_core::config::Config::default();
        config.embedding.base_url = "http://127.0.0.1:6999/v1".into();
        config.embedding.api_key_env = Some("CORTANA_SYNTHETIC_MODEL_TOKEN".into());
        config
            .environment
            .insert("CORTANA_SYNTHETIC_MODEL_TOKEN".into(), "x".repeat(43));
        config.embedding.service.managed = Some(serde_json::from_value::<ManagedRuntimeConfig>(serde_json::json!({
            "selection":{"catalog_digest":"a".repeat(64),"model_id":"synthetic/model","quantization":"fp32","runtime":"sentence-transformers","backend":"cpu","task":"embed","context_tokens":2048},
            "environment":"b".repeat(64),"adapter_sha256":"c".repeat(64)
        })).unwrap());
        config
    }

    #[test]
    fn managed_launch_requires_literal_private_endpoints_and_a_strong_token() {
        let mut config = config();
        assert!(ManagedRequest::from_config(&config, ModelTask::Embed).is_ok());
        for endpoint in [
            "http://localhost:6999/v1",
            "http://10.0.0.1:6999/v1",
            "https://127.0.0.1:6999/v1",
            "http://127.0.0.1/v1",
            "http://127.0.0.1:6999/v1?key=x",
            "http://127.0.0.1:6999/other",
        ] {
            config.embedding.base_url = endpoint.into();
            assert!(
                ManagedRequest::from_config(&config, ModelTask::Embed).is_err(),
                "{endpoint}"
            );
        }
        config.embedding.base_url = "http://[::1]:6999/v1".into();
        assert!(ManagedRequest::from_config(&config, ModelTask::Embed).is_ok());
        config.environment.clear();
        assert!(ManagedRequest::from_config(&config, ModelTask::Embed).is_err());
    }

    #[test]
    fn managed_launch_rejects_zero_port_before_verification() {
        let mut config = config();
        for endpoint in ["http://127.0.0.1:0/v1", "http://[::1]:0/v1"] {
            config.embedding.base_url = endpoint.into();
            assert!(
                ManagedRequest::from_config(&config, ModelTask::Embed).is_err(),
                "{endpoint}"
            );
        }
    }

    #[tokio::test]
    async fn missing_signed_cache_refuses_launch_without_creating_a_store() {
        let mut config = config();
        let temp = tempfile::tempdir().unwrap();
        config.data_dir = temp.path().canonicalize().unwrap();
        let request = ManagedRequest::from_config(&config, ModelTask::Embed).unwrap();
        assert!(
            request
                .resolve(&DownloadCancellation::default())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(&config.data_dir).unwrap().count(), 0);
    }

    #[test]
    fn managed_selection_cannot_also_launch_an_arbitrary_command() {
        let mut config = config();
        config.embedding.service.command = vec!["unowned-program".into()];
        assert!(ManagedRequest::from_config(&config, ModelTask::Embed).is_err());
    }

    #[tokio::test]
    async fn approved_launch_is_offline_isolated_and_keeps_both_ownership_leases() {
        use cortana_core::{
            addon::AddonSigningKeyConfig,
            model_catalog::{SignedModelCatalog, verify_signed_model_catalog},
            model_runtime::ManagedModelIdentity,
        };
        let temp = tempfile::tempdir().unwrap();
        let mut config = config();
        config.data_dir = temp.path().canonicalize().unwrap();
        config.environment.insert(
            "SYNTHETIC_SOURCE_SECRET".into(),
            "must-not-reach-model".into(),
        );
        let signed: SignedModelCatalog = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/managed-launch-catalog.synthetic.json"
        ))
        .unwrap();
        let key: AddonSigningKeyConfig = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/managed-launch-key.synthetic.json"
        ))
        .unwrap();
        let keys = [key.trusted_key().unwrap()];
        let catalog = verify_signed_model_catalog(&signed, &keys).unwrap();
        let model = &catalog.catalog().models[0];
        let store = ModelDownloadStore::open(&config.data_dir, 0).unwrap();
        store.accept_license(&catalog, &model.id).unwrap();
        let state_path = config.data_dir.join("models/.cortana-state/store.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
        state["receipts"] = serde_json::json!([{"catalog_digest":catalog.digest(), "model_id":model.id,"source_revision":model.source_revision,"quantization":"fp32","platform":platform().unwrap(),"installed_at_unix_ms":2}]);
        std::fs::write(state_path, serde_json::to_vec(&state).unwrap()).unwrap();
        let artifact = config
            .data_dir
            .join("models/files")
            .join(&model.id)
            .join(&model.source_revision)
            .join("fp32/weights.synthetic");
        std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        std::fs::write(&artifact, b"synthetic model bytes").unwrap();
        let id = "b".repeat(64);
        let directory = config.data_dir.join("python-environments").join(&id);
        let relative = if cfg!(windows) {
            "environment/Scripts/python.exe"
        } else {
            "environment/bin/python"
        };
        let program = directory.join(relative);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, b"synthetic interpreter, never executed").unwrap();
        let adapter = b"synthetic owned adapter, never executed";
        let adapter_digest = cortana_core::util::sha256_hex(adapter);
        std::fs::write(directory.join("adapter.pyz"), adapter).unwrap();
        std::fs::write(config.data_dir.join(".cortana-python-runtime.lock"), b"0").unwrap();
        std::fs::write(directory.join(".cortana-runtime.json"),serde_json::to_vec(&serde_json::json!({"contract_version":"cortana.python-runtime-install.v2","installation_id":"c".repeat(32),"plan_digest":id,"python":relative,"adapter":"adapter.pyz","backend":"cpu","adapter_sha256":adapter_digest})).unwrap()).unwrap();
        let managed = config.embedding.service.managed.as_mut().unwrap();
        managed.selection.catalog_digest = catalog.digest().into();
        managed.selection.model_id = model.id.clone();
        managed.selection.context_tokens = 32;
        managed.adapter_sha256 = Some(adapter_digest);
        let identity = ManagedModelIdentity {
            contract_version: model_runtime::IDENTITY_CONTRACT.into(),
            catalog_digest: catalog.digest().into(),
            model_id: model.id.clone(),
            source_revision: model.source_revision.clone(),
            quantization: "fp32".into(),
            runtime: "sentence-transformers".into(),
            backend: ModelBackend::Cpu,
            task: ModelTask::Embed,
            dimensions: Some(2),
            max_tokens: 32,
        };
        config.embedding.model = identity.model_alias().unwrap();
        config.embedding.dimension = 2;
        let request = ManagedRequest::from_config(&config, ModelTask::Embed).unwrap();
        let cancelled = DownloadCancellation::default();
        cancelled.cancel();
        assert!(request.resolve_with_keys(&keys, &cancelled).await.is_err());
        assert!(
            request
                .resolve(&DownloadCancellation::default())
                .await
                .is_err(),
            "synthetic signer must never be release trusted"
        );
        let launch = request
            .resolve_with_keys(&keys, &DownloadCancellation::default())
            .await
            .unwrap();
        assert_eq!(launch.program, program);
        assert_eq!(launch.arguments[0], "-I");
        assert_eq!(
            launch
                .environment
                .get(std::ffi::OsStr::new("HF_HUB_OFFLINE"))
                .unwrap(),
            "1"
        );
        assert!(
            !launch
                .environment
                .contains_key(std::ffi::OsStr::new("SYNTHETIC_SOURCE_SECRET"))
        );
        assert!(
            !launch
                .environment
                .contains_key(std::ffi::OsStr::new("PYTHONPATH"))
        );
        assert!(store.accept_license(&catalog, &model.id).is_err());
        let lock_path = config.data_dir.join(".cortana-python-runtime.lock");
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true);
        let lock = options.open(lock_path).unwrap();
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: this test owns the descriptor and only attempts a nonblocking lock.
            assert_ne!(
                unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
        }
        drop(launch);
        store.accept_license(&catalog, &model.id).unwrap();
        std::fs::write(&artifact, b"tampered model bytes!").unwrap();
        assert!(
            request
                .resolve_with_keys(&keys, &DownloadCancellation::default())
                .await
                .is_err()
        );
        drop(lock);
    }
}
