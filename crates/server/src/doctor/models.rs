use std::{future::Future, time::Duration};

use serde::Serialize;

use crate::{
    addon::TrustedAddonKey,
    config::{Config, ManagedRuntimeConfig},
    model_catalog::{ModelPlatform, ModelTask, VerifiedModelCatalog},
    model_download::{
        DownloadCancellation, ModelDownloadStore, ModelIntegrityBudget, ModelIntegrityCode,
        ModelIntegrityReport,
    },
};

use super::{DoctorCheck, DoctorState};

#[derive(Debug, Serialize)]
pub struct DoctorModelCheck {
    pub role: &'static str,
    pub code: &'static str,
    pub state: DoctorState,
    pub integrity: Option<ModelIntegrityReport>,
}

pub(super) async fn inspect(config: &Config) -> (DoctorCheck, Vec<DoctorModelCheck>) {
    inspect_with_keys(
        config,
        &crate::addon::release_trusted_keys(),
        ModelIntegrityBudget {
            max_bytes: 2 * 1024 * 1024 * 1024,
            max_duration: Duration::from_secs(10),
        },
        &DownloadCancellation::default(),
    )
    .await
}

async fn inspect_with_keys(
    config: &Config,
    keys: &[TrustedAddonKey],
    budget: ModelIntegrityBudget,
    cancellation: &DownloadCancellation,
) -> (DoctorCheck, Vec<DoctorModelCheck>) {
    let mut selections = vec![("embedding", config.embedding.service.managed.as_ref())];
    if config.query.local_reranker.is_some()
        || config.runtime.supervision.reranker.managed.is_some()
    {
        selections.push((
            "reranker",
            config.runtime.supervision.reranker.managed.as_ref(),
        ));
    }
    let mut models = Vec::with_capacity(selections.len());
    for (role, managed) in selections {
        let Some(managed) = managed else {
            models.push(unchecked(role, "model_selection_not_managed"));
            continue;
        };
        let Ok(platform) = crate::supervisor::current_model_platform() else {
            models.push(unchecked(role, "model_platform_unavailable"));
            continue;
        };
        let data = config.data_dir.clone();
        let digest = managed.selection.catalog_digest.clone();
        let keys = keys.to_vec();
        models.push(
            inspect_one(
                config,
                role,
                managed,
                platform,
                budget,
                cancellation,
                move |cancel, deadline| async move {
                    tokio::task::spawn_blocking(move || {
                        anyhow::ensure!(!cancel.is_cancelled(), "model_integrity_cancelled");
                        let store = ModelDownloadStore::open(data, 0)?;
                        let catalog = store.cached_catalog_checked(&digest, &keys, || {
                            !cancel.is_cancelled() && tokio::time::Instant::now() < deadline
                        })?;
                        anyhow::ensure!(!cancel.is_cancelled(), "model_integrity_cancelled");
                        anyhow::Ok((store, catalog))
                    })
                    .await?
                },
            )
            .await,
        );
    }
    let (code, state) = if models
        .iter()
        .any(|model| model.state == DoctorState::Failed)
    {
        ("model_hashes_invalid", DoctorState::Failed)
    } else if models
        .iter()
        .all(|model| model.state == DoctorState::Passed)
    {
        ("model_hashes_verified", DoctorState::Passed)
    } else {
        ("model_hashes_not_checked", DoctorState::NotChecked)
    };
    (DoctorCheck { code, state }, models)
}

fn unchecked(role: &'static str, code: &'static str) -> DoctorModelCheck {
    DoctorModelCheck {
        role,
        code,
        state: DoctorState::NotChecked,
        integrity: None,
    }
}

struct CancelOnDrop(DownloadCancellation);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn inspect_one<F, Fut>(
    config: &Config,
    role: &'static str,
    managed: &ManagedRuntimeConfig,
    platform: ModelPlatform,
    budget: ModelIntegrityBudget,
    cancellation: &DownloadCancellation,
    load_catalog: F,
) -> DoctorModelCheck
where
    F: FnOnce(DownloadCancellation, tokio::time::Instant) -> Fut,
    Fut: Future<Output = anyhow::Result<(ModelDownloadStore, VerifiedModelCatalog)>>,
{
    let incomplete = || unchecked(role, "model_artifacts_not_checked");
    let Some(deadline) = tokio::time::Instant::now().checked_add(budget.max_duration) else {
        return incomplete();
    };
    if cancellation.is_cancelled() || budget.max_duration.is_zero() {
        return incomplete();
    }
    let role_cancellation = DownloadCancellation::default();
    let _cancel_on_drop = CancelOnDrop(role_cancellation.clone());
    let work = async {
        let catalog = load_catalog(role_cancellation.clone(), deadline).await;
        if cancellation.is_cancelled() || tokio::time::Instant::now() >= deadline {
            return incomplete();
        }
        let Ok((store, catalog)) = catalog else {
            return unchecked(role, "model_catalog_unavailable");
        };
        let identity = managed.selection.declared_identity(&catalog);
        let matches = identity.as_ref().is_ok_and(|identity| {
            let Ok(alias) = identity.model_alias() else {
                return false;
            };
            if role == "embedding" {
                identity.task == ModelTask::Embed
                    && alias == config.embedding.model
                    && identity.dimensions == Some(config.embedding.dimension)
            } else {
                identity.task == ModelTask::Rerank
                    && config.query.local_reranker.as_ref().is_some_and(|profile| {
                        alias == profile.model && identity.source_revision == profile.revision
                    })
            }
        });
        if !matches {
            return DoctorModelCheck {
                state: DoctorState::Failed,
                ..unchecked(role, "model_identity_invalid")
            };
        }
        let integrity = store
            .inspect_integrity(
                &catalog,
                &managed.selection.model_id,
                &managed.selection.quantization,
                platform,
                ModelIntegrityBudget {
                    max_duration: deadline.saturating_duration_since(tokio::time::Instant::now()),
                    ..budget
                },
                &role_cancellation,
            )
            .await;
        let state = match integrity.code {
            ModelIntegrityCode::Verified => DoctorState::Passed,
            ModelIntegrityCode::BudgetNotChecked
            | ModelIntegrityCode::TimedOut
            | ModelIntegrityCode::Cancelled
            | ModelIntegrityCode::IoUnknown => DoctorState::NotChecked,
            ModelIntegrityCode::ModelMissing
            | ModelIntegrityCode::QuantizationMissing
            | ModelIntegrityCode::PlatformUnsupported
            | ModelIntegrityCode::LicenseMissing
            | ModelIntegrityCode::ReceiptMissing
            | ModelIntegrityCode::ArtifactMissing
            | ModelIntegrityCode::HashMismatch
            | ModelIntegrityCode::SizeMismatch => DoctorState::Failed,
        };
        let code = match state {
            DoctorState::Passed => "model_artifacts_verified",
            DoctorState::Failed => "model_artifacts_invalid",
            DoctorState::NotChecked => "model_artifacts_not_checked",
        };
        DoctorModelCheck {
            role,
            code,
            state,
            integrity: Some(integrity),
        }
    };
    tokio::pin!(work);
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => incomplete(),
        _ = tokio::time::sleep_until(deadline) => incomplete(),
        result = &mut work => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        addon::{AddonSigningKeyConfig, TrustedAddonKey},
        config::Config,
        doctor::DoctorState,
        model_catalog::{SignedModelCatalog, verify_signed_model_catalog},
        model_download::{DownloadCancellation, ModelDownloadStore, ModelIntegrityBudget},
    };
    use std::time::Duration;

    fn budget() -> ModelIntegrityBudget {
        ModelIntegrityBudget {
            max_bytes: 1024,
            max_duration: Duration::from_secs(2),
        }
    }

    fn install_fixture_model(
        config: &Config,
        catalog: &crate::model_catalog::VerifiedModelCatalog,
        index: usize,
    ) -> std::path::PathBuf {
        let model = &catalog.catalog().models[index];
        let store = ModelDownloadStore::open(&config.data_dir, 0).unwrap();
        store.accept_license(catalog, &model.id).unwrap();
        let state_path = config.data_dir.join("models/.cortana-state/store.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
        let platform =
            serde_json::json!({"os":std::env::consts::OS,"architecture":std::env::consts::ARCH});
        state["receipts"].as_array_mut().unwrap().push(serde_json::json!({"catalog_digest":catalog.digest(),"model_id":model.id,"source_revision":model.source_revision,"quantization":"fp32","platform":platform,"installed_at_unix_ms":2}));
        std::fs::write(state_path, serde_json::to_vec(&state).unwrap()).unwrap();
        let artifact = config
            .data_dir
            .join("models/files")
            .join(&model.id)
            .join(&model.source_revision)
            .join("fp32/weights.synthetic");
        std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        std::fs::write(&artifact, b"synthetic model bytes").unwrap();
        artifact
    }

    fn fixture() -> (
        tempfile::TempDir,
        Config,
        Vec<TrustedAddonKey>,
        std::path::PathBuf,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config {
            data_dir: temp.path().canonicalize().unwrap(),
            ..Default::default()
        };
        let signed: SignedModelCatalog = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/doctor-model-catalog.synthetic.json"
        ))
        .unwrap();
        let key: AddonSigningKeyConfig = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/doctor-model-key.synthetic.json"
        ))
        .unwrap();
        let keys = vec![key.trusted_key().unwrap()];
        let catalog = verify_signed_model_catalog(&signed, &keys).unwrap();
        let model = &catalog.catalog().models[0];
        let artifact = install_fixture_model(&config, &catalog, 0);
        config.embedding.service.managed = Some(serde_json::from_value(serde_json::json!({
            "selection":{"catalog_digest":catalog.digest(),"model_id":model.id,"quantization":"fp32","runtime":"sentence-transformers","backend":"cpu","task":"embed","context_tokens":32},
            "environment":"b".repeat(64),"adapter_sha256":"c".repeat(64)
        })).unwrap());
        let identity = config
            .embedding
            .service
            .managed
            .as_ref()
            .unwrap()
            .selection
            .declared_identity(&catalog)
            .unwrap();
        config.embedding.model = identity.model_alias().unwrap();
        config.embedding.dimension = 2;
        (temp, config, keys, artifact)
    }

    #[tokio::test]
    async fn doctor_checks_both_managed_roles_and_detects_reranker_tampering() {
        let (_temp, mut config, keys, _) = fixture();
        let mut managed = config.embedding.service.managed.clone().unwrap();
        let catalog = ModelDownloadStore::open(&config.data_dir, 0)
            .unwrap()
            .cached_catalog(&managed.selection.catalog_digest, &keys)
            .unwrap();
        managed.selection.model_id = catalog.catalog().models[1].id.clone();
        managed.selection.task = crate::model_catalog::ModelTask::Rerank;
        let identity = managed.selection.declared_identity(&catalog).unwrap();
        config.query.local_reranker = Some(crate::config::LocalRerankerConfig {
            endpoint: "http://127.0.0.1:6998/v1/rerank".into(),
            model: identity.model_alias().unwrap(),
            revision: identity.source_revision,
            api_key_env: "CORTANA_SYNTHETIC_RERANKER".into(),
            request_timeout_seconds: 1,
        });
        config.runtime.supervision.reranker.managed = Some(managed);
        let artifact = install_fixture_model(&config, &catalog, 1);
        let (check, models) =
            inspect_with_keys(&config, &keys, budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.state, DoctorState::Passed);
        assert_eq!(models.len(), 2);
        assert!(
            models
                .iter()
                .all(|model| model.state == DoctorState::Passed)
        );
        std::fs::write(artifact, b"tampered model bytes!").unwrap();
        let (check, models) =
            inspect_with_keys(&config, &keys, budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.state, DoctorState::Failed);
        assert_eq!(models[0].state, DoctorState::Passed);
        assert_eq!(
            models[1].integrity.as_ref().unwrap().code,
            ModelIntegrityCode::HashMismatch
        );
    }

    #[tokio::test]
    async fn doctor_model_hashes_are_read_only_and_detect_same_size_tampering() {
        let (_temp, config, keys, artifact) = fixture();
        let state_path = config.data_dir.join("models/.cortana-state/store.json");
        let before = std::fs::read(&state_path).unwrap();
        let (check, models) =
            inspect_with_keys(&config, &keys, budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.code, "model_hashes_verified");
        assert_eq!(check.state, DoctorState::Passed);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].role, "embedding");
        assert_eq!(models[0].integrity.as_ref().unwrap().bytes_inspected, 21);
        std::fs::write(&artifact, b"tampered model bytes!").unwrap();
        let (check, models) =
            inspect_with_keys(&config, &keys, budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.code, "model_hashes_invalid");
        assert_eq!(check.state, DoctorState::Failed);
        assert_eq!(
            models[0].integrity.as_ref().unwrap().code,
            crate::model_download::ModelIntegrityCode::HashMismatch
        );
        assert_eq!(std::fs::read(&state_path).unwrap(), before);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn doctor_keeps_an_active_writer_unverified_without_changing_files() {
        use std::os::fd::AsRawFd;
        let (_temp, config, keys, artifact) = fixture();
        let state_path = config.data_dir.join("models/.cortana-state/store.json");
        let writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(config.data_dir.join("models/.cortana-state/store.lock"))
            .unwrap();
        // SAFETY: the fixture owns a live descriptor and supplies valid flock flags.
        assert_eq!(
            unsafe { libc::flock(writer.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        std::fs::write(&artifact, b"tampered model bytes!").unwrap();
        let before = std::fs::read(&state_path).unwrap();
        let (check, models) =
            inspect_with_keys(&config, &keys, budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.state, DoctorState::NotChecked);
        assert_eq!(
            models[0].integrity.as_ref().unwrap().code,
            ModelIntegrityCode::IoUnknown
        );
        assert_eq!(std::fs::read(&state_path).unwrap(), before);
        assert_eq!(std::fs::read(&artifact).unwrap(), b"tampered model bytes!");
        drop(writer);
        let (check, models) =
            inspect_with_keys(&config, &keys, budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.state, DoctorState::Failed);
        assert_eq!(
            models[0].integrity.as_ref().unwrap().code,
            ModelIntegrityCode::HashMismatch
        );
    }

    #[tokio::test]
    async fn catalog_loading_shares_the_model_deadline_and_cancellation() {
        use std::sync::{Arc, Mutex};
        let (_temp, config, _keys, _artifact) = fixture();
        let managed = config.embedding.service.managed.as_ref().unwrap();
        for cancel_while_loading in [false, true] {
            let cancellation = DownloadCancellation::default();
            let observed = Arc::new(Mutex::new(None::<DownloadCancellation>));
            let observed_worker = Arc::clone(&observed);
            let (started, receiver) = tokio::sync::oneshot::channel();
            let load = move |token, _deadline| {
                *observed_worker.lock().unwrap() = Some(token);
                let _ = started.send(());
                std::future::pending::<anyhow::Result<(ModelDownloadStore, VerifiedModelCatalog)>>()
            };
            let budget = ModelIntegrityBudget {
                max_bytes: 1024,
                max_duration: if cancel_while_loading {
                    Duration::from_secs(2)
                } else {
                    Duration::from_millis(20)
                },
            };
            let future = inspect_one(
                &config,
                "embedding",
                managed,
                crate::supervisor::current_model_platform().unwrap(),
                budget,
                &cancellation,
                load,
            );
            let checked = if cancel_while_loading {
                tokio::time::timeout(Duration::from_secs(1), async {
                    let cancel = async {
                        receiver.await.unwrap();
                        cancellation.cancel();
                    };
                    let (checked, ()) = tokio::join!(future, cancel);
                    checked
                })
                .await
                .unwrap()
            } else {
                tokio::time::timeout(Duration::from_secs(1), future)
                    .await
                    .unwrap()
            };
            assert_eq!(checked.state, DoctorState::NotChecked);
            assert_eq!(checked.code, "model_artifacts_not_checked");
            assert!(checked.integrity.is_none());
            assert!(observed.lock().unwrap().as_ref().unwrap().is_cancelled());
        }
    }

    #[tokio::test]
    async fn doctor_cancel_and_expired_budget_take_precedence_over_catalog_loading() {
        let (_temp, config, _keys, _artifact) = fixture();
        for cancelled in [false, true] {
            let cancellation = DownloadCancellation::default();
            if cancelled {
                cancellation.cancel();
            }
            let budget = ModelIntegrityBudget {
                max_bytes: 1024,
                max_duration: if cancelled {
                    Duration::from_secs(2)
                } else {
                    Duration::ZERO
                },
            };
            let (check, models) = inspect_with_keys(&config, &[], budget, &cancellation).await;
            assert_eq!(check.state, DoctorState::NotChecked);
            assert_eq!(models[0].code, "model_artifacts_not_checked");
            assert!(models[0].integrity.is_none());
        }
    }

    #[tokio::test]
    async fn doctor_model_hash_budget_and_untrusted_catalog_are_unverified() {
        let (_temp, config, keys, _artifact) = fixture();
        let mut tiny = budget();
        tiny.max_bytes = 1;
        let (check, models) =
            inspect_with_keys(&config, &keys, tiny, &DownloadCancellation::default()).await;
        assert_eq!(check.code, "model_hashes_not_checked");
        assert_eq!(check.state, DoctorState::NotChecked);
        assert_eq!(
            models[0].integrity.as_ref().unwrap().code,
            crate::model_download::ModelIntegrityCode::BudgetNotChecked
        );
        let (check, models) =
            inspect_with_keys(&config, &[], budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.state, DoctorState::NotChecked);
        assert_eq!(models[0].code, "model_catalog_unavailable");
        let (check, _) = inspect(&config).await;
        assert_eq!(check.state, DoctorState::NotChecked);
        let cancelled = DownloadCancellation::default();
        cancelled.cancel();
        let (check, models) = inspect_with_keys(&config, &keys, budget(), &cancelled).await;
        assert_eq!(check.state, DoctorState::NotChecked);
        assert_eq!(models[0].code, "model_artifacts_not_checked");
        assert!(models[0].integrity.is_none());
    }

    #[tokio::test]
    async fn doctor_model_checks_do_not_create_missing_storage_or_adopt_unmanaged_models() {
        let directory = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: directory.path().join("absent"),
            ..Default::default()
        };
        let (check, models) =
            inspect_with_keys(&config, &[], budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.state, DoctorState::NotChecked);
        assert_eq!(models[0].code, "model_selection_not_managed");
        assert!(!config.data_dir.exists());
        let (_fixture, mut managed_config, keys, _) = fixture();
        managed_config.data_dir = config.data_dir.clone();
        let (check, models) = inspect_with_keys(
            &managed_config,
            &keys,
            budget(),
            &DownloadCancellation::default(),
        )
        .await;
        assert_eq!(check.state, DoctorState::NotChecked);
        assert_eq!(models[0].code, "model_catalog_unavailable");
        assert!(!managed_config.data_dir.exists());
    }

    #[tokio::test]
    async fn doctor_refuses_wrong_model_identity_and_keeps_unmanaged_reranking_unverified() {
        let (_temp, mut config, keys, _) = fixture();
        let alias = config.embedding.model.clone();
        config.embedding.model = "synthetic/wrong-alias".into();
        let (check, models) =
            inspect_with_keys(&config, &keys, budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.state, DoctorState::Failed);
        assert_eq!(models[0].code, "model_identity_invalid");
        assert!(models[0].integrity.is_none());
        config.embedding.model = alias;
        config.query.local_reranker = Some(crate::config::LocalRerankerConfig {
            endpoint: "http://127.0.0.1:6998/v1/rerank".into(),
            model: "synthetic/unmanaged-reranker".into(),
            revision: "synthetic-revision".into(),
            api_key_env: "CORTANA_SYNTHETIC_RERANKER".into(),
            request_timeout_seconds: 1,
        });
        let (check, models) =
            inspect_with_keys(&config, &keys, budget(), &DownloadCancellation::default()).await;
        assert_eq!(check.state, DoctorState::NotChecked);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].state, DoctorState::Passed);
        assert_eq!(models[1].role, "reranker");
        assert_eq!(models[1].code, "model_selection_not_managed");
    }
}
