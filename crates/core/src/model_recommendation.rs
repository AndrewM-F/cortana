use serde::{Deserialize, Serialize};

use crate::{
    hardware::{Availability, HardwareReport},
    model_catalog::{
        ModelArchitecture, ModelBackend, ModelOperatingSystem, ModelTask, VerifiedModelCatalog,
    },
};

pub const RECOMMENDATION_CONTRACT_VERSION: &str = "cortana.model-recommendations.v1";
const GIB: u64 = 1024 * 1024 * 1024;
const WORKSPACE_BYTES: u64 = GIB / 2;
const MAX_CANDIDATES_PER_TASK: usize = 64;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelRecommendation {
    pub model_id: String,
    pub quantization: String,
    pub runtime: String,
    pub backend: ModelBackend,
    pub gpu_index: Option<usize>,
    pub context_tokens: usize,
    pub download_bytes: u64,
    pub ram_bytes: u64,
    pub vram_bytes: u64,
    pub quality_rank: u16,
    pub license_acceptance_required: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StackRecommendation {
    pub embedding: ModelRecommendation,
    pub reranker: ModelRecommendation,
    pub ram_bytes: u64,
    pub download_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CpuFallback {
    pub stack: Option<StackRecommendation>,
    pub unavailable_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelRecommendations {
    pub contract_version: String,
    pub catalog_digest: String,
    pub ram_budget_bytes: Option<u64>,
    pub stacks: Vec<StackRecommendation>,
    pub cpu_fallback: CpuFallback,
    pub blocked_reasons: Vec<String>,
}

pub fn recommend(
    hardware: &HardwareReport,
    catalog: &VerifiedModelCatalog,
) -> ModelRecommendations {
    let budget = hardware
        .memory
        .total_bytes
        .zip(hardware.memory.available_bytes)
        .map(|(total, available)| total.saturating_sub(GIB).min(available.min(total) / 5 * 4));
    let mut result = ModelRecommendations {
        contract_version: RECOMMENDATION_CONTRACT_VERSION.into(),
        catalog_digest: catalog.digest().into(),
        ram_budget_bytes: budget,
        stacks: Vec::new(),
        cpu_fallback: CpuFallback {
            stack: None,
            unavailable_reason: None,
        },
        blocked_reasons: Vec::new(),
    };
    let platform = match (hardware.os.as_str(), hardware.arch.as_str()) {
        ("linux", "x86_64") => Some((ModelOperatingSystem::Linux, ModelArchitecture::X86_64)),
        ("linux", "aarch64") => Some((ModelOperatingSystem::Linux, ModelArchitecture::Aarch64)),
        ("macos", "aarch64") => Some((ModelOperatingSystem::Macos, ModelArchitecture::Aarch64)),
        ("macos", "x86_64") => Some((ModelOperatingSystem::Macos, ModelArchitecture::X86_64)),
        ("windows", "x86_64") => Some((ModelOperatingSystem::Windows, ModelArchitecture::X86_64)),
        ("windows", "aarch64") => Some((ModelOperatingSystem::Windows, ModelArchitecture::Aarch64)),
        _ => None,
    };
    let reason = if hardware.contract_version != crate::hardware::HARDWARE_CONTRACT_VERSION
        || hardware.cpu.logical_cores == 0
    {
        Some("hardware_contract_invalid")
    } else if platform.is_none() {
        Some("platform_unsupported")
    } else if budget.is_none() {
        Some("hardware_memory_unknown")
    } else if hardware.disk_available_bytes.is_none() {
        Some("disk_capacity_unknown")
    } else {
        None
    };
    if let Some(reason) = reason {
        result.blocked_reasons.push(reason.into());
        result.cpu_fallback.unavailable_reason = Some(reason.into());
        return result;
    }
    let budget = budget.unwrap_or_default();
    let platform = platform.unwrap();
    let embedding = candidates(hardware, catalog, ModelTask::Embed, platform, budget);
    let rerank = candidates(hardware, catalog, ModelTask::Rerank, platform, budget);
    for embed in &embedding {
        for reranker in &rerank {
            let Some(ram) = embed.ram_bytes.checked_add(reranker.ram_bytes) else {
                continue;
            };
            let Some(download) = embed.download_bytes.checked_add(reranker.download_bytes) else {
                continue;
            };
            if ram > budget
                || download.saturating_add(GIB) > hardware.disk_available_bytes.unwrap_or_default()
            {
                continue;
            }
            let mut fits = true;
            for index in 0..hardware.gpus.len() {
                let uses_gpu = [embed, reranker].iter().any(|m| m.gpu_index == Some(index));
                let used = if hardware.gpus[index].unified_memory && uses_gpu {
                    Some(ram)
                } else {
                    [embed, reranker]
                        .into_iter()
                        .filter(|m| m.gpu_index == Some(index))
                        .try_fold(0_u64, |sum, m| sum.checked_add(m.vram_bytes))
                };
                if used.is_some_and(|used| {
                    used > 0 && used > gpu_budget(hardware, index).unwrap_or_default()
                }) || used.is_none()
                {
                    fits = false;
                    break;
                }
            }
            if !fits {
                continue;
            }
            let stack = StackRecommendation {
                embedding: embed.clone(),
                reranker: reranker.clone(),
                ram_bytes: ram,
                download_bytes: download,
            };
            if embed.backend == ModelBackend::Cpu
                && reranker.backend == ModelBackend::Cpu
                && result
                    .cpu_fallback
                    .stack
                    .as_ref()
                    .is_none_or(|current| stack_order(&stack, current).is_lt())
            {
                result.cpu_fallback.stack = Some(stack.clone());
            }
            result.stacks.push(stack);
        }
    }
    result.stacks.sort_by(stack_order);
    result.stacks.truncate(12);
    if result.cpu_fallback.stack.is_none() {
        result.cpu_fallback.unavailable_reason = Some("no_cpu_stack_fits".into());
    }
    if result.stacks.is_empty() {
        result
            .blocked_reasons
            .push("no_supported_stack_fits".into());
    }
    result
}

fn candidates(
    hardware: &HardwareReport,
    catalog: &VerifiedModelCatalog,
    task: ModelTask,
    platform: (ModelOperatingSystem, ModelArchitecture),
    ram_budget: u64,
) -> Vec<ModelRecommendation> {
    let mut cpu = Vec::new();
    let mut accelerated = Vec::new();
    for model in catalog.catalog().models.iter().filter(|m| m.task == task) {
        for quant in &model.quantizations {
            if !quant
                .platforms
                .iter()
                .any(|p| p.os == platform.0 && p.architecture == platform.1)
            {
                continue;
            }
            for runtime in &quant.runtimes {
                for backend in &quant.backends {
                    let label = backend_name(*backend);
                    if !hardware
                        .backends
                        .iter()
                        .any(|b| b.name == label && b.availability == Availability::Available)
                    {
                        continue;
                    }
                    let devices: Vec<_> =
                        if matches!(backend, ModelBackend::Cpu | ModelBackend::Openvino) {
                            vec![None]
                        } else {
                            hardware
                                .gpus
                                .iter()
                                .enumerate()
                                .filter(|(_, g)| match backend {
                                    ModelBackend::Metal | ModelBackend::Mlx => {
                                        g.vendor == "apple" && g.unified_memory
                                    }
                                    ModelBackend::Cuda => g.vendor == "nvidia",
                                    ModelBackend::Rocm => g.vendor == "amd",
                                    ModelBackend::Vulkan => true,
                                    _ => false,
                                })
                                .map(|(i, _)| Some(i))
                                .collect()
                        };
                    for index in devices {
                        let Some(resident) = quant
                            .size_bytes
                            .checked_mul(2)
                            .and_then(|v| v.checked_add(WORKSPACE_BYTES))
                        else {
                            continue;
                        };
                        let unified = index.is_some_and(|i| hardware.gpus[i].unified_memory);
                        let ram = if index.is_none() || unified {
                            resident
                        } else {
                            quant.size_bytes.saturating_add(WORKSPACE_BYTES)
                        };
                        let vram = if index.is_some() { resident } else { 0 };
                        if ram > ram_budget
                            || index
                                .is_some_and(|i| vram > gpu_budget(hardware, i).unwrap_or_default())
                        {
                            continue;
                        }
                        let recommendation = ModelRecommendation {
                            model_id: model.id.clone(),
                            quantization: quant.name.clone(),
                            runtime: runtime.clone(),
                            backend: *backend,
                            gpu_index: index,
                            context_tokens: model.max_tokens.min(2048),
                            download_bytes: quant.size_bytes,
                            ram_bytes: ram,
                            vram_bytes: vram,
                            quality_rank: model.quality_rank,
                            license_acceptance_required: model.license.requires_acceptance,
                            reason: format!(
                                "Fits available memory on {}; {} token context.",
                                label.to_ascii_uppercase(),
                                model.max_tokens.min(2048)
                            ),
                        };
                        let target = if *backend == ModelBackend::Cpu {
                            &mut cpu
                        } else {
                            &mut accelerated
                        };
                        target.push(recommendation);
                        if target.len() > MAX_CANDIDATES_PER_TASK * 2 {
                            trim_candidates(target);
                        }
                    }
                }
            }
        }
    }
    trim_candidates(&mut cpu);
    trim_candidates(&mut accelerated);
    cpu.extend(accelerated);
    cpu
}

fn trim_candidates(candidates: &mut Vec<ModelRecommendation>) {
    let smallest = candidates
        .iter()
        .min_by_key(|m| (m.ram_bytes, m.download_bytes))
        .cloned();
    candidates.sort_by(model_order);
    candidates.truncate(MAX_CANDIDATES_PER_TASK);
    if let Some(smallest) = smallest
        && !candidates.contains(&smallest)
    {
        candidates.pop();
        candidates.push(smallest);
    }
}

fn gpu_budget(hardware: &HardwareReport, index: usize) -> Option<u64> {
    let gpu = hardware.gpus.get(index)?;
    gpu.total_memory_bytes
        .zip(gpu.available_memory_bytes)
        .map(|(total, free)| free.min(total) / 5 * 4)
}

fn backend_name(backend: ModelBackend) -> &'static str {
    match backend {
        ModelBackend::Cpu => "cpu",
        ModelBackend::Metal => "metal",
        ModelBackend::Cuda => "cuda",
        ModelBackend::Rocm => "rocm",
        ModelBackend::Vulkan => "vulkan",
        ModelBackend::Openvino => "openvino",
        ModelBackend::Mlx => "mlx",
    }
}

fn model_order(a: &ModelRecommendation, b: &ModelRecommendation) -> std::cmp::Ordering {
    let precision = |name: &str| match name {
        "fp32" | "f32" => 0,
        "f16" | "fp16" | "bf16" => 1,
        "q8_0" | "int8" => 2,
        _ => 3,
    };
    a.quality_rank
        .cmp(&b.quality_rank)
        .then_with(|| {
            u8::from(a.backend == ModelBackend::Cpu).cmp(&u8::from(b.backend == ModelBackend::Cpu))
        })
        .then_with(|| precision(&a.quantization).cmp(&precision(&b.quantization)))
        .then_with(|| a.ram_bytes.cmp(&b.ram_bytes))
        .then_with(|| a.model_id.cmp(&b.model_id))
        .then_with(|| a.quantization.cmp(&b.quantization))
        .then_with(|| a.runtime.cmp(&b.runtime))
        .then_with(|| a.gpu_index.cmp(&b.gpu_index))
}

fn stack_order(a: &StackRecommendation, b: &StackRecommendation) -> std::cmp::Ordering {
    (a.embedding.quality_rank, a.reranker.quality_rank)
        .cmp(&(b.embedding.quality_rank, b.reranker.quality_rank))
        .then_with(|| model_order(&a.embedding, &b.embedding))
        .then_with(|| model_order(&a.reranker, &b.reranker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        addon::AddonSigningKeyConfig,
        hardware::{CpuInfo, MemoryInfo},
        model_catalog::{ModelCatalog, sign_model_catalog, verify_signed_model_catalog},
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use ed25519_dalek::SigningKey;

    fn catalog() -> VerifiedModelCatalog {
        catalog_with(|_| {})
    }

    fn catalog_with(change: impl FnOnce(&mut ModelCatalog)) -> VerifiedModelCatalog {
        let mut catalog: ModelCatalog =
            serde_json::from_str(include_str!("../../../packaging/models/catalog-v1.json"))
                .unwrap();
        change(&mut catalog);
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).unwrap();
        let key = SigningKey::from_bytes(&bytes);
        let config = AddonSigningKeyConfig {
            key_id: "ephemeral-model-test".into(),
            public_key: STANDARD.encode(key.verifying_key().as_bytes()),
        };
        let signed = sign_model_catalog(catalog, &config, &key).unwrap();
        verify_signed_model_catalog(&signed, &[config.trusted_key().unwrap()]).unwrap()
    }

    fn cpu(total: u64, available: u64) -> HardwareReport {
        HardwareReport {
            contract_version: crate::hardware::HARDWARE_CONTRACT_VERSION.into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu: CpuInfo {
                model: Some("Fixture CPU".into()),
                logical_cores: 4,
            },
            memory: MemoryInfo {
                total_bytes: Some(total),
                available_bytes: Some(available),
            },
            disk_available_bytes: Some(100 * GIB),
            gpus: Vec::new(),
            backends: vec![crate::hardware::BackendInfo {
                name: "cpu".into(),
                availability: Availability::Available,
                version: None,
            }],
            warnings: Vec::new(),
        }
    }

    #[test]
    fn cpu_fallback_fits_both_children_in_shared_ram_budget() {
        let report = cpu(8 * GIB, 4 * GIB);
        let result = recommend(&report, &catalog());
        let stack = result.cpu_fallback.stack.unwrap();
        assert_eq!(stack.embedding.backend, ModelBackend::Cpu);
        assert_eq!(stack.reranker.backend, ModelBackend::Cpu);
        assert!(stack.ram_bytes <= result.ram_budget_bytes.unwrap());
        assert!(stack.embedding.reason.contains("CPU"));
    }
    fn accelerated_catalog() -> VerifiedModelCatalog {
        catalog_with(|catalog| {
            for model in &mut catalog.models {
                model.supported_backends = vec![
                    ModelBackend::Cpu,
                    ModelBackend::Cuda,
                    ModelBackend::Rocm,
                    ModelBackend::Metal,
                    ModelBackend::Mlx,
                    ModelBackend::Vulkan,
                    ModelBackend::Openvino,
                ];
                for variant in &mut model.quantizations {
                    variant.backends = model.supported_backends.clone();
                    variant.platforms = vec![
                        crate::model_catalog::ModelPlatform {
                            os: ModelOperatingSystem::Linux,
                            architecture: ModelArchitecture::X86_64,
                        },
                        crate::model_catalog::ModelPlatform {
                            os: ModelOperatingSystem::Macos,
                            architecture: ModelArchitecture::Aarch64,
                        },
                        crate::model_catalog::ModelPlatform {
                            os: ModelOperatingSystem::Windows,
                            architecture: ModelArchitecture::X86_64,
                        },
                    ];
                }
            }
        })
    }

    fn gpu_machine(backend: ModelBackend, memory: u64) -> HardwareReport {
        let mut report = cpu(32 * GIB, 16 * GIB);
        let (vendor, unified) = match backend {
            ModelBackend::Metal | ModelBackend::Mlx => ("apple", true),
            ModelBackend::Rocm => ("amd", false),
            _ => ("nvidia", false),
        };
        if unified {
            report.os = "macos".into();
            report.arch = "aarch64".into();
        }
        report.gpus.push(crate::hardware::GpuInfo {
            vendor: vendor.into(),
            model: "Fixture GPU".into(),
            total_memory_bytes: Some(memory),
            available_memory_bytes: Some(memory),
            unified_memory: unified,
        });
        report.backends.push(crate::hardware::BackendInfo {
            name: backend_name(backend).into(),
            availability: Availability::Available,
            version: None,
        });
        report
    }

    #[test]
    fn unified_gpu_and_cpu_children_share_the_smaller_reported_pool() {
        let report = gpu_machine(ModelBackend::Metal, 3 * GIB);
        let result = recommend(&report, &accelerated_catalog());
        for stack in &result.stacks {
            if stack.embedding.gpu_index.is_some() || stack.reranker.gpu_index.is_some() {
                assert!(stack.ram_bytes <= gpu_budget(&report, 0).unwrap());
            }
        }
    }

    #[test]
    fn platform_memory_matrix_never_overcommits_a_stack() {
        let catalog = accelerated_catalog();
        for backend in [
            ModelBackend::Cuda,
            ModelBackend::Rocm,
            ModelBackend::Vulkan,
            ModelBackend::Metal,
            ModelBackend::Mlx,
            ModelBackend::Openvino,
        ] {
            for ram in [4, 8, 16, 32] {
                for vram in [2, 3, 8] {
                    let mut report = gpu_machine(backend, vram * GIB);
                    report.memory.total_bytes = Some(ram * GIB);
                    report.memory.available_bytes = Some(ram * GIB / 2);
                    let result = recommend(&report, &catalog);
                    assert!(
                        result.ram_budget_bytes.unwrap() <= report.memory.available_bytes.unwrap()
                    );
                    assert!(result.ram_budget_bytes.unwrap() <= report.memory.total_bytes.unwrap());
                    for stack in &result.stacks {
                        assert_eq!(
                            stack.ram_bytes,
                            stack.embedding.ram_bytes + stack.reranker.ram_bytes
                        );
                        assert!(stack.ram_bytes <= report.memory.available_bytes.unwrap());
                        assert!(stack.ram_bytes <= result.ram_budget_bytes.unwrap());
                        let gpu_use = [&stack.embedding, &stack.reranker]
                            .into_iter()
                            .filter(|m| m.gpu_index == Some(0))
                            .map(|m| m.vram_bytes)
                            .sum::<u64>();
                        assert!(gpu_use <= report.gpus[0].available_memory_bytes.unwrap());
                        assert!(gpu_use <= report.gpus[0].total_memory_bytes.unwrap());
                        assert!(gpu_use <= gpu_budget(&report, 0).unwrap());
                        assert!(stack.download_bytes + GIB <= report.disk_available_bytes.unwrap());
                    }
                    if ram >= 8 {
                        assert!(result.cpu_fallback.stack.is_some());
                    }
                }
            }
        }
    }

    #[test]
    fn production_seed_offers_windows_x64_the_guided_cpu_pair() {
        let mut report = cpu(16 * GIB, 8 * GIB);
        report.os = "windows".into();
        let result = recommend(&report, &catalog());
        let stack = result
            .cpu_fallback
            .stack
            .expect("Windows x64 gets the signed CPU pair");
        assert_eq!(stack.embedding.model_id, "Qwen/Qwen3-Embedding-0.6B-GGUF");
        assert_eq!(stack.embedding.quantization, "q8_0");
        assert_eq!(stack.embedding.runtime, "llama-cpp");
        assert_eq!(stack.embedding.backend, ModelBackend::Cpu);
        assert_eq!(
            stack.reranker.model_id,
            "cross-encoder/ettin-reranker-32m-v1"
        );
        assert_eq!(stack.reranker.runtime, "sentence-transformers");
        assert_eq!(stack.reranker.backend, ModelBackend::Cpu);

        report.arch = "aarch64".into();
        let arm = recommend(&report, &catalog());
        assert!(arm.stacks.is_empty());
        assert!(arm.cpu_fallback.stack.is_none());
    }

    #[test]
    fn unknown_capacity_is_not_an_actionable_cpu_recommendation() {
        let mut report = cpu(8 * GIB, 4 * GIB);
        report.memory.available_bytes = None;
        let result = recommend(&report, &catalog());
        assert!(result.stacks.is_empty());
        assert!(result.cpu_fallback.stack.is_none());
        assert_eq!(
            result.cpu_fallback.unavailable_reason.as_deref(),
            Some("hardware_memory_unknown")
        );
    }
    #[test]
    fn quality_preference_is_used_only_among_feasible_models() {
        let large = recommend(&cpu(32 * GIB, 16 * GIB), &catalog());
        assert_eq!(large.stacks[0].embedding.quality_rank, 1);
        let prefer_larger = catalog_with(|catalog| {
            catalog.models[0].quality_rank = 2;
            catalog.models[1].quality_rank = 1;
        });
        let constrained = recommend(&cpu(8 * GIB, 4 * GIB), &prefer_larger);
        assert_eq!(constrained.stacks[0].embedding.quality_rank, 2);
        assert_eq!(
            constrained.stacks[0].embedding.model_id,
            "Qwen/Qwen3-Embedding-0.6B-GGUF"
        );
        let tiny = recommend(&cpu(2 * GIB, GIB / 2), &catalog());
        assert!(tiny.stacks.is_empty());
        assert_eq!(
            tiny.cpu_fallback.unavailable_reason.as_deref(),
            Some("no_cpu_stack_fits")
        );
    }

    #[test]
    fn disk_shortage_and_unknown_or_mismatched_hardware_fail_closed() {
        let mut machine = cpu(32 * GIB, 16 * GIB);
        machine.disk_available_bytes = Some(GIB);
        assert!(recommend(&machine, &catalog()).stacks.is_empty());
        machine.disk_available_bytes = None;
        assert_eq!(
            recommend(&machine, &catalog())
                .cpu_fallback
                .unavailable_reason
                .as_deref(),
            Some("disk_capacity_unknown")
        );
        machine.disk_available_bytes = Some(100 * GIB);
        machine.contract_version = "cortana.hardware.v2".into();
        assert!(recommend(&machine, &catalog()).stacks.is_empty());
    }
}
