use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Component, Path, PathBuf},
};

pub struct ManagedEnvironmentLease {
    _file: File,
    directory: PathBuf,
}

#[must_use = "retain the environment guard throughout runtime use"]
pub struct VerifiedModelEnvironment {
    lease: ManagedEnvironmentLease,
    program: PathBuf,
    adapter: PathBuf,
}

impl VerifiedModelEnvironment {
    pub fn open(
        data: &Path,
        environment: &str,
        backend: &str,
        adapter_sha256: &str,
    ) -> Result<Self> {
        ensure!(
            is_digest(environment, 64) && is_digest(adapter_sha256, 64),
            "model_environment_identity_invalid"
        );
        ensure!(
            matches!(backend, "cpu" | "cuda" | "rocm"),
            "model_environment_backend_unavailable"
        );
        let directory = data.join("python-environments").join(environment);
        let program = directory.join(if cfg!(windows) {
            "environment/Scripts/python.exe"
        } else {
            "environment/bin/python"
        });
        let lease = ManagedEnvironmentLease::for_program(&program)?
            .context("model_environment_not_owned")?;
        let receipt_file = regular_file(&directory.join(".cortana-runtime.json"))?;
        let mut bytes = Vec::new();
        receipt_file.take(16_385).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 16_384, "model_environment_receipt_oversized");
        let receipt: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            receipt["backend"] == backend && receipt["adapter_sha256"] == adapter_sha256,
            "model_environment_receipt_mismatch"
        );
        let adapter = directory.join("adapter.pyz");
        let file = regular_file(&adapter)?;
        ensure!(
            file.metadata()?.len() <= 256 * 1024,
            "model_environment_adapter_oversized"
        );
        let mut bytes = Vec::new();
        file.take(256 * 1024 + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 256 * 1024 && crate::util::sha256_hex(&bytes) == adapter_sha256,
            "model_environment_adapter_mismatch"
        );
        Ok(Self {
            lease,
            program,
            adapter,
        })
    }

    pub fn program(&self) -> &Path {
        &self.program
    }
    pub fn adapter(&self) -> &Path {
        &self.adapter
    }
    pub fn command_environment(&self) -> Result<std::collections::BTreeMap<&'static str, PathBuf>> {
        self.lease.command_environment()
    }
}

#[cfg(unix)]
impl std::os::fd::AsRawFd for VerifiedModelEnvironment {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.lease)
    }
}

fn is_digest(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn real_directory(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)?;
        ensure!(
            metadata.is_dir() && !metadata.is_symlink(),
            "runtime_environment_directory_invalid"
        );
    }
    Ok(())
}

fn regular_file(path: &Path) -> Result<File> {
    real_directory(
        path.parent()
            .context("runtime_environment_parent_missing")?,
    )?;
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !metadata.is_symlink(),
        "runtime_environment_file_invalid"
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    ensure!(
        file.metadata()?.is_file() && !file.metadata()?.is_symlink(),
        "runtime_environment_file_invalid"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            file.metadata()?.nlink() == 1,
            "runtime_environment_file_not_owned"
        );
    }
    Ok(file)
}

impl ManagedEnvironmentLease {
    pub fn for_program(program: &Path) -> Result<Option<Self>> {
        let Some(environment) = program.parent().and_then(Path::parent) else {
            return Ok(None);
        };
        let Some(directory) = environment.parent() else {
            return Ok(None);
        };
        let Some(root) = directory.parent().filter(|path| {
            path.file_name()
                .is_some_and(|name| name == "python-environments")
        }) else {
            return Ok(None);
        };
        ensure!(
            program.is_absolute()
                && !program
                    .components()
                    .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
                && environment
                    .file_name()
                    .is_some_and(|name| name == "environment"),
            "runtime_environment_program_invalid"
        );
        let id = directory
            .file_name()
            .and_then(|value| value.to_str())
            .context("runtime_environment_id_invalid")?;
        ensure!(is_digest(id, 64), "runtime_environment_id_invalid");
        let relative = if cfg!(windows) {
            "environment/Scripts/python.exe"
        } else {
            "environment/bin/python"
        };
        ensure!(
            program == directory.join(relative),
            "runtime_environment_program_invalid"
        );
        let data = root.parent().context("runtime_environment_data_missing")?;
        let file = regular_file(&data.join(".cortana-python-runtime.lock"))?;
        fs2::FileExt::try_lock_shared(&file).context("runtime_environment_in_use")?;
        real_directory(directory)?;
        for (index, entry) in fs::read_dir(root)?.enumerate() {
            ensure!(index < 4096, "runtime_environment_namespace_oversized");
            let name = entry?.file_name();
            ensure!(
                !name.to_str().is_some_and(
                    |name| name.starts_with(".runtime-removal-") && name.ends_with(".json")
                ),
                "runtime_environment_removal_pending"
            );
        }
        let receipt_file = regular_file(&directory.join(".cortana-runtime.json"))?;
        ensure!(
            receipt_file.metadata()?.len() <= 16_384,
            "runtime_environment_receipt_oversized"
        );
        let mut bytes = Vec::new();
        receipt_file.take(16_385).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 16_384,
            "runtime_environment_receipt_oversized"
        );
        let receipt: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            receipt["contract_version"] == "cortana.python-runtime-install.v2"
                && receipt["plan_digest"] == id
                && receipt["installation_id"]
                    .as_str()
                    .is_some_and(|value| is_digest(value, 32))
                && receipt["python"]
                    .as_str()
                    .is_some_and(|value| Path::new(value) == Path::new(relative))
                && receipt["adapter"] == "adapter.pyz",
            "runtime_environment_receipt_not_owned"
        );
        if fs::symlink_metadata(program)?.is_symlink() {
            let base = directory.join("python-dist/python").join(if cfg!(windows) {
                "python.exe"
            } else {
                "bin/python3.11"
            });
            let _base_file = regular_file(&base)?;
            ensure!(
                program.canonicalize()? == base.canonicalize()?,
                "runtime_environment_interpreter_link_invalid"
            );
        } else {
            let _program_file = regular_file(program)?;
        }
        ensure!(program.is_file(), "runtime_environment_program_missing");
        Ok(Some(Self {
            _file: file,
            directory: directory.to_owned(),
        }))
    }

    pub fn command_environment(&self) -> Result<std::collections::BTreeMap<&'static str, PathBuf>> {
        for name in [
            "temporary",
            "cache",
            "cache/huggingface",
            "cache/torch",
            "cache/torchinductor",
            "cache/xdg",
        ] {
            let path = self.directory.join(name);
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = builder;
                builder.mode(0o700);
                builder
            };
            match builder.create(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            real_directory(&path)?;
        }
        Ok([
            ("TMPDIR", "temporary"),
            ("TMP", "temporary"),
            ("TEMP", "temporary"),
            ("HF_HOME", "cache/huggingface"),
            ("TORCH_HOME", "cache/torch"),
            ("TORCHINDUCTOR_CACHE_DIR", "cache/torchinductor"),
            ("XDG_CACHE_HOME", "cache/xdg"),
        ]
        .into_iter()
        .map(|(name, path)| (name, self.directory.join(path)))
        .collect())
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }
}

#[cfg(unix)]
impl std::os::fd::AsRawFd for ManagedEnvironmentLease {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self._file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_environment_requires_the_approved_adapter_and_backend() {
        let (data, program) = fixture();
        let root = data.path().canonicalize().unwrap();
        let directory = program
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let id = directory.file_name().unwrap().to_str().unwrap();
        let adapter = directory.join("adapter.pyz");
        fs::write(&adapter, b"synthetic adapter").unwrap();
        let receipt_path = directory.join(".cortana-runtime.json");
        let mut receipt: Value = serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        let digest = crate::util::sha256_hex(b"synthetic adapter");
        receipt["adapter_sha256"] = digest.clone().into();
        receipt["backend"] = "cpu".into();
        fs::write(receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        let verified = VerifiedModelEnvironment::open(&root, id, "cpu", &digest).unwrap();
        assert_eq!(verified.program(), program);
        assert_eq!(verified.adapter(), adapter);
        assert!(VerifiedModelEnvironment::open(&root, id, "cuda", &digest).is_err());
        assert!(VerifiedModelEnvironment::open(&root, id, "cpu", &"f".repeat(64)).is_err());
        fs::write(adapter, b"tampered adapter").unwrap();
        assert!(VerifiedModelEnvironment::open(&root, id, "cpu", &digest).is_err());
    }
    use serde_json::json;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let data = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let id = "a".repeat(64);
        let directory = data.path().join("python-environments").join(&id);
        let relative = if cfg!(windows) {
            "environment/Scripts/python.exe"
        } else {
            "environment/bin/python"
        };
        let program = directory.join(relative);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, b"synthetic executable").unwrap();
        fs::write(data.path().join(".cortana-python-runtime.lock"), b"0").unwrap();
        fs::write(directory.join(".cortana-runtime.json"), serde_json::to_vec(&json!({
            "contract_version":"cortana.python-runtime-install.v2", "installation_id":"b".repeat(32), "plan_digest":id,
            "python":relative,"adapter":"adapter.pyz"
        })).unwrap()).unwrap();
        (data, program)
    }

    #[test]
    fn managed_program_lease_blocks_removal_and_releases_on_drop() {
        let (data, program) = fixture();
        let lease = ManagedEnvironmentLease::for_program(&program)
            .unwrap()
            .expect("managed lease");
        let removal = fs::File::open(data.path().join(".cortana-python-runtime.lock")).unwrap();
        assert!(fs2::FileExt::try_lock_exclusive(&removal).is_err());
        drop(lease);
        fs2::FileExt::try_lock_exclusive(&removal).unwrap();
    }

    #[test]
    fn incomplete_removal_and_unowned_receipts_refuse_a_runtime_launch() {
        let (data, program) = fixture();
        let root = data.path().join("python-environments");
        fs::write(root.join(".runtime-removal-synthetic.json"), b"{}").unwrap();
        assert!(ManagedEnvironmentLease::for_program(&program).is_err());
        fs::remove_file(root.join(".runtime-removal-synthetic.json")).unwrap();
        fs::write(
            root.join("a".repeat(64)).join(".cortana-runtime.json"),
            b"{}",
        )
        .unwrap();
        assert!(ManagedEnvironmentLease::for_program(&program).is_err());
    }

    #[test]
    fn custom_external_program_does_not_create_managed_runtime_metadata() {
        let directory = tempfile::tempdir().unwrap();
        assert!(
            ManagedEnvironmentLease::for_program(&directory.path().join("custom-python"))
                .unwrap()
                .is_none()
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }
    #[test]
    fn generated_runtime_caches_are_confined_and_linked_cache_dirs_are_refused() {
        let (_data, program) = fixture();
        let lease = ManagedEnvironmentLease::for_program(&program)
            .unwrap()
            .unwrap();
        let environment = lease.command_environment().unwrap();
        assert_eq!(environment.len(), 7);
        for path in environment.values() {
            assert!(path.starts_with(lease.directory()));
            assert!(path.is_dir());
        }
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let cache = lease.directory().join("cache/torch");
            fs::remove_dir(&cache).unwrap();
            std::os::unix::fs::symlink(outside.path(), &cache).unwrap();
            assert!(lease.command_environment().is_err());
            assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        }
    }
    #[cfg(unix)]
    #[test]
    fn managed_interpreter_link_must_resolve_to_its_own_extracted_python() {
        let (_data, program) = fixture();
        let outside = tempfile::tempdir().unwrap();
        let external = outside.path().join("python");
        fs::write(&external, b"synthetic unrelated executable").unwrap();
        fs::remove_file(&program).unwrap();
        std::os::unix::fs::symlink(&external, &program).unwrap();
        assert!(ManagedEnvironmentLease::for_program(&program).is_err());
        fs::remove_file(&program).unwrap();
        let base = program
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("python-dist/python/bin/python3.11");
        fs::create_dir_all(base.parent().unwrap()).unwrap();
        fs::write(&base, b"synthetic owned interpreter").unwrap();
        std::os::unix::fs::symlink(&base, &program).unwrap();
        assert!(
            ManagedEnvironmentLease::for_program(&program)
                .unwrap()
                .is_some()
        );
    }
}
