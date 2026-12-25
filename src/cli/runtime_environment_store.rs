use super::runtime_environment::{open_regular, regular_bytes};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{fs, path::Path, time::Duration};

pub(super) const LOCK_FILE: &str = ".cortana-python-runtime.lock";
pub(super) const CACHE_MARKER: &str = ".cortana-cache.json";

pub(super) fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) struct StoreLease {
    file: fs::File,
}

impl Drop for StoreLease {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

pub(super) async fn lock(data: &Path, exclusive: bool) -> Result<StoreLease> {
    let file = open_regular(&data.join(LOCK_FILE))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            file.metadata()?.nlink() == 1,
            "runtime_environment_lock_not_owned"
        );
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let result = if exclusive {
            fs2::FileExt::try_lock_exclusive(&file)
        } else {
            fs2::FileExt::try_lock_shared(&file)
        };
        match result {
            Ok(()) => return Ok(StoreLease { file }),
            Err(error)
                if error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(error) => return Err(error).context("runtime_environment_in_use"),
        }
    }
}

/// Fail with `runtime_environment_in_use` while a running model holds the lock,
/// which an install needs for itself. Nothing holds a lock that does not exist.
pub(super) async fn ensure_unused(data: &Path) -> Result<()> {
    match fs::symlink_metadata(data.join(LOCK_FILE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => lock(data, true).await.map(drop),
    }
}

pub(super) fn ensure_idle(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root.join(".cortana-runtime.lock")) {
        Ok(_) => anyhow::bail!("runtime_environment_legacy_layout"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match fs::read_dir(root) {
        Ok(entries) => {
            for (index, entry) in entries.enumerate() {
                ensure!(index < 4096, "runtime_environment_namespace_oversized");
                let name = entry?.file_name();
                ensure!(
                    !name.to_str().is_some_and(
                        |name| name.starts_with(".runtime-removal-") && name.ends_with(".json")
                    ),
                    "runtime_environment_removal_pending"
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheOwner {
    contract_version: String,
    kind: String,
    cache_id: String,
}

pub(super) fn cache_hash(root: &Path, kind: &str) -> Result<String> {
    ensure!(
        matches!(kind, "archive-cache" | "wheel-cache"),
        "runtime_environment_cache_invalid"
    );
    let bytes = regular_bytes(&root.join(kind).join(CACHE_MARKER), 4096)?;
    let owner: CacheOwner = serde_json::from_slice(&bytes)?;
    ensure!(
        owner.contract_version == "cortana.python-runtime-cache.v1"
            && owner.kind == kind
            && is_hex(&owner.cache_id, 32),
        "runtime_environment_cache_not_owned"
    );
    Ok(cortana::util::sha256_hex(bytes))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_running_model_is_named_as_the_reason_an_install_cannot_start() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        ensure_unused(&data).await.unwrap();
        assert!(!data.join(LOCK_FILE).exists());
        fs::write(data.join(LOCK_FILE), b"").unwrap();
        ensure_unused(&data).await.unwrap();
        let running_model = lock(&data, false).await.unwrap();
        let error = ensure_unused(&data).await.unwrap_err();
        assert_eq!(error.to_string(), "runtime_environment_in_use");
        drop(running_model);
        ensure_unused(&data).await.unwrap();
    }

    #[tokio::test]
    async fn ending_a_store_lease_releases_its_lock_despite_a_duplicate_descriptor() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        fs::write(data.join(LOCK_FILE), b"").unwrap();
        let lease = lock(&data, true).await.unwrap();
        let duplicate = lease.file.try_clone().unwrap();
        drop(lease);
        let contender = open_regular(&data.join(LOCK_FILE)).unwrap();
        fs2::FileExt::try_lock_exclusive(&contender)
            .expect("an ended lease cannot retain the operation lock");
        fs2::FileExt::unlock(&contender).unwrap();
        drop(duplicate);
    }
}
