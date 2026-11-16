use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{
    model_catalog::{ModelBackend, ModelPlatform, ModelTask, VerifiedModelCatalog},
    model_download::{
        DownloadCancellation, ModelDownloadStore, VerifiedInstalledModel, VerifiedModelUse,
    },
    util::sha256_hex,
};

pub const IDENTITY_CONTRACT: &str = "cortana.managed-model.v1";
pub const MAX_MANAGED_CONTEXT_TOKENS: usize = 32_768;

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedModelSelection {
    pub catalog_digest: String,
    pub model_id: String,
    pub quantization: String,
    pub runtime: String,
    pub backend: ModelBackend,
    pub task: ModelTask,
    pub context_tokens: usize,
}

/// Identity metadata is not an artifact-integrity proof. Resolve it before use.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedModelIdentity {
    pub contract_version: String,
    pub catalog_digest: String,
    pub model_id: String,
    pub source_revision: String,
    pub quantization: String,
    pub runtime: String,
    pub backend: ModelBackend,
    pub task: ModelTask,
    pub dimensions: Option<usize>,
    pub max_tokens: usize,
}

impl ManagedModelIdentity {
    pub fn model_alias(&self) -> Result<String> {
        let bytes = serde_json::to_vec(&(
            &self.contract_version,
            &self.catalog_digest,
            &self.model_id,
            &self.source_revision,
            &self.quantization,
            &self.runtime,
            self.backend,
            self.task,
            self.dimensions,
            self.max_tokens,
        ))?;
        Ok(format!("cortana-managed/{}", sha256_hex(bytes)))
    }
}

#[must_use = "retain this binding throughout runtime model use"]
pub struct VerifiedRuntimeBinding {
    identity: ManagedModelIdentity,
    alias: String,
    model: VerifiedModelUse,
}

impl VerifiedRuntimeBinding {
    pub fn identity(&self) -> &ManagedModelIdentity {
        &self.identity
    }
    pub fn model_alias(&self) -> &str {
        &self.alias
    }
    pub fn model(&self) -> &VerifiedInstalledModel {
        self.model.model()
    }

    #[cfg(unix)]
    pub fn inherited_lease_fd(&mut self) -> std::os::fd::RawFd {
        self.model.inherited_lease_fd()
    }
}

/// Recheck signed selection, consent, receipts and all hashes at each runtime start.
pub async fn resolve(
    store: &ModelDownloadStore,
    catalog: &VerifiedModelCatalog,
    selection: &ManagedModelSelection,
    platform: ModelPlatform,
    cancellation: &DownloadCancellation,
) -> Result<VerifiedRuntimeBinding> {
    anyhow::ensure!(
        selection.catalog_digest == catalog.digest(),
        "model_runtime_catalog_mismatch"
    );
    let model = catalog
        .catalog()
        .models
        .iter()
        .find(|model| model.id == selection.model_id)
        .ok_or_else(|| anyhow::anyhow!("model_runtime_model_missing"))?;
    let variant = model
        .quantizations
        .iter()
        .find(|variant| variant.name == selection.quantization)
        .ok_or_else(|| anyhow::anyhow!("model_runtime_variant_missing"))?;
    anyhow::ensure!(
        model.task == selection.task
            && variant.runtimes.contains(&selection.runtime)
            && variant.backends.contains(&selection.backend)
            && (1..=model.max_tokens.min(MAX_MANAGED_CONTEXT_TOKENS))
                .contains(&selection.context_tokens),
        "model_runtime_selection_mismatch"
    );
    let verified = store
        .verify_for_runtime(
            catalog,
            &selection.model_id,
            &selection.quantization,
            platform,
            cancellation,
        )
        .await?;
    let identity = ManagedModelIdentity {
        contract_version: IDENTITY_CONTRACT.into(),
        catalog_digest: catalog.digest().into(),
        model_id: model.id.clone(),
        source_revision: model.source_revision.clone(),
        quantization: variant.name.clone(),
        runtime: selection.runtime.clone(),
        backend: selection.backend,
        task: model.task,
        dimensions: model.dimensions,
        max_tokens: selection.context_tokens,
    };
    let alias = identity.model_alias()?;
    Ok(VerifiedRuntimeBinding {
        identity,
        alias,
        model: verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_alias_matches_the_cross_language_vector_and_changes_with_model_identity() {
        let vector: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/managed-model-identity.synthetic.json"
        ))
        .unwrap();
        let identity: ManagedModelIdentity =
            serde_json::from_value(vector["identity"].clone()).unwrap();
        assert_eq!(vector["max_context_tokens"], MAX_MANAGED_CONTEXT_TOKENS);
        let alias = identity.model_alias().unwrap();
        assert_eq!(alias, vector["model_alias"].as_str().unwrap());
        for (key, value) in [
            ("catalog_digest", serde_json::json!("b".repeat(64))),
            ("source_revision", serde_json::json!("c".repeat(40))),
            ("quantization", serde_json::json!("int8")),
            ("runtime", serde_json::json!("mlx")),
            ("backend", serde_json::json!("metal")),
            ("dimensions", serde_json::json!(3)),
            ("max_tokens", serde_json::json!(8)),
        ] {
            let mut changed = vector["identity"].clone();
            changed[key] = value;
            let other: ManagedModelIdentity = serde_json::from_value(changed).unwrap();
            assert_ne!(alias, other.model_alias().unwrap(), "{key}");
        }
    }
}
