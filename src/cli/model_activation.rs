use super::{ModelActivationArgs, NativeRuntimeBackend, RuntimeEnvironmentBackend};
use anyhow::{Context, Result, ensure};
use cortana::{
    config::{
        EmbeddingConfig, EmbeddingServiceConfig, LocalRerankerConfig, MANAGED_RERANKER_ENDPOINT,
        ManagedNativeRuntime, ManagedRuntimeConfig, RerankerServiceConfig,
    },
    embed::OpenAiEmbedder,
    hardware,
    model_catalog::{ModelBackend, ModelTask, VerifiedModelCatalog},
    model_download::{DownloadCancellation, ModelDownloadStore},
    model_recommendation::{self, ModelRecommendation, StackRecommendation},
    model_runtime::{self, ManagedModelSelection},
    runtime_environment::VerifiedModelEnvironment,
    store::{DoctorGenerationState, DoctorStoreCode, probe_database_integrity_with_generation},
    util::sha256_hex,
};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
pub(super) struct ActivationPlan {
    contract_version: &'static str,
    catalog_digest: String,
    data_directory: PathBuf,
    embedding: EmbeddingConfig,
    local_reranker: LocalRerankerConfig,
    reranker_service: RerankerServiceConfig,
    #[serde(skip_serializing_if = "String::is_empty")]
    plan_digest: String,
}

pub(super) async fn prepare(
    catalog: &VerifiedModelCatalog,
    request: &ModelActivationArgs,
) -> Result<ActivationPlan> {
    let data = &request.data_dir;
    ensure!(
        data.is_absolute() && data.canonicalize()? == *data,
        "model_activation_destination_invalid"
    );
    let platform = super::models::current_model_platform()?;
    ensure!(
        matches!(
            (std::env::consts::OS, std::env::consts::ARCH),
            ("linux", "x86_64") | ("macos", "aarch64") | ("windows", "x86_64")
        ),
        "managed_native_runtime_platform_unavailable"
    );
    let backend = match request.embedding_backend {
        NativeRuntimeBackend::Cpu => ModelBackend::Cpu,
        NativeRuntimeBackend::Metal => ModelBackend::Metal,
    };
    let report = hardware::probe(data).await;
    let recommendations = model_recommendation::recommend(&report, catalog);
    let fits = |pair: &&StackRecommendation| {
        pair.embedding.model_id == request.embedding_model
            && pair.embedding.quantization == request.embedding_quantization
            && pair.embedding.backend == backend
            && pair.embedding.runtime == "llama-cpp"
            && pair.reranker.model_id == request.reranker_model
            && pair.reranker.quantization == request.reranker_quantization
            && pair.reranker.backend == ModelBackend::Cpu
            && pair.reranker.runtime == "sentence-transformers"
    };
    let pair = recommendations
        .stacks
        .iter()
        .chain(recommendations.cpu_fallback.stack.iter())
        .find(fits)
        .context("model_activation_pair_unavailable")?;
    let embed_selection = selection(catalog, &pair.embedding, ModelTask::Embed);
    let rerank_selection = selection(catalog, &pair.reranker, ModelTask::Rerank);
    let store = ModelDownloadStore::open(data, 0)?;
    let cancellation = DownloadCancellation::default();
    let embedding =
        model_runtime::resolve(&store, catalog, &embed_selection, platform, &cancellation).await?;
    let reranker =
        model_runtime::resolve(&store, catalog, &rerank_selection, platform, &cancellation).await?;
    let [model] = embedding.model().files() else {
        anyhow::bail!("managed_native_runtime_requires_one_gguf");
    };
    ensure!(
        model.path().extension().is_some_and(|ext| ext == "gguf"),
        "managed_native_runtime_requires_one_gguf"
    );
    let (runtime, _runtime_lease) =
        super::runtime_native::installed_package(data, request.embedding_backend).await?;
    let environment = super::runtime_environment::prepare(
        data,
        &request.resources,
        RuntimeEnvironmentBackend::Cpu,
    )
    .await?;
    let pin = &environment["worker"];
    let environment_id = pin["plan_digest"]
        .as_str()
        .context("model_activation_environment_invalid")?;
    let adapter_sha256 = pin["adapter_sha256"]
        .as_str()
        .context("model_activation_environment_invalid")?;
    let _python = VerifiedModelEnvironment::open(data, environment_id, "cpu", adapter_sha256)?;

    let embedding_service = EmbeddingServiceConfig {
        managed: Some(ManagedRuntimeConfig {
            selection: embed_selection,
            environment: None,
            adapter_sha256: None,
            device_index: None,
            native: Some(ManagedNativeRuntime {
                package_id: runtime.id().into(),
                version: runtime.version().into(),
            }),
        }),
        memory_limit_mb: memory_limit(&pair.embedding),
        ..EmbeddingServiceConfig::default()
    };
    let embedding_config = EmbeddingConfig {
        model: embedding.model_alias().into(),
        dimension: embedding
            .identity()
            .dimensions
            .context("model_activation_embedding_dimension_missing")?,
        api_key_env: Some("CORTANA_MANAGED_EMBEDDING_TOKEN".into()),
        service: embedding_service,
        ..EmbeddingConfig::default()
    };
    let reranker_service = RerankerServiceConfig {
        managed: Some(ManagedRuntimeConfig {
            selection: rerank_selection,
            environment: Some(environment_id.into()),
            adapter_sha256: Some(adapter_sha256.into()),
            device_index: None,
            native: None,
        }),
        memory_limit_mb: memory_limit(&pair.reranker),
        ..RerankerServiceConfig::default()
    };
    let mut plan = ActivationPlan {
        contract_version: "cortana.model-activation.v1",
        catalog_digest: catalog.digest().into(),
        data_directory: data.clone(),
        embedding: embedding_config,
        local_reranker: LocalRerankerConfig {
            endpoint: MANAGED_RERANKER_ENDPOINT.into(),
            model: reranker.model_alias().into(),
            revision: reranker.identity().source_revision.clone(),
            api_key_env: "CORTANA_MANAGED_RERANKER_TOKEN".into(),
            request_timeout_seconds: 2,
        },
        reranker_service,
        plan_digest: String::new(),
    };
    let database = data.join("cortana.sqlite3");
    check_generation(&database, &plan.embedding)?;
    plan.plan_digest = sha256_hex(serde_json::to_vec(&plan)?);
    Ok(plan)
}

fn selection(
    catalog: &VerifiedModelCatalog,
    recommendation: &ModelRecommendation,
    task: ModelTask,
) -> ManagedModelSelection {
    ManagedModelSelection {
        catalog_digest: catalog.digest().into(),
        model_id: recommendation.model_id.clone(),
        quantization: recommendation.quantization.clone(),
        runtime: recommendation.runtime.clone(),
        backend: recommendation.backend,
        task,
        context_tokens: recommendation.context_tokens,
    }
}

fn memory_limit(recommendation: &ModelRecommendation) -> u64 {
    recommendation.ram_bytes.div_ceil(1024 * 1024)
}

fn check_generation(database: &Path, embedding: &EmbeddingConfig) -> Result<()> {
    let fingerprint = OpenAiEmbedder::fingerprint_for_config(embedding);
    let store =
        probe_database_integrity_with_generation(database, Some(embedding.dimension), &fingerprint);
    ensure!(
        allows_generation(
            store.code,
            store.embedding_generation,
            store.unrecorded_generation_is_empty,
        ),
        "model_activation_generation_conflict: choose a new data directory or review a generation migration"
    );
    Ok(())
}

fn allows_generation(
    code: DoctorStoreCode,
    state: DoctorGenerationState,
    unrecorded_is_empty: bool,
) -> bool {
    code == DoctorStoreCode::Missing
        || (code == DoctorStoreCode::SampleOk
            && (state == DoctorGenerationState::Matching
                || (state == DoctorGenerationState::Unrecorded && unrecorded_is_empty)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_preserves_the_existing_embedding_generation() {
        assert!(allows_generation(
            DoctorStoreCode::Missing,
            DoctorGenerationState::NotChecked,
            false,
        ));
        assert!(allows_generation(
            DoctorStoreCode::SampleOk,
            DoctorGenerationState::Matching,
            false,
        ));
        assert!(!allows_generation(
            DoctorStoreCode::SampleOk,
            DoctorGenerationState::Mismatch,
            false,
        ));
        assert!(!allows_generation(
            DoctorStoreCode::SampleOk,
            DoctorGenerationState::Unrecorded,
            false,
        ));
        assert!(allows_generation(
            DoctorStoreCode::SampleOk,
            DoctorGenerationState::Unrecorded,
            true,
        ));
        assert!(!allows_generation(
            DoctorStoreCode::Unreadable,
            DoctorGenerationState::Matching,
            false,
        ));
    }
}
