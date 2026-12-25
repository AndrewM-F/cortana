//! A program for the services of an AppImage.
//!
//! An AppImage runs from a mount that goes away when the app quits, and the
//! services' private `/tmp` hides it even before that. The services therefore
//! run a copy in the user's data folder. Its path never changes, so an update
//! only replaces the file, and the services outlive a moved or deleted AppImage.

use std::io::Read;

use super::*;

/// Not in Cortana's own data folder, which the owner can move, back up and restore.
const DIRECTORY: &str = "cortana-services";
const FILE_NAME: &str = "cortana";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Reads the version a program reports about itself.
pub(super) type ReadVersion<'a> = &'a dyn Fn(&Path) -> Option<semver::Version>;

/// The copy the services run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ServiceProgram {
    path: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CopyState {
    Current,
    Missing,
    Outdated,
    /// Left by a newer AppImage than this one.
    Newer,
}

impl ServiceProgram {
    pub(super) fn locate() -> Result<Self> {
        let data = dirs::data_local_dir().context("home directory is unavailable")?;
        Ok(Self::within(&data))
    }

    pub(super) fn within(data: &Path) -> Self {
        Self {
            path: data.join(DIRECTORY).join(FILE_NAME),
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn directory(&self) -> &Path {
        self.path.parent().expect("the copy has a folder")
    }

    /// How the copy compares with `source`, the program of the running AppImage.
    pub(super) fn state(&self, source: &Path, version: ReadVersion<'_>) -> Result<CopyState> {
        match self.path.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CopyState::Missing);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("read {}", self.path.display()));
            }
            Ok(_) => {}
        }
        if same_contents(source, &self.path).unwrap_or(false) {
            return Ok(CopyState::Current);
        }
        // A copy that cannot tell its version cannot run a service either.
        Ok(match version(&self.path) {
            Some(copied) if copied > this_version() => CopyState::Newer,
            _ => CopyState::Outdated,
        })
    }

    /// Put `source` in place in one step: a service that starts meanwhile gets
    /// the old program or the new one, and a failure keeps the old one.
    pub(super) fn replace(&self, source: &Path, version: ReadVersion<'_>) -> Result<()> {
        let copy = || -> Result<()> {
            let directory = self.directory();
            std::fs::create_dir_all(directory)?;
            let mut temporary = tempfile::Builder::new()
                .prefix(".cortana-")
                .tempfile_in(directory)?;
            std::io::copy(&mut std::fs::File::open(source)?, &mut temporary)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                temporary
                    .as_file()
                    .set_permissions(std::fs::Permissions::from_mode(0o700))?;
            }
            temporary.as_file().sync_all()?;
            // Closed first: Linux does not run a file that is open for writing.
            let temporary = temporary.into_temp_path();
            anyhow::ensure!(
                version(&temporary) == Some(this_version()),
                "the copied program does not run there; the folder may not allow programs"
            );
            temporary.persist(&self.path)?;
            Ok(())
        };
        copy().with_context(|| {
            format!(
                "copy Cortana out of the AppImage to {}, where background services can run it",
                self.path.display()
            )
        })
    }

    pub(super) fn remove(&self) -> Result<()> {
        match std::fs::remove_dir_all(self.directory()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).with_context(|| format!("remove {}", self.directory().display()))
            }
            _ => Ok(()),
        }
    }
}

fn this_version() -> semver::Version {
    semver::Version::parse(VERSION).expect("Cargo checks the package version")
}

/// The version in the output of `cortana --version`.
pub(super) fn reported_version(program: &Path) -> Option<semver::Version> {
    let output = Command::new(program).arg("--version").output().ok()?;
    let output = String::from_utf8(output.stdout).ok()?;
    semver::Version::parse(output.trim().strip_prefix("cortana ")?).ok()
}

/// Whether `path` is in an image that is unmounted, or a folder that is
/// deleted, when the AppImage quits. `mount` is where its runtime says it is.
pub(super) fn is_inside_appimage(path: &Path, mount: Option<&Path>) -> bool {
    mount
        .filter(|mount| mount.is_absolute() && mount.parent().is_some())
        .and_then(|mount| mount.canonicalize().ok())
        .is_some_and(|mount| path.starts_with(mount))
        || path.components().any(|part| {
            let part = part.as_os_str().to_string_lossy();
            part.starts_with(".mount_") || part.starts_with("appimage_extracted_")
        })
}

/// [`is_inside_appimage`] for the AppImage this process was started from. An
/// installed Cortana that another AppImage starts inherits these variables, so
/// they alone say nothing.
pub(super) fn is_inside_running_appimage(path: &Path) -> bool {
    let mount = std::env::var_os("APPIMAGE").and_then(|_| std::env::var_os("APPDIR"));
    cfg!(target_os = "linux") && is_inside_appimage(path, mount.as_deref().map(Path::new))
}

fn same_contents(left: &Path, right: &Path) -> std::io::Result<bool> {
    let (left, right) = (std::fs::File::open(left)?, std::fs::File::open(right)?);
    if left.metadata()?.len() != right.metadata()?.len() {
        return Ok(false);
    }
    const CHUNK: u64 = 256 * 1024;
    let (mut left_chunk, mut right_chunk) = (Vec::new(), Vec::new());
    loop {
        left_chunk.clear();
        right_chunk.clear();
        (&left).take(CHUNK).read_to_end(&mut left_chunk)?;
        (&right).take(CHUNK).read_to_end(&mut right_chunk)?;
        if left_chunk != right_chunk {
            return Ok(false);
        }
        if left_chunk.is_empty() {
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests;
