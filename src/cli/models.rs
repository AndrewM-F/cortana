use super::*;
use cortana::model_catalog::{ModelArchitecture, ModelOperatingSystem, ModelPlatform};
use cortana::model_download::{DownloadCancellation, ModelDownloadStore};

pub(super) fn current_model_platform() -> Result<ModelPlatform> {
    let os = match std::env::consts::OS {
        "macos" => ModelOperatingSystem::Macos,
        "linux" => ModelOperatingSystem::Linux,
        "windows" => ModelOperatingSystem::Windows,
        _ => anyhow::bail!("model_download_platform_unsupported"),
    };
    let architecture = match std::env::consts::ARCH {
        "x86_64" => ModelArchitecture::X86_64,
        "aarch64" => ModelArchitecture::Aarch64,
        _ => anyhow::bail!("model_download_platform_unsupported"),
    };
    Ok(ModelPlatform { os, architecture })
}

fn model_store(directory: &std::path::Path) -> Result<ModelDownloadStore> {
    ModelDownloadStore::open(directory, 1024 * 1024 * 1024)
}

async fn recommend_at(
    catalog: &cortana::model_catalog::VerifiedModelCatalog,
    directory: &std::path::Path,
) -> cortana::model_recommendation::ModelRecommendations {
    let hardware = cortana::hardware::probe(directory).await;
    cortana::model_recommendation::recommend(&hardware, catalog)
}

async fn setup_plan_at(
    catalog: &cortana::model_catalog::VerifiedModelCatalog,
    directory: &std::path::Path,
) -> serde_json::Value {
    let hardware = cortana::hardware::probe(directory).await;
    let recommendations = cortana::model_recommendation::recommend(&hardware, catalog);
    serde_json::json!({
        "contract_version": "cortana.model-setup.v1",
        "catalog_digest": catalog.digest(),
        "catalog": catalog.catalog(),
        "hardware": hardware,
        "recommendations": recommendations,
    })
}

pub(crate) async fn manage_models(source: &ModelCatalogSource, action: &ModelAction) -> Result<()> {
    anyhow::ensure!(
        usize::from(source.path.is_some())
            + usize::from(source.release_catalog)
            + usize::from(source.cached_catalog.is_some())
            == 1
            && source.model_data_dir.is_some() == source.cached_catalog.is_some(),
        "model_catalog_source_required"
    );
    if let ModelAction::ActivationPlan { selection } = action {
        anyhow::ensure!(
            source.cached_catalog.is_some()
                && source.model_data_dir.as_ref() == Some(&selection.data_dir),
            "model_activation_cached_catalog_required"
        );
    }
    let catalog = if let Some(path) = source.path.as_deref() {
        cortana::model_catalog::load_signed_model_catalog(
            path,
            &cortana::addon::release_trusted_keys(),
        )
        .context("model_catalog_invalid: a valid release-signed catalog is required")?
    } else if let Some(digest) = source.cached_catalog.as_deref() {
        let data = source
            .model_data_dir
            .as_deref()
            .context("model_catalog_source_required")?;
        model_store(data)?.cached_catalog(digest, &cortana::addon::release_trusted_keys())?
    } else {
        cortana::model_catalog::fetch_release_model_catalog().await?
    };
    execute_model_action(
        &catalog,
        action,
        source.expected_catalog_digest.as_deref(),
        source.release_catalog,
    )
    .await
}

async fn execute_model_action(
    catalog: &cortana::model_catalog::VerifiedModelCatalog,
    action: &ModelAction,
    expected_digest: Option<&str>,
    release_catalog: bool,
) -> Result<()> {
    let installs = matches!(
        action,
        ModelAction::AcceptLicense { .. } | ModelAction::Download { .. }
    );
    anyhow::ensure!(
        !release_catalog || !installs || expected_digest.is_some(),
        "model_catalog_approval_required"
    );
    if let Some(expected) = expected_digest {
        anyhow::ensure!(expected == catalog.digest(), "model_catalog_approval_stale");
    }
    match action {
        ModelAction::List => println!("{}", serde_json::to_string_pretty(catalog.catalog())?),
        ModelAction::Recommend { data_dir } => {
            let directory = data_dir
                .clone()
                .unwrap_or_else(|| dirs::data_local_dir().unwrap_or_else(std::env::temp_dir));
            let recommendations = recommend_at(catalog, &directory).await;
            println!("{}", serde_json::to_string_pretty(&recommendations)?);
        }
        ModelAction::SetupPlan { data_dir } => {
            let report = setup_plan_at(catalog, data_dir).await;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        ModelAction::ActivationPlan { selection } => {
            let plan = super::model_activation::prepare(catalog, selection).await?;
            println!("{}", serde_json::to_string_pretty(&plan)?);
        }
        ModelAction::AcceptLicense {
            model,
            data_dir,
            accept,
        } => {
            anyhow::ensure!(*accept, "model_license_acceptance_required");
            let accepted = model_store(data_dir)?.accept_license(catalog, model)?;
            println!(
                "{}",
                serde_json::json!({"model_id": model, "catalog_digest": catalog.digest(), "accepted_at_unix_ms": accepted})
            );
        }
        ModelAction::Status { model, data_dir } => {
            let status = model_store(data_dir)?.status(catalog, model)?;
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"integrity": "not_verified", "status": status})
                )?
            );
        }
        ModelAction::Download { selection } => {
            let store = model_store(&selection.data_dir)?;
            let cancellation = DownloadCancellation::new();
            let token = std::env::var("CORTANA_MODEL_TOKEN").ok();
            let download = store.download(
                catalog,
                &selection.model,
                &selection.quantization,
                current_model_platform()?,
                &cancellation,
                token.as_deref(),
            );
            tokio::pin!(download);
            let result = tokio::select! {
                result = &mut download => result,
                signal = tokio::signal::ctrl_c() => {
                    signal.context("listen for download cancellation")?;
                    cancellation.cancel();
                    download.await
                }
            }?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        ModelAction::Verify { selection } => {
            let store = model_store(&selection.data_dir)?;
            let cancellation = DownloadCancellation::new();
            let verification = store.verify_for_use(
                catalog,
                &selection.model,
                &selection.quantization,
                current_model_platform()?,
                &cancellation,
            );
            tokio::pin!(verification);
            let model = tokio::select! {
                result = &mut verification => result,
                signal = tokio::signal::ctrl_c() => {
                    signal.context("listen for verification cancellation")?;
                    cancellation.cancel();
                    verification.await
                }
            }?;
            println!(
                "{}",
                serde_json::json!({"integrity": "verified", "catalog_digest": model.catalog_digest(),
                "model_id": model.model_id(), "source_revision": model.source_revision(),
                "quantization": model.quantization(), "file_count": model.files().len()})
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn installation_requires_the_previewed_catalog_before_creating_a_store() {
        use cortana::{
            addon::AddonSigningKeyConfig,
            model_catalog::{SignedModelCatalog, verify_signed_model_catalog},
        };
        let signed: SignedModelCatalog = serde_json::from_str(include_str!(
            "../../tests/fixtures/model-catalog-v1.rust-signed.synthetic.json"
        ))
        .unwrap();
        let key: AddonSigningKeyConfig = serde_json::from_str(include_str!(
            "../../tests/fixtures/model-catalog-v1.rust-public-key.synthetic.json"
        ))
        .unwrap();
        let catalog = verify_signed_model_catalog(&signed, &[key.trusted_key().unwrap()]).unwrap();
        let root = tempfile::tempdir().unwrap();
        let data = root
            .path()
            .canonicalize()
            .unwrap()
            .join("unapproved-install");
        let action = ModelAction::AcceptLicense {
            model: catalog.catalog().models[0].id.clone(),
            data_dir: data.clone(),
            accept: true,
        };
        for (expected, code) in [
            (None, "model_catalog_approval_required"),
            (Some("stale-preview-digest"), "model_catalog_approval_stale"),
        ] {
            let error = execute_model_action(&catalog, &action, expected, true)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), code);
            assert!(!data.exists());
        }
        let download = ModelAction::Download {
            selection: ModelSelection {
                model: catalog.catalog().models[0].id.clone(),
                quantization: "synthetic".into(),
                data_dir: data.clone(),
            },
        };
        for (expected, code) in [
            (None, "model_catalog_approval_required"),
            (Some("stale-preview-digest"), "model_catalog_approval_stale"),
        ] {
            assert_eq!(
                execute_model_action(&catalog, &download, expected, true)
                    .await
                    .unwrap_err()
                    .to_string(),
                code
            );
            assert!(!data.exists());
        }
        std::fs::create_dir(&data).unwrap();
        execute_model_action(&catalog, &action, Some(catalog.digest()), true)
            .await
            .unwrap();
        let accepted = model_store(&data)
            .unwrap()
            .status(&catalog, &catalog.catalog().models[0].id)
            .unwrap();
        assert!(accepted.license_accepted_at_unix_ms.is_some());
        let local = root
            .path()
            .canonicalize()
            .unwrap()
            .join("local-catalog-install");
        std::fs::create_dir(&local).unwrap();
        let local_action = ModelAction::AcceptLicense {
            model: catalog.catalog().models[0].id.clone(),
            data_dir: local.clone(),
            accept: true,
        };
        execute_model_action(&catalog, &local_action, None, false)
            .await
            .unwrap();
        assert!(
            model_store(&local)
                .unwrap()
                .status(&catalog, &catalog.catalog().models[0].id)
                .unwrap()
                .license_accepted_at_unix_ms
                .is_some()
        );
    }

    #[tokio::test]
    async fn missing_cached_catalog_fails_locally_without_creating_a_store() {
        let root = tempfile::tempdir().unwrap();
        let data = root
            .path()
            .canonicalize()
            .unwrap()
            .join("missing-offline-models");
        let source = ModelCatalogSource {
            path: None,
            release_catalog: false,
            cached_catalog: Some("a".repeat(64)),
            model_data_dir: Some(data.clone()),
            expected_catalog_digest: None,
        };
        assert_eq!(
            manage_models(&source, &ModelAction::List)
                .await
                .unwrap_err()
                .to_string(),
            "model_catalog_cache_invalid"
        );
        assert!(!data.exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn model_commands_reject_ambiguous_sources_before_any_catalog_access() {
        for (path, release) in [
            (None, false),
            (Some(std::path::Path::new("synthetic-missing.json")), true),
        ] {
            assert_eq!(
                manage_models(
                    &ModelCatalogSource {
                        path: path.map(std::path::Path::to_path_buf),
                        release_catalog: release,
                        expected_catalog_digest: None,
                        cached_catalog: None,
                        model_data_dir: None,
                    },
                    &ModelAction::List
                )
                .await
                .unwrap_err()
                .to_string(),
                "model_catalog_source_required"
            );
        }
    }

    #[tokio::test]
    async fn setup_plan_uses_one_verified_catalog_and_does_not_initialize_the_destination() {
        use cortana::{
            addon::AddonSigningKeyConfig,
            model_catalog::{SignedModelCatalog, verify_signed_model_catalog},
        };
        let signed: SignedModelCatalog = serde_json::from_str(include_str!(
            "../../tests/fixtures/model-catalog-v1.rust-signed.synthetic.json"
        ))
        .unwrap();
        let key: AddonSigningKeyConfig = serde_json::from_str(include_str!(
            "../../tests/fixtures/model-catalog-v1.rust-public-key.synthetic.json"
        ))
        .unwrap();
        let catalog = verify_signed_model_catalog(&signed, &[key.trusted_key().unwrap()]).unwrap();
        let root = tempfile::tempdir().unwrap();
        let data = root
            .path()
            .canonicalize()
            .unwrap()
            .join("uninitialized-model-setup");
        let report = setup_plan_at(&catalog, &data).await;
        assert_eq!(report["contract_version"], "cortana.model-setup.v1");
        assert_eq!(report["catalog_digest"], catalog.digest());
        assert_eq!(
            report["recommendations"]["catalog_digest"],
            catalog.digest()
        );
        assert_eq!(
            report["catalog"],
            serde_json::to_value(catalog.catalog()).unwrap()
        );
        assert_eq!(
            report["hardware"]["contract_version"],
            "cortana.hardware.v1"
        );
        assert!(!data.exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn recommendations_do_not_require_or_create_a_first_run_data_directory() {
        use cortana::{
            addon::AddonSigningKeyConfig,
            model_catalog::{SignedModelCatalog, verify_signed_model_catalog},
        };
        let signed: SignedModelCatalog = serde_json::from_str(include_str!(
            "../../tests/fixtures/model-catalog-v1.rust-signed.synthetic.json"
        ))
        .unwrap();
        let key: AddonSigningKeyConfig = serde_json::from_str(include_str!(
            "../../tests/fixtures/model-catalog-v1.rust-public-key.synthetic.json"
        ))
        .unwrap();
        let catalog = verify_signed_model_catalog(&signed, &[key.trusted_key().unwrap()]).unwrap();
        let root = tempfile::tempdir().unwrap();
        let data = root
            .path()
            .canonicalize()
            .unwrap()
            .join("uninitialized-data");
        let report = recommend_at(&catalog, &data).await;
        assert_eq!(report.contract_version, "cortana.model-recommendations.v1");
        assert_eq!(report.catalog_digest, catalog.digest());
        assert!(!data.exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
