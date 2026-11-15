use super::*;
use cortana::model_catalog::{ModelArchitecture, ModelOperatingSystem, ModelPlatform};
use cortana::model_download::{DownloadCancellation, ModelDownloadStore};

fn current_model_platform() -> Result<ModelPlatform> {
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

pub(crate) async fn manage_models(
    catalog_path: &std::path::Path,
    action: &ModelAction,
) -> Result<()> {
    let catalog = cortana::model_catalog::load_signed_model_catalog(
        catalog_path,
        &cortana::addon::release_trusted_keys(),
    )
    .context("model_catalog_invalid: a valid release-signed catalog is required")?;
    match action {
        ModelAction::List => println!("{}", serde_json::to_string_pretty(catalog.catalog())?),
        ModelAction::Recommend { data_dir } => {
            let directory = data_dir
                .clone()
                .unwrap_or_else(|| dirs::data_local_dir().unwrap_or_else(std::env::temp_dir));
            let recommendations = recommend_at(&catalog, &directory).await;
            println!("{}", serde_json::to_string_pretty(&recommendations)?);
        }
        ModelAction::AcceptLicense {
            model,
            data_dir,
            accept,
        } => {
            anyhow::ensure!(*accept, "model_license_acceptance_required");
            let accepted = model_store(data_dir)?.accept_license(&catalog, model)?;
            println!(
                "{}",
                serde_json::json!({"model_id": model, "catalog_digest": catalog.digest(), "accepted_at_unix_ms": accepted})
            );
        }
        ModelAction::Status { model, data_dir } => {
            let status = model_store(data_dir)?.status(&catalog, model)?;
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
                &catalog,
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
                &catalog,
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
