//! Small shared helpers used across the core crate.

use std::path::Path;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

/// File name of the SQLite store inside a dedicated data-plane directory.
pub(crate) const DATA_PLANE_STORE_FILE: &str = "store.sqlite3";
/// Files SQLite creates beside a data-plane store.
const DATA_PLANE_STORE_SUFFIXES: [&str; 4] = ["", "-wal", "-shm", "-journal"];

/// Lowercase hexadecimal encoding of `bytes`.
pub fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(char::from(DIGITS[usize::from(byte >> 4)]));
        encoded.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    encoded
}

/// Lowercase hexadecimal SHA-256 of `bytes` (64 characters).
pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    hex_lower(&Sha256::digest(bytes.as_ref()))
}

/// Prepare a dedicated data-plane directory for a new tenant or workspace.
///
/// The directory must be new or empty: deletion later removes the store files
/// Cortana created there, so adopting a populated directory would hand its
/// unrelated contents to the data-plane lifecycle. The control-plane registry
/// file is refused as a location after both paths are canonicalized, so `..`
/// segments or symlinks cannot place the registry inside the data plane.
pub(crate) fn prepare_data_plane_dir(store_path: &Path, registry_file: &Path) -> Result<()> {
    match std::fs::symlink_metadata(store_path) {
        Ok(metadata) => {
            if !metadata.is_dir() {
                bail!(
                    "data plane path {} exists and is not a directory",
                    store_path.display()
                );
            }
            let mut entries = std::fs::read_dir(store_path).with_context(|| {
                format!("failed to inspect data plane at {}", store_path.display())
            })?;
            if entries.next().is_some() {
                bail!(
                    "data plane directory {} must be new or empty",
                    store_path.display()
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect data plane at {}", store_path.display())
            });
        }
    }
    std::fs::create_dir_all(store_path)
        .with_context(|| format!("failed to create data plane at {}", store_path.display()))?;
    let canonical_store = std::fs::canonicalize(store_path)
        .with_context(|| format!("failed to resolve data plane {}", store_path.display()))?;
    let canonical_registry = std::fs::canonicalize(registry_file).with_context(|| {
        format!(
            "failed to resolve control-plane registry {}",
            registry_file.display()
        )
    })?;
    if canonical_registry.starts_with(&canonical_store) {
        bail!("data plane cannot contain the control-plane registry");
    }
    Ok(())
}

/// Destroy a data plane created by [`prepare_data_plane_dir`]: remove only
/// the store files Cortana created, then the directory itself when it is
/// empty. Anything else placed there is left in place, never removed
/// recursively. A missing directory is already destroyed.
pub(crate) fn destroy_data_plane(store_path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(store_path) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => bail!(
            "data plane path {} is not a directory",
            store_path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect data plane at {}", store_path.display())
            });
        }
    }
    for suffix in DATA_PLANE_STORE_SUFFIXES {
        let file = store_path.join(format!("{DATA_PLANE_STORE_FILE}{suffix}"));
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("failed to destroy {}", file.display()));
            }
        }
    }
    match std::fs::remove_dir(store_path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            // Foreign files keep the directory; the store bytes are gone.
            Ok(())
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to remove data plane directory {}",
                store_path.display()
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_plane_requires_an_empty_directory_and_destroys_only_store_files() {
        let root = tempfile::tempdir().expect("temp dir");
        let registry = root.path().join("registry.sqlite3");
        std::fs::write(&registry, b"registry").expect("registry");

        let populated = root.path().join("populated");
        std::fs::create_dir_all(&populated).expect("dir");
        std::fs::write(populated.join("keep.txt"), b"user data").expect("file");
        assert!(prepare_data_plane_dir(&populated, &registry).is_err());

        // The registry's own directory is refused, including a `..` spelling.
        assert!(prepare_data_plane_dir(root.path(), &registry).is_err());
        std::fs::create_dir_all(root.path().join("plane")).expect("plane");
        let dotted = root.path().join("plane").join("..");
        assert!(prepare_data_plane_dir(&dotted, &registry).is_err());

        let plane = root.path().join("fresh");
        prepare_data_plane_dir(&plane, &registry).expect("fresh dir");
        for suffix in DATA_PLANE_STORE_SUFFIXES {
            std::fs::write(plane.join(format!("{DATA_PLANE_STORE_FILE}{suffix}")), b"x")
                .expect("store file");
        }
        std::fs::write(plane.join("foreign.txt"), b"not ours").expect("foreign");
        destroy_data_plane(&plane).expect("destroy");
        assert!(plane.join("foreign.txt").exists());
        assert!(!plane.join(DATA_PLANE_STORE_FILE).exists());
        std::fs::remove_file(plane.join("foreign.txt")).expect("cleanup");
        destroy_data_plane(&plane).expect("destroy empty");
        assert!(!plane.exists());
        destroy_data_plane(&plane).expect("missing is fine");
    }

    #[test]
    fn sha256_hex_matches_the_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(hex_lower(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
    }
}
