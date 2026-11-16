use crate::{cli::CortanaCli, environment::Backend, settings};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
    time::Duration,
};

const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RuntimeState {
    Installed,
    RemovalPending,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum HealthState {
    NotChecked,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum CacheState {
    Absent,
    Owned,
    Unrecognized,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CacheInventory {
    #[serde(rename = "archive-cache")]
    archive: CacheState,
    #[serde(rename = "wheel-cache")]
    wheel: CacheState,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RuntimeEntry {
    environment: String,
    backend: Backend,
    platform: String,
    state: RuntimeState,
    health: HealthState,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeInventory {
    contract_version: String,
    kind: String,
    data_directory: PathBuf,
    environments: Vec<RuntimeEntry>,
    caches: CacheInventory,
    unrecognized_entries_count: usize,
    legacy_layout: bool,
}

fn decode(bytes: &[u8], data: &Path) -> Result<RuntimeInventory, String> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("runtime inventory response exceeds its limit".into());
    }
    let inventory: RuntimeInventory =
        serde_json::from_slice(bytes).map_err(|_| "invalid runtime inventory response")?;
    if inventory.contract_version != "cortana.python-runtime-inventory.v1"
        || inventory.kind != "inventory"
        || inventory.data_directory != data
        || !data.is_absolute()
        || data.file_name().is_none()
        || data.as_os_str().as_encoded_bytes().len() > 4096
        || data.components().count() > 64
        || data
            .components()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
        || inventory.environments.len() > 128
        || inventory.unrecognized_entries_count > 4096
        || (inventory.legacy_layout && !inventory.environments.is_empty())
    {
        return Err("runtime inventory does not match its native destination".into());
    }
    let mut identities = BTreeSet::new();
    for entry in &inventory.environments {
        let platform = entry.platform.split_once('-');
        if entry.environment.len() != 64
            || !entry
                .environment
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !identities.insert(&entry.environment)
            || !platform.is_some_and(|(os, arch)| {
                matches!(os, "macos" | "linux" | "windows") && matches!(arch, "aarch64" | "x86_64")
            })
        {
            return Err("invalid managed runtime inventory entry".into());
        }
    }
    Ok(inventory)
}

pub(crate) async fn load(cli: &CortanaCli, config: &Path) -> Result<RuntimeInventory, String> {
    let data = PathBuf::from(
        settings::load_without_secret_states_at(config)?
            .runtime
            .data_dir,
    );
    let output = cli
        .run(
            [
                "runtime".as_ref(),
                "environment-list".as_ref(),
                "--data-dir".as_ref(),
                data.as_os_str(),
            ],
            MAX_RESPONSE_BYTES + 1,
            Duration::from_secs(15),
        )
        .await?;
    if !output.success {
        return Err("Local model runtime inventory is unavailable.".into());
    }
    decode(&output.stdout, &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture(data: &Path) -> Value {
        json!({"contract_version":"cortana.python-runtime-inventory.v1", "kind":"inventory", "data_directory":data,
            "environments":[{"environment":"a".repeat(64),"backend":"cpu","platform":"macos-aarch64","state":"installed","health":"not_checked"}],
            "caches":{"archive-cache":"owned","wheel-cache":"absent"}, "unrecognized_entries_count":0,"legacy_layout":false})
    }

    #[test]
    fn runtime_inventory_never_trusts_health_claims_foreign_paths_or_duplicate_environments() {
        let data = std::env::temp_dir().join("synthetic-cortana-inventory");
        let original = fixture(&data);
        assert!(decode(&serde_json::to_vec(&original).unwrap(), &data).is_ok());
        for altered in [
            {
                let mut v = original.clone();
                v["data_directory"] = json!(data.join("elsewhere"));
                v
            },
            {
                let mut v = original.clone();
                v["environments"][0]["health"] = json!("ready");
                v
            },
            {
                let mut v = original.clone();
                v["environments"][0]["environment"] = json!("../outside");
                v
            },
            {
                let mut v = original.clone();
                v["environments"][0]["state"] = json!("healthy");
                v
            },
            {
                let mut v = original.clone();
                v["environments"][0]["platform"] = json!("arbitrary");
                v
            },
            {
                let mut v = original.clone();
                v["environments"] = json!([v["environments"][0], v["environments"][0]]);
                v
            },
            {
                let mut v = original.clone();
                v["caches"]["arbitrary"] = json!("owned");
                v
            },
            {
                let mut v = original.clone();
                v["extra"] = json!(true);
                v
            },
        ] {
            assert!(decode(&serde_json::to_vec(&altered).unwrap(), &data).is_err());
        }
        assert!(decode(&vec![b' '; 65_537], &data).is_err());
    }
}
