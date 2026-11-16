use super::{
    ModelDownloadStore, ensure_private_directory, open_regular_readonly, reject_store_path,
};
use crate::{
    addon::{TrustedAddonKey, write_json_atomic},
    model_catalog::{VerifiedModelCatalog, read_signed_model_catalog_checked},
};
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

const MAX_CACHED_CATALOG_BYTES: usize = 16 * 1024 * 1024;

fn open_cached_catalog(path: &Path) -> io::Result<File> {
    let file = open_regular_readonly(path)?;
    if !has_single_link(&file)? {
        return Err(io::Error::other("cached catalog has multiple links"));
    }
    Ok(file)
}

#[cfg(unix)]
fn has_single_link(file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() == 1)
}

#[cfg(windows)]
fn has_single_link(file: &File) -> io::Result<bool> {
    use std::{ffi::c_void, mem::MaybeUninit, os::windows::io::AsRawHandle};

    #[repr(C)]
    struct FileInformation {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "GetFileInformationByHandle"]
        fn get_file_information_by_handle(
            handle: *mut c_void,
            information: *mut FileInformation,
        ) -> i32;
    }
    let mut information = MaybeUninit::<FileInformation>::uninit();
    // SAFETY: the file owns a valid handle; the API initializes this C-layout structure on success.
    if unsafe { get_file_information_by_handle(file.as_raw_handle(), information.as_mut_ptr()) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call initialized every field.
    Ok(unsafe { information.assume_init() }.links == 1)
}

#[cfg(not(any(unix, windows)))]
fn has_single_link(_file: &File) -> io::Result<bool> {
    Err(io::Error::other(
        "cached catalog link verification is unavailable",
    ))
}

impl ModelDownloadStore {
    fn cached_catalog_path(&self, digest: &str) -> Result<PathBuf> {
        ensure!(
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "model_catalog_cache_digest_invalid"
        );
        let path = self
            .state_dir()
            .join("catalogs")
            .join(format!("{digest}.json"));
        reject_store_path(&self.data_dir, &path)?;
        Ok(path)
    }

    /// Load an approved snapshot without network access or store writes, rechecking trust and identity.
    pub fn cached_catalog(
        &self,
        digest: &str,
        trusted_keys: &[TrustedAddonKey],
    ) -> Result<VerifiedModelCatalog> {
        self.cached_catalog_checked(digest, trusted_keys, || true)
    }

    /// Recheck the caller's cancellation or deadline between bounded reads and verification steps.
    pub fn cached_catalog_checked(
        &self,
        digest: &str,
        trusted_keys: &[TrustedAddonKey],
        mut allowed: impl FnMut() -> bool,
    ) -> Result<VerifiedModelCatalog> {
        ensure!(allowed(), "model_catalog_cache_invalid");
        let path = self.cached_catalog_path(digest)?;
        let file = open_cached_catalog(&path)
            .map_err(|_| anyhow::anyhow!("model_catalog_cache_invalid"))?;
        let catalog = read_signed_model_catalog_checked(file, trusted_keys, &mut allowed)
            .map_err(|_| anyhow::anyhow!("model_catalog_cache_invalid"))?;
        ensure!(
            catalog.digest() == digest,
            "model_catalog_cache_digest_mismatch"
        );
        Ok(catalog)
    }

    pub(super) fn cache_catalog(&self, catalog: &VerifiedModelCatalog) -> Result<()> {
        let path = self.cached_catalog_path(catalog.digest())?;
        if let Err(error) = open_cached_catalog(&path) {
            ensure!(
                error.kind() == io::ErrorKind::NotFound,
                "model_catalog_cache_invalid"
            );
        }
        let bytes = serde_json::to_vec_pretty(catalog.signed())
            .map_err(|_| anyhow::anyhow!("model_catalog_cache_invalid"))?;
        ensure!(
            bytes.len() <= MAX_CACHED_CATALOG_BYTES,
            "model_catalog_cache_too_large"
        );
        let directory = path.parent().expect("catalog cache has a parent");
        ensure_private_directory(&self.data_dir, directory)?;
        write_json_atomic(&path, catalog.signed())
            .map_err(|_| anyhow::anyhow!("model_catalog_cache_io"))
    }
}

#[cfg(test)]
mod tests {
    use super::super::ModelDownloadStore;
    use crate::{
        addon::AddonSigningKeyConfig,
        model_catalog::{SignedModelCatalog, verify_signed_model_catalog},
    };

    fn fixture() -> (
        SignedModelCatalog,
        crate::model_catalog::VerifiedModelCatalog,
        [crate::addon::TrustedAddonKey; 1],
    ) {
        let signed: SignedModelCatalog = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/model-catalog-v1.rust-signed.synthetic.json"
        ))
        .unwrap();
        let key: AddonSigningKeyConfig = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/model-catalog-v1.rust-public-key.synthetic.json"
        ))
        .unwrap();
        let keys = [key.trusted_key().unwrap()];
        let catalog = verify_signed_model_catalog(&signed, &keys).unwrap();
        (signed, catalog, keys)
    }

    #[test]
    fn checked_catalog_read_observes_cancellation_after_work_begins_without_writes() {
        let (_, catalog, keys) = fixture();
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let store = ModelDownloadStore::open(&data, 0).unwrap();
        store
            .accept_license(&catalog, &catalog.catalog().models[0].id)
            .unwrap();
        let path = store.cached_catalog_path(catalog.digest()).unwrap();
        let mut bytes = vec![b' '; 128 * 1024];
        bytes.extend(std::fs::read(&path).unwrap());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(
            store.cached_catalog(catalog.digest(), &keys).unwrap(),
            catalog
        );
        let state_path = store.state_dir().join("store.json");
        let state = std::fs::read(&state_path).unwrap();
        let mut checks = 0;
        assert!(
            store
                .cached_catalog_checked(catalog.digest(), &keys, || {
                    checks += 1;
                    checks < 4
                })
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read(&state_path).unwrap(), state);
        assert_eq!(
            store.cached_catalog(catalog.digest(), &keys).unwrap(),
            catalog
        );
    }

    #[test]
    fn approved_catalog_survives_restart_and_is_reverified_without_writes() {
        let (signed, catalog, keys) = fixture();
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let store = ModelDownloadStore::open(&data, 0).unwrap();
        assert!(store.cached_catalog(catalog.digest(), &keys).is_err());
        assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
        store
            .plan(
                &catalog,
                &catalog.catalog().models[0].id,
                &catalog.catalog().models[0].quantizations[0].name,
                catalog.catalog().models[0].quantizations[0].platforms[0],
            )
            .unwrap();
        assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
        store
            .accept_license(&catalog, &catalog.catalog().models[0].id)
            .unwrap();
        drop(store);
        let restarted = ModelDownloadStore::open(&data, 0).unwrap();
        let cached = restarted.cached_catalog(catalog.digest(), &keys).unwrap();
        assert_eq!(cached, catalog);
        let path = restarted
            .state_dir()
            .join("catalogs")
            .join(format!("{}.json", catalog.digest()));
        let bytes = std::fs::read(&path).unwrap();
        let envelope: SignedModelCatalog = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(envelope, signed);
        assert!(restarted.cached_catalog(catalog.digest(), &[]).is_err());
        let other_digest = "a".repeat(64);
        let other_path = restarted
            .state_dir()
            .join("catalogs")
            .join(format!("{other_digest}.json"));
        std::fs::write(&other_path, &bytes).unwrap();
        assert_eq!(
            restarted
                .cached_catalog(&other_digest, &keys)
                .unwrap_err()
                .to_string(),
            "model_catalog_cache_digest_mismatch"
        );

        let mut tampered = envelope;
        tampered.catalog.models[0].max_tokens += 1;
        std::fs::write(&path, serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(restarted.cached_catalog(catalog.digest(), &keys).is_err());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            serde_json::to_vec(&tampered).unwrap()
        );
        assert!(restarted.cached_catalog("../../unowned", &keys).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn cache_rejects_linked_entries_and_directories_without_modifying_targets() {
        let (_, catalog, keys) = fixture();
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let store = ModelDownloadStore::open(&data, 0).unwrap();
        let model_id = &catalog.catalog().models[0].id;
        store.accept_license(&catalog, model_id).unwrap();
        let path = store.cached_catalog_path(catalog.digest()).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("unowned.json");
        std::fs::write(&target, b"unowned content").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(store.cached_catalog(catalog.digest(), &keys).is_err());
        assert!(store.accept_license(&catalog, model_id).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"unowned content");
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.path(), path.parent().unwrap()).unwrap();
        assert!(store.cached_catalog(catalog.digest(), &keys).is_err());
        assert!(store.accept_license(&catalog, model_id).is_err());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
    }

    #[test]
    fn cache_rejects_hard_link_aliases_without_reading_or_replacing_them() {
        let (_, catalog, keys) = fixture();
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let store = ModelDownloadStore::open(&data, 0).unwrap();
        let model_id = &catalog.catalog().models[0].id;
        store.accept_license(&catalog, model_id).unwrap();
        let path = store.cached_catalog_path(catalog.digest()).unwrap();
        let original = std::fs::read(&path).unwrap();
        let state_path = store.state_dir().join("store.json");
        let state = std::fs::read(&state_path).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let alias = outside.path().join("foreign-alias.json");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(store.cached_catalog(catalog.digest(), &keys).is_err());
        assert!(store.accept_license(&catalog, model_id).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read(&alias).unwrap(), original);
        assert_eq!(std::fs::read(&state_path).unwrap(), state);
    }
}
