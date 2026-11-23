use super::runtime_environment::regular_bytes;
use super::runtime_environment_store::{cache_hash, ensure_idle, is_hex, lock};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

const CONTRACT: &str = "cortana.python-runtime-removal.v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    contract_version: String,
    environment: String,
    receipt_json: String,
    caches: BTreeMap<String, String>,
    retained_entries: Vec<String>,
}

fn directory(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)?;
        ensure!(
            metadata.is_dir() && !metadata.is_symlink(),
            "runtime_removal_directory_invalid"
        );
    }
    Ok(())
}

fn paths(data: &Path, environment: &str) -> Result<(PathBuf, PathBuf, PathBuf)> {
    ensure!(
        data.is_absolute()
            && data.file_name().is_some()
            && !data
                .components()
                .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
            && is_hex(environment, 64),
        "runtime_removal_destination_invalid"
    );
    directory(data)?;
    let root = data.join("python-environments");
    directory(&root)?;
    Ok((
        root.clone(),
        root.join(format!(".runtime-removal-{environment}.json")),
        root.join(format!(".runtime-removing-{environment}")),
    ))
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn validate_receipt(bytes: &[u8], environment: &str) -> Result<()> {
    let receipt: Value = serde_json::from_slice(bytes)?;
    let platform = receipt["platform"].as_str().unwrap_or_default();
    ensure!(
        receipt["contract_version"] == "cortana.python-runtime-install.v2"
            && receipt["installation_id"]
                .as_str()
                .is_some_and(|value| is_hex(value, 32))
            && receipt["plan_digest"] == environment
            && matches!(receipt["backend"].as_str(), Some("cpu" | "cuda" | "rocm"))
            && matches!(
                platform,
                "macos-aarch64"
                    | "macos-x86_64"
                    | "linux-aarch64"
                    | "linux-x86_64"
                    | "windows-aarch64"
                    | "windows-x86_64"
            )
            && if platform.starts_with("windows-") {
                matches!(
                    receipt["python"].as_str(),
                    Some("environment/Scripts/python.exe" | "environment\\Scripts\\python.exe")
                )
            } else {
                receipt["python"] == "environment/bin/python"
            }
            && receipt["adapter"] == "adapter.pyz",
        "runtime_removal_receipt_not_owned"
    );
    Ok(())
}

fn entries(root: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(root)? {
        ensure!(names.len() < 4096, "runtime_removal_namespace_oversized");
        names.push(
            entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("runtime_removal_name_invalid"))?,
        );
    }
    names.sort();
    Ok(names)
}

fn inspect(root: &Path, intent: &Path, tombstone: &Path, environment: &str) -> Result<Removal> {
    if exists(intent)? {
        let removal: Removal = serde_json::from_slice(&regular_bytes(intent, 65_536)?)?;
        ensure!(
            removal.contract_version == CONTRACT
                && removal.environment == environment
                && removal.receipt_json.len() <= 16_384
                && removal.caches.len() <= 2
                && removal.retained_entries.len() <= 4096,
            "runtime_removal_record_invalid"
        );
        validate_receipt(removal.receipt_json.as_bytes(), environment)?;
        for (name, digest) in &removal.caches {
            ensure!(
                matches!(name.as_str(), "archive-cache" | "wheel-cache") && is_hex(digest, 64),
                "runtime_removal_record_invalid"
            );
        }
        if exists(tombstone)? {
            directory(tombstone)?;
        }
        return Ok(removal);
    }
    ensure_idle(root)?;
    ensure!(!exists(tombstone)?, "runtime_removal_unowned_staging");
    let receipt_json = String::from_utf8(regular_bytes(
        &root.join(environment).join(".cortana-runtime.json"),
        16_384,
    )?)?;
    validate_receipt(receipt_json.as_bytes(), environment)?;
    let names = entries(root)?;
    let other_environment = names.iter().any(|name| {
        name != environment && !matches!(name.as_str(), "archive-cache" | "wheel-cache")
    });
    let mut caches = BTreeMap::new();
    if !other_environment {
        for name in ["archive-cache", "wheel-cache"] {
            if let Ok(digest) = cache_hash(root, name) {
                caches.insert(name.to_owned(), digest);
            }
        }
    }
    let retained_entries = names
        .into_iter()
        .filter(|name| name != environment && !caches.contains_key(name))
        .collect();
    Ok(Removal {
        contract_version: CONTRACT.into(),
        environment: environment.into(),
        receipt_json,
        caches,
        retained_entries,
    })
}

pub(super) fn registered_receipt(root: &Path, environment: &str, pending: bool) -> Result<Value> {
    let bytes = if pending {
        let intent = root.join(format!(".runtime-removal-{environment}.json"));
        let tombstone = root.join(format!(".runtime-removing-{environment}"));
        let removal = inspect(root, &intent, &tombstone, environment)?;
        validate_sources(root, &tombstone, &removal)?;
        removal.receipt_json.into_bytes()
    } else {
        regular_bytes(
            &root.join(environment).join(".cortana-runtime.json"),
            16_384,
        )?
    };
    validate_receipt(&bytes, environment)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn report(data: &Path, removal: &Removal) -> Result<Value> {
    ensure!(
        serde_json::to_vec(removal)?.len() <= 65_536,
        "runtime_removal_record_oversized"
    );
    let mut report = json!({
        "contract_version":CONTRACT, "kind":"plan", "operation":"uninstall",
        "data_directory":data, "environment":removal.environment,
        "receipt_sha256":cortana::util::sha256_hex(removal.receipt_json.as_bytes()),
        "owned_caches":removal.caches, "retained_entries":removal.retained_entries,
        "application_control_lock_retained":true,
    });
    report["plan_digest"] = cortana::util::sha256_hex(serde_json::to_vec(&report)?).into();
    Ok(report)
}

pub(super) async fn plan(data: &Path, environment: &str) -> Result<Value> {
    let (root, intent, tombstone) = paths(data, environment)?;
    let _lease = lock(data, false).await?;
    report(data, &inspect(&root, &intent, &tombstone, environment)?)
}

fn validate_sources(root: &Path, tombstone: &Path, removal: &Removal) -> Result<()> {
    let source = root.join(&removal.environment);
    if exists(&source)? {
        directory(&source)?;
        ensure!(
            !exists(&tombstone.join("payload"))?
                && regular_bytes(&source.join(".cortana-runtime.json"), 16_384)?
                    == removal.receipt_json.as_bytes(),
            "runtime_removal_receipt_changed"
        );
    }
    for (name, digest) in &removal.caches {
        if exists(&root.join(name))? {
            ensure!(
                !exists(&tombstone.join(name))? && cache_hash(root, name)? == *digest,
                "runtime_removal_cache_changed"
            );
        }
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn remove_owned(root: &Path, intent: &Path, tombstone: &Path, removal: &Removal) -> Result<()> {
    validate_sources(root, tombstone, removal)?;
    if !exists(intent)? {
        let temporary = root.join(&removal.environment).join(format!(
            ".removal-intent-{}.json",
            uuid::Uuid::new_v4().simple()
        ));
        let publish = || -> Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&serde_json::to_vec(removal)?)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, intent)?;
            Ok(())
        };
        if let Err(error) = publish() {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        sync_directory(root)?;
    }
    if !exists(tombstone)? {
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        builder.create(tombstone)?;
    }
    let source = root.join(&removal.environment);
    if exists(&source)? {
        fs::rename(source, tombstone.join("payload"))?;
    }
    for name in removal.caches.keys() {
        if exists(&root.join(name))? {
            fs::rename(root.join(name), tombstone.join(name))?;
        }
    }
    sync_directory(tombstone)?;
    sync_directory(root)?;
    fs::remove_dir_all(tombstone)?;
    sync_directory(root)?;
    fs::remove_file(intent)?;
    if fs::read_dir(root)?.next().is_none() {
        fs::remove_dir(root)?;
    }
    Ok(())
}

pub(super) async fn uninstall(data: &Path, environment: &str, accepted: &str) -> Result<Value> {
    let (root, intent, tombstone) = paths(data, environment)?;
    let lease = lock(data, true).await?;
    let removal = inspect(&root, &intent, &tombstone, environment)?;
    let mut report = report(data, &removal)?;
    ensure!(
        report["plan_digest"].as_str() == Some(accepted),
        "runtime_removal_approval_required"
    );
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        remove_owned(&root, &intent, &tombstone, &removal)
    })
    .await??;
    report["kind"] = "removed".into();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, String) {
        let data = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let id = "a".repeat(64);
        let root = data.path().join("python-environments");
        let environment = root.join(&id);
        fs::create_dir_all(environment.join("temporary")).unwrap();
        fs::write(
            data.path()
                .join(super::super::runtime_environment_store::LOCK_FILE),
            b"",
        )
        .unwrap();
        fs::write(environment.join(".cortana-runtime.json"), serde_json::to_vec(&json!({
            "contract_version":"cortana.python-runtime-install.v2", "installation_id":"b".repeat(32),
            "plan_digest":id, "backend":"cpu", "platform":"macos-aarch64", "python":"environment/bin/python", "adapter":"adapter.pyz"
        })).unwrap()).unwrap();
        for name in ["archive-cache", "wheel-cache"] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join(".cortana-cache.json"), serde_json::to_vec(&json!({
                "contract_version":"cortana.python-runtime-cache.v1", "kind":name, "cache_id":"c".repeat(32)
            })).unwrap()).unwrap();
            fs::write(root.join(name).join("synthetic-cache"), b"synthetic").unwrap();
        }
        fs::write(data.path().join("source-sentinel"), b"preserve").unwrap();
        (data, id)
    }

    #[tokio::test]
    async fn native_uninstall_needs_fresh_approval_and_removes_owned_payload_without_python() {
        let (data, id) = fixture();
        let report = plan(data.path(), &id).await.unwrap();
        assert_eq!(report["operation"], "uninstall");
        assert!(uninstall(data.path(), &id, "stale").await.is_err());
        assert!(data.path().join("python-environments").join(&id).exists());
        let removed = uninstall(data.path(), &id, report["plan_digest"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(removed["kind"], "removed");
        assert!(!data.path().join("python-environments").exists());
        assert_eq!(
            fs::read(data.path().join("source-sentinel")).unwrap(),
            b"preserve"
        );
        assert!(
            data.path()
                .join(super::super::runtime_environment_store::LOCK_FILE)
                .is_file()
        );
    }

    #[tokio::test]
    async fn reinstall_instance_invalidates_previous_uninstall_approval() {
        let (data, id) = fixture();
        let report = plan(data.path(), &id).await.unwrap();
        let path = data
            .path()
            .join("python-environments")
            .join(&id)
            .join(".cortana-runtime.json");
        let mut receipt: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        receipt["installation_id"] = "d".repeat(32).into();
        fs::write(path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert!(
            uninstall(data.path(), &id, report["plan_digest"].as_str().unwrap())
                .await
                .is_err()
        );
        assert!(data.path().join("python-environments").join(id).exists());
    }

    #[tokio::test]
    async fn other_environments_and_unmarked_caches_are_preserved() {
        let (data, id) = fixture();
        let root = data.path().join("python-environments");
        fs::create_dir(root.join("unknown-runtime")).unwrap();
        fs::remove_file(root.join("archive-cache/.cortana-cache.json")).unwrap();
        let report = plan(data.path(), &id).await.unwrap();
        uninstall(data.path(), &id, report["plan_digest"].as_str().unwrap())
            .await
            .unwrap();
        assert!(root.join("unknown-runtime").is_dir());
        assert!(root.join("archive-cache/synthetic-cache").is_file());
        assert!(root.join("wheel-cache/synthetic-cache").is_file());
        assert!(!root.join(id).exists());
    }

    #[tokio::test]
    async fn unknown_receipts_and_path_traversal_cannot_authorize_removal() {
        let (data, id) = fixture();
        assert!(plan(data.path(), "../source-sentinel").await.is_err());
        fs::write(
            data.path()
                .join("python-environments")
                .join(&id)
                .join(".cortana-runtime.json"),
            b"{}",
        )
        .unwrap();
        assert!(plan(data.path(), &id).await.is_err());
        assert!(data.path().join("python-environments").join(id).exists());
    }
    #[tokio::test]
    async fn removal_resumes_after_receipt_and_cache_markers_were_already_deleted() {
        let (data, id) = fixture();
        let (root, intent, tombstone) = paths(data.path(), &id).unwrap();
        let removal = inspect(&root, &intent, &tombstone, &id).unwrap();
        let before = report(data.path(), &removal).unwrap();
        fs::write(&intent, serde_json::to_vec(&removal).unwrap()).unwrap();
        fs::create_dir(&tombstone).unwrap();
        fs::rename(root.join(&id), tombstone.join("payload")).unwrap();
        fs::remove_file(tombstone.join("payload/.cortana-runtime.json")).unwrap();
        fs::rename(root.join("archive-cache"), tombstone.join("archive-cache")).unwrap();
        fs::remove_file(tombstone.join("archive-cache/.cortana-cache.json")).unwrap();
        assert_eq!(plan(data.path(), &id).await.unwrap(), before);
        assert!(super::super::runtime_environment_store::ensure_idle(&root).is_err());
        uninstall(data.path(), &id, before["plan_digest"].as_str().unwrap())
            .await
            .unwrap();
        assert!(!root.exists());
    }

    #[tokio::test]
    async fn active_runtime_lease_prevents_removal_until_its_owner_stops() {
        let (data, id) = fixture();
        let report = plan(data.path(), &id).await.unwrap();
        let lease = super::super::runtime_environment_store::lock(data.path(), false)
            .await
            .unwrap();
        let path = data.path().to_owned();
        let removed_id = id.clone();
        let task = tokio::spawn(async move {
            uninstall(&path, &removed_id, report["plan_digest"].as_str().unwrap()).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!task.is_finished());
        assert!(data.path().join("python-environments").join(id).exists());
        drop(lease);
        task.await.unwrap().unwrap();
        assert!(!data.path().join("python-environments").exists());
    }

    #[tokio::test]
    async fn changed_cache_ownership_invalidates_approval_and_unmarked_cache_survives() {
        let (data, id) = fixture();
        let report = plan(data.path(), &id).await.unwrap();
        let root = data.path().join("python-environments");
        fs::remove_file(root.join("archive-cache/.cortana-cache.json")).unwrap();
        assert!(
            uninstall(data.path(), &id, report["plan_digest"].as_str().unwrap())
                .await
                .is_err()
        );
        let refreshed = plan(data.path(), &id).await.unwrap();
        uninstall(data.path(), &id, refreshed["plan_digest"].as_str().unwrap())
            .await
            .unwrap();
        assert!(root.join("archive-cache/synthetic-cache").is_file());
        assert!(!root.join("wheel-cache").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_environment_cannot_remove_an_external_directory() {
        let (data, id) = fixture();
        let outside = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let path = data.path().join("python-environments").join(&id);
        fs::rename(&path, outside.path().join("preserved")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("preserved"), &path).unwrap();
        assert!(plan(data.path(), &id).await.is_err());
        assert!(
            outside
                .path()
                .join("preserved/.cortana-runtime.json")
                .is_file()
        );
    }
    #[test]
    fn receipt_paths_match_installer_output_on_windows_and_unix() {
        let id = "a".repeat(64);
        for (platform, python) in [
            ("windows-x86_64", r"environment\Scripts\python.exe"),
            ("windows-x86_64", "environment/Scripts/python.exe"),
            ("linux-x86_64", "environment/bin/python"),
        ] {
            let receipt = json!({"contract_version":"cortana.python-runtime-install.v2",
                "installation_id":"b".repeat(32), "plan_digest":id, "backend":"cpu",
                "platform":platform, "python":python, "adapter":"adapter.pyz"});
            validate_receipt(&serde_json::to_vec(&receipt).unwrap(), &id).unwrap();
        }
    }
}
