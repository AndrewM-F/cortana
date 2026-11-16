use super::runtime_environment_remove::registered_receipt;
use super::runtime_environment_store::{cache_hash, is_hex, lock};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::{Component, Path},
};

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn directory_path(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => ensure!(
                metadata.is_dir() && !metadata.is_symlink(),
                "runtime_inventory_directory_invalid"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn names(root: &Path) -> Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(root)? {
        ensure!(names.len() < 4096, "runtime_inventory_namespace_oversized");
        names.push(entry?.file_name());
    }
    Ok(names)
}

fn report(
    data: &Path,
    environments: Vec<Value>,
    caches: BTreeMap<&str, &str>,
    unrecognized: usize,
    legacy: bool,
) -> Result<Value> {
    let report = json!({"contract_version":"cortana.python-runtime-inventory.v1", "kind":"inventory",
        "data_directory":data, "environments":environments, "caches":caches,
        "unrecognized_entries_count":unrecognized, "legacy_layout":legacy});
    ensure!(
        serde_json::to_vec_pretty(&report)?.len() < 65_536,
        "runtime_inventory_response_oversized"
    );
    Ok(report)
}

pub(super) async fn list(data: &Path) -> Result<Value> {
    ensure!(
        data.is_absolute()
            && data.file_name().is_some()
            && data.to_str().is_some()
            && data.as_os_str().as_encoded_bytes().len() <= 4096
            && data.components().count() <= 64
            && !data
                .components()
                .any(|part| matches!(part, Component::CurDir | Component::ParentDir)),
        "runtime_inventory_destination_invalid"
    );
    directory_path(data)?;
    let root = data.join("python-environments");
    let mut caches = BTreeMap::from([("archive-cache", "absent"), ("wheel-cache", "absent")]);
    if !present(&root)? {
        return report(data, vec![], caches, 0, false);
    }
    directory_path(&root)?;
    if present(&root.join(".cortana-runtime.lock"))? {
        let names = names(&root)?;
        for name in ["archive-cache", "wheel-cache"] {
            if names.iter().any(|entry| entry == name) {
                caches.insert(name, "unrecognized");
            }
        }
        return report(data, vec![], caches, names.len().saturating_sub(1), true);
    }
    let _lease = lock(data, false).await?;
    if !present(&root)? {
        return report(data, vec![], caches, 0, false);
    }
    directory_path(&root)?;
    let names = names(&root)?;
    let mut accounted = BTreeSet::new();
    for name in ["archive-cache", "wheel-cache"] {
        if names.iter().any(|entry| entry == name) {
            if cache_hash(&root, name).is_ok() {
                caches.insert(name, "owned");
                accounted.insert(name.to_owned());
            } else {
                caches.insert(name, "unrecognized");
            }
        }
    }
    let mut candidates = BTreeSet::new();
    for name in names.iter().filter_map(|name| name.to_str()) {
        let id = name
            .strip_prefix(".runtime-removal-")
            .and_then(|name| name.strip_suffix(".json"))
            .unwrap_or(name);
        if is_hex(id, 64) {
            candidates.insert(id.to_owned());
        }
    }
    let mut environments = Vec::new();
    for id in candidates {
        let intent = format!(".runtime-removal-{id}.json");
        let pending = names.iter().any(|name| name == intent.as_str());
        if let Ok(receipt) = registered_receipt(&root, &id, pending) {
            ensure!(
                environments.len() < 128,
                "runtime_inventory_environments_oversized"
            );
            environments.push(json!({"environment":id,"backend":receipt["backend"],"platform":receipt["platform"],
                "state":if pending { "removal_pending" } else { "installed" },"health":"not_checked"}));
            accounted.insert(id.clone());
            if pending {
                accounted.insert(intent);
                accounted.insert(format!(".runtime-removing-{id}"));
            }
        }
    }
    let unrecognized = names
        .iter()
        .filter(|name| !name.to_str().is_some_and(|name| accounted.contains(name)))
        .count();
    report(data, environments, caches, unrecognized, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, String, String) {
        let data = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let id = "a".repeat(64);
        let directory = data.path().join("python-environments").join(&id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(data.path().join(".cortana-python-runtime.lock"), b"0").unwrap();
        let receipt = json!({"contract_version":"cortana.python-runtime-install.v2", "installation_id":"b".repeat(32), "plan_digest":id,
            "backend":"cpu", "platform":"macos-aarch64", "python":"environment/bin/python", "adapter":"adapter.pyz"}).to_string();
        fs::write(directory.join(".cortana-runtime.json"), &receipt).unwrap();
        (data, id, receipt)
    }

    #[tokio::test]
    async fn empty_inventory_needs_no_python_configuration_or_existing_data_directory() {
        let parent = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let data = parent.path().join("uncreated");
        let inventory = list(&data).await.unwrap();
        assert_eq!(inventory["environments"], json!([]));
        assert_eq!(inventory["caches"]["archive-cache"], "absent");
        assert!(!data.exists());
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn registered_receipts_are_discovered_without_executing_or_trusting_health() {
        let (data, id, receipt) = fixture();
        let root = data.path().join("python-environments");
        fs::create_dir(root.join("unrecognized")).unwrap();
        fs::create_dir(root.join("archive-cache")).unwrap();
        let path = root.join(&id).join(".cortana-runtime.json");
        let before = (
            fs::read(&path).unwrap(),
            fs::metadata(&path).unwrap().modified().unwrap(),
        );
        let inventory = list(data.path()).await.unwrap();
        assert_eq!(
            inventory["environments"],
            json!([{"environment":id,"backend":"cpu","platform":"macos-aarch64","state":"installed","health":"not_checked"}])
        );
        assert_eq!(inventory["caches"]["archive-cache"], "unrecognized");
        assert_eq!(inventory["unrecognized_entries_count"], 2);
        assert_eq!(
            before,
            (
                fs::read(&path).unwrap(),
                fs::metadata(&path).unwrap().modified().unwrap()
            )
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), receipt);
    }

    #[tokio::test]
    async fn interrupted_removal_is_discovered_after_its_receipt_was_deleted() {
        let (data, id, receipt) = fixture();
        let root = data.path().join("python-environments");
        fs::remove_dir_all(root.join(&id)).unwrap();
        fs::create_dir(root.join(format!(".runtime-removing-{id}"))).unwrap();
        let intent = json!({"contract_version":"cortana.python-runtime-removal.v1", "environment":id, "receipt_json":receipt, "caches":{},"retained_entries":[]});
        fs::write(
            root.join(format!(".runtime-removal-{id}.json")),
            intent.to_string(),
        )
        .unwrap();
        let inventory = list(data.path()).await.unwrap();
        assert_eq!(inventory["environments"][0]["environment"], id);
        assert_eq!(inventory["environments"][0]["state"], "removal_pending");
        assert_eq!(inventory["unrecognized_entries_count"], 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn external_links_are_not_reported_as_owned_environments() {
        let (data, id, _receipt) = fixture();
        let root = data.path().join("python-environments");
        let outside = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        fs::rename(root.join(&id), outside.path().join("preserved")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("preserved"), root.join(&id)).unwrap();
        let inventory = list(data.path()).await.unwrap();
        assert_eq!(inventory["environments"], json!([]));
        assert_eq!(inventory["unrecognized_entries_count"], 1);
        assert!(
            outside
                .path()
                .join("preserved/.cortana-runtime.json")
                .is_file()
        );
    }
    #[tokio::test]
    async fn inventory_refuses_to_hide_excess_registered_environments() {
        let (data, _id, receipt) = fixture();
        let root = data.path().join("python-environments");
        for index in 1..=128 {
            let id = format!("{index:064x}");
            let directory = root.join(&id);
            fs::create_dir(&directory).unwrap();
            let mut value: Value = serde_json::from_str(&receipt).unwrap();
            value["plan_digest"] = id.into();
            fs::write(directory.join(".cortana-runtime.json"), value.to_string()).unwrap();
        }
        assert!(
            list(data.path())
                .await
                .unwrap_err()
                .to_string()
                .contains("environments_oversized")
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 129);
    }

    #[tokio::test]
    async fn legacy_layout_is_preserved_and_not_claimed_as_current_owned_runtime() {
        let (data, id, _receipt) = fixture();
        let root = data.path().join("python-environments");
        fs::write(root.join(".cortana-runtime.lock"), b"legacy").unwrap();
        let inventory = list(data.path()).await.unwrap();
        assert_eq!(inventory["legacy_layout"], true);
        assert_eq!(inventory["environments"], json!([]));
        assert_eq!(inventory["unrecognized_entries_count"], 1);
        assert!(root.join(id).join(".cortana-runtime.json").is_file());
    }
}
