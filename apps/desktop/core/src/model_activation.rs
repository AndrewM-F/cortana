use crate::{cli::CortanaCli, model_setup, settings};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

const CONTRACT: &str = "cortana.model-activation.v1";
const MAX_RESPONSE: usize = 64 * 1024;
/// Must match `cortana::config::MANAGED_RERANKER_ENDPOINT` in the bundled CLI.
/// Port 7000 was dropped because the macOS AirPlay Receiver listens there.
const MANAGED_RERANKER_ENDPOINT: &str = "http://127.0.0.1:6998/v1/rerank";

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Backend {
    Cpu,
    Metal,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    catalog_digest: String,
    data_directory_fingerprint: String,
    embedding_model: String,
    embedding_quantization: String,
    embedding_backend: Backend,
    reranker_model: String,
    reranker_quantization: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    contract_version: String,
    catalog_digest: String,
    data_directory: PathBuf,
    pub(crate) embedding: Value,
    pub(crate) local_reranker: Value,
    pub(crate) reranker_service: Value,
    plan_digest: String,
}

struct Prepared {
    plan: Plan,
    config_revision: String,
    approval: String,
}

impl Selection {
    fn validate(&self, data: &Path) -> Result<(), String> {
        if !model_setup::valid_digest(&self.catalog_digest)
            || model_setup::data_directory_fingerprint(data) != self.data_directory_fingerprint
            || [
                &self.embedding_model,
                &self.embedding_quantization,
                &self.reranker_model,
                &self.reranker_quantization,
            ]
            .iter()
            .any(|value| {
                value.is_empty()
                    || value.len() > 220
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_./".contains(&byte))
            })
        {
            return Err("Model activation needs a current model selection.".into());
        }
        Ok(())
    }
}

impl Plan {
    fn validate(&self, selection: &Selection, data: &Path) -> Result<(), String> {
        let valid_alias = |value: &Value| {
            value
                .as_str()
                .and_then(|alias| alias.strip_prefix("cortana-managed/"))
                .is_some_and(model_setup::valid_digest)
        };
        let embed = &self.embedding["service"]["managed"]["selection"];
        let rerank = &self.reranker_service["managed"]["selection"];
        let backend = match selection.embedding_backend {
            Backend::Cpu => "cpu",
            Backend::Metal => "metal",
        };
        if self.contract_version != CONTRACT
            || self.catalog_digest != selection.catalog_digest
            || self.data_directory != data
            || !model_setup::valid_digest(&self.plan_digest)
            || self.embedding["base_url"] != "http://127.0.0.1:6999/v1"
            || self.local_reranker["endpoint"] != MANAGED_RERANKER_ENDPOINT
            || !self.embedding["service"]["command"]
                .as_array()
                .is_some_and(Vec::is_empty)
            || !self.reranker_service["command"]
                .as_array()
                .is_some_and(Vec::is_empty)
            || !valid_alias(&self.embedding["model"])
            || !valid_alias(&self.local_reranker["model"])
            || !self.embedding["dimension"]
                .as_u64()
                .is_some_and(|n| (1..=8192).contains(&n))
            || embed["catalog_digest"] != self.catalog_digest
            || embed["task"] != "embed"
            || embed["runtime"] != "llama-cpp"
            || embed["model_id"] != selection.embedding_model
            || embed["quantization"] != selection.embedding_quantization
            || embed["backend"] != backend
            || rerank["catalog_digest"] != self.catalog_digest
            || rerank["task"] != "rerank"
            || rerank["runtime"] != "sentence-transformers"
            || rerank["backend"] != "cpu"
            || rerank["model_id"] != selection.reranker_model
            || rerank["quantization"] != selection.reranker_quantization
        {
            return Err("The activation plan does not match the selected models.".into());
        }
        Ok(())
    }
}

async fn prepare(
    cli: &CortanaCli,
    config: &Path,
    workspace: Option<&Path>,
    selection: &Selection,
) -> Result<Prepared, String> {
    let config_revision = settings::model_activation_revision(config)?;
    let data = model_setup::data_directory(config)?;
    selection.validate(&data)?;
    let resources = workspace.ok_or("Bundled model runtime resources are unavailable.")?;
    let backend = match selection.embedding_backend {
        Backend::Cpu => "cpu",
        Backend::Metal => "metal",
    };
    let args: Vec<OsString> = vec![
        "models".into(),
        "--cached-catalog".into(),
        selection.catalog_digest.clone().into(),
        "--model-data-dir".into(),
        data.clone().into_os_string(),
        "activation-plan".into(),
        "--data-dir".into(),
        data.clone().into_os_string(),
        "--resources".into(),
        resources.as_os_str().to_owned(),
        "--embedding-model".into(),
        selection.embedding_model.clone().into(),
        "--embedding-quantization".into(),
        selection.embedding_quantization.clone().into(),
        "--embedding-backend".into(),
        backend.into(),
        "--reranker-model".into(),
        selection.reranker_model.clone().into(),
        "--reranker-quantization".into(),
        selection.reranker_quantization.clone().into(),
    ];
    let output = cli
        .run(args, MAX_RESPONSE + 1, Duration::from_secs(60))
        .await?;
    if !output.success || output.stdout.len() > MAX_RESPONSE {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(if error.contains("model_activation_generation_conflict") {
            "The selected embedding model conflicts with this index. Choose a fresh data directory or review a generation migration."
        } else {
            "The runtime and model pair could not be verified. Review the model setup status."
        }.into());
    }
    let plan: Plan =
        serde_json::from_slice(&output.stdout).map_err(|_| "Invalid model activation plan.")?;
    plan.validate(selection, &data)?;
    if settings::model_activation_revision(config)? != config_revision {
        return Err("Settings changed while preparing activation. Review a fresh plan.".into());
    }
    let mut hash = Sha256::new();
    hash.update(b"cortana.desktop-model-activation.v1\0");
    hash.update(config_revision.as_bytes());
    hash.update(plan.plan_digest.as_bytes());
    let approval = format!("{:x}", hash.finalize());
    Ok(Prepared {
        plan,
        config_revision,
        approval,
    })
}

pub(crate) async fn preview(
    cli: &CortanaCli,
    config: &Path,
    workspace: Option<&Path>,
    selection: &Selection,
) -> Result<Value, String> {
    let prepared = prepare(cli, config, workspace, selection).await?;
    Ok(json!({
        "contract_version": CONTRACT,
        "plan_digest": prepared.approval,
        "embedding_model": selection.embedding_model,
        "reranker_model": selection.reranker_model,
        "embedding_backend": if matches!(selection.embedding_backend, Backend::Cpu) { "cpu" } else { "metal" },
    }))
}

pub(crate) async fn apply(
    cli: &CortanaCli,
    config: &Path,
    workspace: Option<&Path>,
    selection: &Selection,
    accepted_digest: &str,
    approved: bool,
) -> Result<Value, String> {
    if !approved || !model_setup::valid_digest(accepted_digest) {
        return Err("Model activation requires explicit approval for a current plan.".into());
    }
    let prepared = prepare(cli, config, workspace, selection).await?;
    if accepted_digest != prepared.approval {
        return Err("Model activation needs approval for this exact plan.".into());
    }
    settings::apply_model_activation(config, &prepared.config_revision, prepared.plan)?;
    Ok(json!({ "contract_version": CONTRACT, "restart_required": true }))
}
