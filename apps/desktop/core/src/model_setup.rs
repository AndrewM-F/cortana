use crate::{cli::CortanaCli, settings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
    time::Duration,
};

static PLAN_REQUEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn load(cli: &CortanaCli, config: &Path) -> Result<Value, String> {
    let _request = PLAN_REQUEST
        .try_lock()
        .map_err(|_| "Model setup choices are already being checked.")?;
    let data = data_directory(config)?;
    let output = cli
        .run(
            [
                "models".as_ref(),
                "--release-catalog".as_ref(),
                "setup-plan".as_ref(),
                "--data-dir".as_ref(),
                data.as_os_str(),
            ],
            MAX_INPUT_BYTES + 1,
            Duration::from_secs(20),
        )
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !output.success {
        return Err(UNAVAILABLE.into());
    }
    let mut report = decode(&output.stdout)?;
    report["data_directory_fingerprint"] = data_directory_fingerprint(&data).into();
    if serde_json::to_vec(&report).map_err(|_| UNAVAILABLE)?.len() > MAX_OUTPUT_BYTES {
        return Err(UNAVAILABLE.into());
    }
    Ok(report)
}

pub(crate) fn data_directory(config: &Path) -> Result<PathBuf, String> {
    let settings = settings::load_without_secret_states_at(config).map_err(|_| UNAVAILABLE)?;
    let data = PathBuf::from(settings.runtime.data_dir);
    if !data.is_absolute()
        || data.file_name().is_none()
        || data.as_os_str().as_encoded_bytes().len() > 4096
        || data.components().count() > 64
        || data
            .components()
            .any(|p| matches!(p, Component::CurDir | Component::ParentDir))
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(data)
}

pub(crate) fn data_directory_fingerprint(data: &Path) -> String {
    let mut hash = Sha256::new();
    hash.update(b"cortana.model-setup.directory.v1\0");
    hash.update(data.as_os_str().as_encoded_bytes());
    format!("{:x}", hash.finalize())
}

pub(crate) fn valid_digest(value: &str) -> bool {
    hex(value, 64)
}

const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const UNAVAILABLE: &str =
    "Model setup choices are unavailable. Check the release catalog and retry.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    contract_version: String,
    catalog_digest: String,
    hardware: Value,
    catalog: Catalog,
    recommendations: Recommendations,
}
#[derive(Deserialize)]
struct Catalog {
    contract_version: String,
    models: Vec<Model>,
}
#[derive(Deserialize)]
struct Model {
    id: String,
    source_revision: String,
    task: String,
    quality_rank: u16,
    dimensions: Option<usize>,
    max_tokens: usize,
    license: License,
    quantizations: Vec<Variant>,
}
#[derive(Deserialize, Serialize)]
struct License {
    id: String,
    url: String,
    requires_acceptance: bool,
}
#[derive(Deserialize)]
struct Variant {
    name: String,
    size_bytes: u64,
    runtimes: Vec<String>,
    backends: Vec<String>,
    platforms: Vec<Platform>,
}
#[derive(Deserialize)]
struct Platform {
    os: String,
    architecture: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recommendations {
    contract_version: String,
    catalog_digest: String,
    ram_budget_bytes: Option<u64>,
    stacks: Vec<Stack>,
    cpu_fallback: Fallback,
    blocked_reasons: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fallback {
    stack: Option<Stack>,
    unavailable_reason: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stack {
    embedding: Choice,
    reranker: Choice,
    ram_bytes: u64,
    download_bytes: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    model_id: String,
    quantization: String,
    runtime: String,
    backend: String,
    gpu_index: Option<usize>,
    context_tokens: usize,
    download_bytes: u64,
    ram_bytes: u64,
    vram_bytes: u64,
    quality_rank: u16,
    license_acceptance_required: bool,
    reason: String,
}

fn text(value: &str, maximum: usize) -> bool {
    !value.is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}
fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn project_choice(input: &Input, choice: &Choice, task: &str) -> Result<Value, String> {
    let model = input
        .catalog
        .models
        .iter()
        .find(|model| model.id == choice.model_id)
        .ok_or(UNAVAILABLE)?;
    let variant = model
        .quantizations
        .iter()
        .find(|variant| variant.name == choice.quantization)
        .ok_or(UNAVAILABLE)?;
    let gpu_count = input.hardware["gpus"].as_array().map_or(0, Vec::len);
    let url = reqwest::Url::parse(&model.license.url).map_err(|_| UNAVAILABLE)?;
    if model.task != task
        || !text(&model.id, 128)
        || !(hex(&model.source_revision, 40) || hex(&model.source_revision, 64))
        || !text(&model.license.id, 128)
        || !text(&model.license.url, 4096)
        || url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || (task == "embed" && !model.dimensions.is_some_and(|v| (1..=65_536).contains(&v)))
        || (task == "rerank" && model.dimensions.is_some())
        || choice.quality_rank == 0
        || choice.quality_rank != model.quality_rank
        || choice.license_acceptance_required != model.license.requires_acceptance
        || !text(&choice.quantization, 64)
        || !text(&choice.runtime, 64)
        || !text(&choice.reason, 1024)
        || !["cpu", "metal", "cuda", "rocm", "vulkan", "openvino", "mlx"]
            .contains(&choice.backend.as_str())
        || !variant.runtimes.contains(&choice.runtime)
        || !variant.backends.contains(&choice.backend)
        || !variant
            .platforms
            .iter()
            .any(|p| p.os == std::env::consts::OS && p.architecture == std::env::consts::ARCH)
        || choice.context_tokens == 0
        || choice.context_tokens > model.max_tokens
        || choice.context_tokens > 2048
        || choice.download_bytes == 0
        || choice.download_bytes != variant.size_bytes
        || [choice.download_bytes, choice.ram_bytes, choice.vram_bytes]
            .into_iter()
            .any(|v| v > MAX_SAFE_INTEGER)
        || choice.ram_bytes == 0
        || (matches!(choice.backend.as_str(), "cpu" | "openvino") != choice.gpu_index.is_none())
        || (choice.gpu_index.is_none() && choice.vram_bytes != 0)
        || !input.hardware["backends"]
            .as_array()
            .is_some_and(|backends| {
                backends.iter().any(|backend| {
                    backend["name"] == choice.backend && backend["availability"] == "available"
                })
            })
        || choice.gpu_index.is_some_and(|index| index >= gpu_count)
    {
        return Err(UNAVAILABLE.into());
    }
    let mut result = serde_json::to_value(choice).map_err(|_| UNAVAILABLE)?;
    result["source_revision"] = model.source_revision.clone().into();
    result["dimensions"] = json!(model.dimensions);
    result["license"] = serde_json::to_value(&model.license).map_err(|_| UNAVAILABLE)?;
    Ok(result)
}
fn project_stack(input: &Input, stack: &Stack) -> Result<Value, String> {
    let budget = input.recommendations.ram_budget_bytes.ok_or(UNAVAILABLE)?;
    let disk = input.hardware["disk_available_bytes"]
        .as_u64()
        .ok_or(UNAVAILABLE)?;
    if stack
        .embedding
        .ram_bytes
        .checked_add(stack.reranker.ram_bytes)
        != Some(stack.ram_bytes)
        || stack
            .embedding
            .download_bytes
            .checked_add(stack.reranker.download_bytes)
            != Some(stack.download_bytes)
        || stack.ram_bytes > budget
        || budget > MAX_SAFE_INTEGER
        || stack
            .download_bytes
            .checked_add(1024 * 1024 * 1024)
            .is_none_or(|v| v > disk)
    {
        return Err(UNAVAILABLE.into());
    }
    for (index, gpu) in input.hardware["gpus"]
        .as_array()
        .ok_or(UNAVAILABLE)?
        .iter()
        .enumerate()
    {
        let children = [&stack.embedding, &stack.reranker];
        if !children.iter().any(|child| child.gpu_index == Some(index)) {
            continue;
        }
        let capacity = gpu["total_memory_bytes"]
            .as_u64()
            .zip(gpu["available_memory_bytes"].as_u64())
            .map(|(total, available)| available.min(total) / 5 * 4)
            .ok_or(UNAVAILABLE)?;
        let used = if gpu["unified_memory"] == true {
            stack.ram_bytes
        } else {
            children
                .iter()
                .filter(|child| child.gpu_index == Some(index))
                .try_fold(0_u64, |sum, child| sum.checked_add(child.vram_bytes))
                .ok_or(UNAVAILABLE)?
        };
        if used > capacity {
            return Err(UNAVAILABLE.into());
        }
    }
    Ok(
        json!({"embedding":project_choice(input,&stack.embedding,"embed")?,
        "reranker":project_choice(input,&stack.reranker,"rerank")?,
        "ram_bytes":stack.ram_bytes,"download_bytes":stack.download_bytes}),
    )
}
fn decode(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(UNAVAILABLE.into());
    }
    let input: Input = serde_json::from_slice(bytes).map_err(|_| UNAVAILABLE)?;
    if input.contract_version != "cortana.model-setup.v1"
        || !hex(&input.catalog_digest, 64)
        || input.catalog.contract_version != "cortana.model-catalog.v1"
        || input.catalog.models.is_empty()
        || input.catalog.models.len() > 256
        || input.recommendations.contract_version != "cortana.model-recommendations.v1"
        || input.recommendations.catalog_digest != input.catalog_digest
        || input.recommendations.stacks.len() > 12
        || input.recommendations.blocked_reasons.len() > 64
        || input
            .recommendations
            .blocked_reasons
            .iter()
            .any(|v| !text(v, 1024))
        || input
            .recommendations
            .cpu_fallback
            .unavailable_reason
            .as_deref()
            .is_some_and(|v| !text(v, 1024))
    {
        return Err(UNAVAILABLE.into());
    }
    let mut ids = BTreeSet::new();
    if input
        .catalog
        .models
        .iter()
        .any(|model| !ids.insert(&model.id))
    {
        return Err(UNAVAILABLE.into());
    }
    let hardware =
        crate::hardware::decode(&serde_json::to_vec(&input.hardware).map_err(|_| UNAVAILABLE)?)?;
    let detected_ram_budget = input.hardware["memory"]["total_bytes"]
        .as_u64()
        .zip(input.hardware["memory"]["available_bytes"].as_u64())
        .map(|(total, available)| {
            total
                .saturating_sub(1024 * 1024 * 1024)
                .min(available.min(total) / 5 * 4)
        });
    if input
        .recommendations
        .ram_budget_bytes
        .is_some_and(|budget| detected_ram_budget.is_none_or(|detected| budget > detected))
        || input.recommendations.cpu_fallback.stack.is_some()
            == input
                .recommendations
                .cpu_fallback
                .unavailable_reason
                .is_some()
        || input
            .recommendations
            .cpu_fallback
            .stack
            .as_ref()
            .is_some_and(|stack| {
                stack.embedding.backend != "cpu" || stack.reranker.backend != "cpu"
            })
        || (input.recommendations.stacks.is_empty()
            && input.recommendations.blocked_reasons.is_empty())
    {
        return Err(UNAVAILABLE.into());
    }
    let stacks = input
        .recommendations
        .stacks
        .iter()
        .map(|stack| project_stack(&input, stack))
        .collect::<Result<Vec<_>, _>>()?;
    let fallback = input
        .recommendations
        .cpu_fallback
        .stack
        .as_ref()
        .map(|stack| project_stack(&input, stack))
        .transpose()?;
    let result = json!({"contract_version":"cortana.desktop-model-setup.v1","catalog_digest":input.catalog_digest,
        "hardware":hardware,"ram_budget_bytes":input.recommendations.ram_budget_bytes,"stacks":stacks,
        "cpu_fallback":{"stack":fallback,"unavailable_reason":input.recommendations.cpu_fallback.unavailable_reason},
        "blocked_reasons":input.recommendations.blocked_reasons});
    if serde_json::to_vec(&result).map_err(|_| UNAVAILABLE)?.len() > MAX_OUTPUT_BYTES {
        return Err(UNAVAILABLE.into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture() -> Value {
        let models = ["embed", "rerank"].into_iter().map(|task| json!({
            "id":format!("Synthetic/{task}"),"source_revision":"a".repeat(40),"task":task,
            "quality_rank":1,"dimensions":if task=="embed" {Some(4)} else {None},"max_tokens":512,
            "license":{"id":"Synthetic-License","url":"https://models.example.invalid/license","requires_acceptance":true},
            "supported_runtimes":["candle"],"supported_backends":["cpu"],
            "quantizations":[{"name":"f32","size_bytes":1024,"runtimes":["candle"],"backends":["cpu"],
                "platforms":[{"os":std::env::consts::OS,"architecture":std::env::consts::ARCH}],
                "files":[{"name":"model.bin","url":"https://models.example.invalid/model.bin","size_bytes":1024,"sha256":"b".repeat(64)}]}]
        })).collect::<Vec<_>>();
        let choice = |task| {
            json!({"model_id":format!("Synthetic/{task}"),"quantization":"f32",
            "runtime":"candle","backend":"cpu","gpu_index":null,"context_tokens":128,
            "download_bytes":1024,"ram_bytes":1_073_741_824_u64,"vram_bytes":0,"quality_rank":1,
            "license_acceptance_required":true,"reason":"Fits the synthetic CPU budget"})
        };
        let stack = json!({"embedding":choice("embed"),"reranker":choice("rerank"),"ram_bytes":2_147_483_648_u64,"download_bytes":2048});
        json!({"contract_version":"cortana.model-setup.v1","catalog_digest":"c".repeat(64),
            "catalog":{"contract_version":"cortana.model-catalog.v1","models":models},
            "hardware":{"contract_version":"cortana.hardware.v1","os":std::env::consts::OS,"arch":std::env::consts::ARCH,
                "cpu":{"model":"Synthetic CPU","logical_cores":4},"memory":{"total_bytes":8_589_934_592_u64,"available_bytes":6_442_450_944_u64},
                "disk_available_bytes":10_737_418_240_u64,"gpus":[],"backends":[{"name":"cpu","availability":"available","version":null}],"warnings":[]},
            "recommendations":{"contract_version":"cortana.model-recommendations.v1","catalog_digest":"c".repeat(64),
                "ram_budget_bytes":4_294_967_296_u64,"stacks":[stack.clone()],"cpu_fallback":{"stack":stack,"unavailable_reason":null},"blocked_reasons":[]}})
    }

    #[test]
    fn setup_plan_projects_metadata_without_artifact_locations() {
        let report = decode(&serde_json::to_vec(&fixture()).unwrap()).unwrap();
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["contract_version"], "cortana.desktop-model-setup.v1");
        assert_eq!(
            value["stacks"][0]["embedding"]["license"]["id"],
            "Synthetic-License"
        );
        assert_eq!(
            value["stacks"][0]["embedding"]["source_revision"],
            "a".repeat(40)
        );
        assert_eq!(value["stacks"][0]["embedding"]["dimensions"], 4);
        assert!(!serde_json::to_string(&value).unwrap().contains("model.bin"));
    }
    #[test]
    fn setup_plan_rejects_reservations_beyond_detected_memory() {
        let mut value = fixture();
        value["hardware"]["memory"]["total_bytes"] = json!(1_073_741_824_u64);
        value["hardware"]["memory"]["available_bytes"] = json!(1_073_741_824_u64);
        assert!(
            decode(&serde_json::to_vec(&value).unwrap()).is_err(),
            "a claimed budget cannot exceed detected RAM"
        );
    }

    #[test]
    fn setup_plan_rejects_combined_gpu_reservations_beyond_detected_capacity() {
        let mut value = fixture();
        value["hardware"]["gpus"] = json!([{"vendor":"synthetic","model":"Synthetic GPU",
            "total_memory_bytes":1_073_741_824_u64,"available_memory_bytes":1_073_741_824_u64,"unified_memory":false}]);
        value["hardware"]["backends"] = json!([
            {"name":"cpu","availability":"available","version":null},
            {"name":"cuda","availability":"available","version":null}
        ]);
        for model in value["catalog"]["models"].as_array_mut().unwrap() {
            model["supported_backends"] = json!(["cpu", "cuda"]);
            model["quantizations"][0]["backends"] = json!(["cpu", "cuda"]);
        }
        for role in ["embedding", "reranker"] {
            value["recommendations"]["stacks"][0][role]["backend"] = "cuda".into();
            value["recommendations"]["stacks"][0][role]["gpu_index"] = 0.into();
            value["recommendations"]["stacks"][0][role]["vram_bytes"] = json!(734_003_200_u64);
        }
        assert!(
            decode(&serde_json::to_vec(&value).unwrap()).is_err(),
            "both children must fit the same GPU"
        );
    }
    #[test]
    fn setup_plan_rejects_stale_or_inconsistent_choices() {
        let cases = [
            ("/recommendations/catalog_digest", json!("d".repeat(64))),
            ("/contract_version", json!("foreign")),
            (
                "/recommendations/stacks/0/embedding/model_id",
                json!("Synthetic/missing"),
            ),
            (
                "/recommendations/stacks/0/embedding/quantization",
                json!("missing"),
            ),
            (
                "/recommendations/stacks/0/embedding/context_tokens",
                json!(4096),
            ),
            (
                "/recommendations/stacks/0/embedding/download_bytes",
                json!(2048),
            ),
            (
                "/catalog/models/0/license/url",
                json!("javascript:alert(1)"),
            ),
            (
                "/catalog/models/0/license/requires_acceptance",
                json!(false),
            ),
            (
                "/recommendations/cpu_fallback/unavailable_reason",
                json!("ambiguous fallback"),
            ),
        ];
        for (pointer, replacement) in cases {
            let mut value = fixture();
            *value.pointer_mut(pointer).unwrap() = replacement;
            assert!(
                decode(&serde_json::to_vec(&value).unwrap()).is_err(),
                "{pointer}"
            );
        }
        let mut value = fixture();
        value["catalog"]["models"] = json!([
            value["catalog"]["models"][0].clone(),
            value["catalog"]["models"][0].clone()
        ]);
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        assert!(decode(&vec![b' '; MAX_INPUT_BYTES + 1]).is_err());
    }

    #[test]
    fn setup_plan_preserves_blocked_unknown_capacity_without_inventing_choices() {
        let mut value = fixture();
        value["hardware"]["memory"]["available_bytes"] = Value::Null;
        value["recommendations"]["ram_budget_bytes"] = Value::Null;
        value["recommendations"]["stacks"] = json!([]);
        value["recommendations"]["cpu_fallback"] =
            json!({"stack":null,"unavailable_reason":"hardware_memory_unknown"});
        value["recommendations"]["blocked_reasons"] = json!(["hardware_memory_unknown"]);
        let result = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(result["ram_budget_bytes"].is_null());
        assert_eq!(result["stacks"], json!([]));
        assert_eq!(
            result["blocked_reasons"],
            json!(["hardware_memory_unknown"])
        );
    }

    #[test]
    fn setup_plan_reserves_combined_host_memory_on_a_unified_gpu() {
        let mut value = fixture();
        value["hardware"]["gpus"] = json!([{"vendor":"synthetic","model":"Synthetic unified GPU",
            "total_memory_bytes":2_147_483_648_u64,"available_memory_bytes":2_147_483_648_u64,"unified_memory":true}]);
        value["hardware"]["backends"] = json!([
            {"name":"cpu","availability":"available","version":null},
            {"name":"vulkan","availability":"available","version":null}]);
        value["catalog"]["models"][0]["supported_backends"] = json!(["cpu", "vulkan"]);
        value["catalog"]["models"][0]["quantizations"][0]["backends"] = json!(["cpu", "vulkan"]);
        let embedding = &mut value["recommendations"]["stacks"][0]["embedding"];
        embedding["backend"] = "vulkan".into();
        embedding["gpu_index"] = 0.into();
        embedding["vram_bytes"] = json!(734_003_200_u64);
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
    }

    #[tokio::test]
    async fn setup_plan_rejects_overlap_before_reading_settings_or_starting_the_cli() {
        let _request = PLAN_REQUEST.lock().await;
        let directory = tempfile::tempdir().unwrap();
        let result = load(
            &CortanaCli::new(directory.path().join("absent-cli")),
            &directory.path().join("absent-config"),
        )
        .await;
        assert_eq!(
            result.unwrap_err(),
            "Model setup choices are already being checked."
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
    #[test]
    fn setup_plan_preserves_a_distinct_cpu_fallback_beside_twelve_ranked_pairs() {
        let mut value = fixture();
        for model in value["catalog"]["models"].as_array_mut().unwrap() {
            let original = model["quantizations"][0].clone();
            for index in 0..12 {
                let mut variant = original.clone();
                variant["name"] = format!("ranked-{index}").into();
                model["quantizations"].as_array_mut().unwrap().push(variant);
            }
        }
        let original = value["recommendations"]["stacks"][0].clone();
        value["recommendations"]["stacks"] = (0..12)
            .map(|index| {
                let mut stack = original.clone();
                for role in ["embedding", "reranker"] {
                    stack[role]["quantization"] = format!("ranked-{index}").into();
                }
                stack
            })
            .collect::<Vec<_>>()
            .into();
        let result = decode(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(result["stacks"].as_array().unwrap().len(), 12);
        assert_eq!(
            result["cpu_fallback"]["stack"]["embedding"]["quantization"],
            "f32"
        );
        assert!(serde_json::to_vec(&result).unwrap().len() <= MAX_OUTPUT_BYTES);
    }
    #[test]
    fn storage_identity_is_stable_and_changes_with_the_owned_directory() {
        let root = tempfile::tempdir().unwrap();
        let a = data_directory_fingerprint(&root.path().join("a"));
        assert!(valid_digest(&a));
        assert_eq!(a, data_directory_fingerprint(&root.path().join("a")));
        assert_ne!(a, data_directory_fingerprint(&root.path().join("b")));
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
