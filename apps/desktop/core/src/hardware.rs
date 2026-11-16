use serde::{Deserialize, Serialize};
use std::{
    path::{Component, Path, PathBuf},
    time::Duration,
};

use crate::{cli::CortanaCli, settings};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HardwareReport {
    contract_version: String,
    os: String,
    arch: String,
    cpu: CpuInfo,
    memory: MemoryInfo,
    disk_available_bytes: Option<u64>,
    gpus: Vec<GpuInfo>,
    backends: Vec<BackendInfo>,
    warnings: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CpuInfo {
    model: Option<String>,
    logical_cores: usize,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MemoryInfo {
    total_bytes: Option<u64>,
    available_bytes: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GpuInfo {
    vendor: String,
    model: String,
    total_memory_bytes: Option<u64>,
    available_memory_bytes: Option<u64>,
    unified_memory: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BackendInfo {
    name: String,
    availability: Availability,
    version: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Availability {
    Available,
    Unknown,
}

const MAX_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const UNAVAILABLE: &str = "Hardware information is unavailable.";

fn valid_text(value: &str, maximum: usize) -> bool {
    value.len() <= maximum && !value.chars().any(char::is_control)
}

fn valid_capacity(total: Option<u64>, available: Option<u64>) -> bool {
    total.is_none_or(|value| value <= MAX_SAFE_INTEGER)
        && available.is_none_or(|value| value <= MAX_SAFE_INTEGER)
        && match (total, available) {
            (Some(total), Some(available)) => available <= total,
            _ => true,
        }
}

pub(crate) fn decode(bytes: &[u8]) -> Result<HardwareReport, String> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(UNAVAILABLE.into());
    }
    let report: HardwareReport = serde_json::from_slice(bytes).map_err(|_| UNAVAILABLE)?;
    if report.contract_version != "cortana.hardware.v1"
        || report.os != std::env::consts::OS
        || report.arch != std::env::consts::ARCH
        || !(1..=65_536).contains(&report.cpu.logical_cores)
        || report
            .cpu
            .model
            .as_deref()
            .is_some_and(|model| !valid_text(model, 2048))
        || !valid_capacity(report.memory.total_bytes, report.memory.available_bytes)
        || !valid_capacity(report.disk_available_bytes, None)
        || report.gpus.len() > 32
        || report.backends.len() > 32
        || report.warnings.len() > 64
        || report
            .warnings
            .iter()
            .any(|warning| !valid_text(warning, 1024))
    {
        return Err(UNAVAILABLE.into());
    }
    for gpu in &report.gpus {
        if !valid_text(&gpu.vendor, 128)
            || !valid_text(&gpu.model, 1024)
            || !valid_capacity(gpu.total_memory_bytes, gpu.available_memory_bytes)
        {
            return Err(UNAVAILABLE.into());
        }
    }
    let mut names = std::collections::BTreeSet::new();
    for backend in &report.backends {
        if backend.name.trim().is_empty()
            || !valid_text(&backend.name, 64)
            || !names.insert(&backend.name)
            || backend
                .version
                .as_deref()
                .is_some_and(|version| !valid_text(version, 128))
        {
            return Err(UNAVAILABLE.into());
        }
    }
    Ok(report)
}

pub(crate) async fn load(cli: &CortanaCli, config: &Path) -> Result<HardwareReport, String> {
    let settings = settings::load_without_secret_states_at(config).map_err(|_| UNAVAILABLE)?;
    let data = PathBuf::from(settings.runtime.data_dir);
    if !data.is_absolute()
        || data.file_name().is_none()
        || data.as_os_str().as_encoded_bytes().len() > 4096
        || data.components().count() > 64
        || data
            .components()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
    {
        return Err(UNAVAILABLE.into());
    }
    let output = cli
        .run(
            [
                "hardware".as_ref(),
                "--json".as_ref(),
                "--data-dir".as_ref(),
                data.as_os_str(),
            ],
            MAX_RESPONSE_BYTES + 1,
            Duration::from_secs(15),
        )
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !output.success {
        return Err(UNAVAILABLE.into());
    }
    decode(&output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture() -> Value {
        json!({"contract_version":"cortana.hardware.v1","os":std::env::consts::OS,
            "arch":std::env::consts::ARCH,"cpu":{"model":"Synthetic CPU","logical_cores":4},
            "memory":{"total_bytes":1024,"available_bytes":null},"disk_available_bytes":null,
            "gpus":[{"vendor":"synthetic","model":"Synthetic GPU","total_memory_bytes":null,
                "available_memory_bytes":null,"unified_memory":true}],
            "backends":[{"name":"cpu","availability":"available","version":null}],"warnings":[]})
    }

    #[test]
    fn hardware_preserves_unknown_capacity_values() {
        let report = decode(&serde_json::to_vec(&fixture()).unwrap()).unwrap();
        assert!(report.memory.available_bytes.is_none());
        assert!(report.disk_available_bytes.is_none());
        assert!(report.gpus[0].available_memory_bytes.is_none());
    }

    #[test]
    fn hardware_rejects_foreign_contracts_and_impossible_capacity() {
        let mut value = fixture();
        value["contract_version"] = "foreign".into();
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        value = fixture();
        value["memory"]["available_bytes"] = 2048.into();
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
    }

    #[test]
    fn hardware_rejects_oversized_reports_and_ambiguous_backends() {
        assert!(decode(&vec![b' '; MAX_RESPONSE_BYTES + 1]).is_err());
        let mut value = fixture();
        value["backends"] = json!([value["backends"][0].clone(), value["backends"][0].clone()]);
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
        value = fixture();
        value["gpus"] = vec![value["gpus"][0].clone(); 33].into();
        assert!(decode(&serde_json::to_vec(&value).unwrap()).is_err());
    }
}
