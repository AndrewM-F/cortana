//! Where the local tools Cortana depends on live: executables on the search
//! path, the user-scoped connector environment, and the connector workspace
//! each Desktop release bundles for installing it.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Find `name` on `PATH`, `~/.local/bin`, `~/.cargo/bin` and, on Unix, the
/// Homebrew prefixes a GUI-launched process does not inherit. A name with a
/// directory is checked as given.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 {
        return is_executable(candidate).then(|| candidate.to_path_buf());
    }
    executable_search_paths()
        .into_iter()
        .flat_map(|directory| executable_names(name).map(move |name| directory.join(name)))
        .find(|candidate| is_executable(candidate))
}

/// A regular file the current user may execute.
pub fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.is_file()
            && path
                .metadata()
                .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn executable_search_paths() -> Vec<PathBuf> {
    let mut paths = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    let mut extra = Vec::new();
    if let Some(home) = dirs::home_dir() {
        extra.extend([home.join(".local/bin"), home.join(".cargo/bin")]);
    }
    // GUI-launched macOS processes often do not inherit the shell's Homebrew
    // path. Include the conventional prefixes so readiness and installers
    // work consistently from Finder, the Dock, and a terminal.
    #[cfg(unix)]
    extra.extend([
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
    ]);
    for path in extra {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

#[cfg(not(windows))]
fn executable_names(name: &str) -> impl Iterator<Item = OsString> {
    vec![OsString::from(name)].into_iter()
}

#[cfg(windows)]
fn executable_names(name: &str) -> impl Iterator<Item = OsString> {
    let mut names = vec![OsString::from(name)];
    if Path::new(name).extension().is_none() {
        names.push(OsString::from(format!("{name}.exe")));
        names.push(OsString::from(format!("{name}.cmd")));
    }
    names.into_iter()
}

/// Candidate connector virtualenvs, most specific first: under an absolute
/// `CORTANA_INSTALL_PREFIX`, then under the user's home. The installer
/// creates the first; readiness accepts any.
pub fn connector_venv_dirs() -> Vec<PathBuf> {
    connector_venv_dirs_from(
        std::env::var_os("CORTANA_INSTALL_PREFIX").map(PathBuf::from),
        dirs::home_dir(),
    )
}

fn connector_venv_dirs_from(prefix: Option<PathBuf>, home: Option<PathBuf>) -> Vec<PathBuf> {
    let prefix = prefix
        .filter(|prefix| prefix.is_absolute())
        .map(|prefix| prefix.join("share/cortana/venv"));
    let home = home.map(|home| home.join(".local/share/cortana/venv"));
    prefix.into_iter().chain(home).collect()
}

/// The `cortana-connectors` entry point inside a connector virtualenv.
pub fn connector_executable(venv: &Path) -> PathBuf {
    if cfg!(windows) {
        venv.join("Scripts/cortana-connectors.exe")
    } else {
        venv.join("bin/cortana-connectors")
    }
}

/// The interpreter inside a connector virtualenv.
pub fn connector_python(venv: &Path) -> PathBuf {
    if cfg!(windows) {
        venv.join("Scripts/python.exe")
    } else {
        venv.join("bin/python")
    }
}

/// The first candidate that holds the bundled connector workspace: the
/// Python project (`pyproject.toml` and `src/cortana`) the installer turns
/// into the connector environment.
pub fn connector_workspace(
    candidates: impl IntoIterator<Item = PathBuf>,
) -> Result<PathBuf, String> {
    candidates
        .into_iter()
        .find(|candidate| {
            candidate.join("pyproject.toml").is_file()
                && candidate.join("src").join("cortana").is_dir()
        })
        .ok_or_else(|| "bundled connector workspace is unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_tools_are_not_found() {
        assert!(find_executable("cortana-tool-that-does-not-exist").is_none());
        assert!(!is_executable(Path::new("/nonexistent/cortana")));
    }

    #[test]
    fn connector_environments_use_only_absolute_prefixes_then_home() {
        let (prefix, home) = if cfg!(windows) {
            (
                PathBuf::from(r"C:\opt\cortana"),
                PathBuf::from(r"C:\Users\example"),
            )
        } else {
            (
                PathBuf::from("/opt/cortana"),
                PathBuf::from("/Users/example"),
            )
        };
        assert_eq!(
            connector_venv_dirs_from(Some(prefix.clone()), Some(home.clone())),
            [
                prefix.join("share/cortana/venv"),
                home.join(".local/share/cortana/venv")
            ]
        );
        assert_eq!(
            connector_venv_dirs_from(Some(PathBuf::from("relative")), Some(home.clone())),
            [home.join(".local/share/cortana/venv")]
        );
        assert!(connector_venv_dirs_from(None, None).is_empty());
        let venv = home.join(".local/share/cortana/venv");
        let (executable, python) = if cfg!(windows) {
            ("Scripts/cortana-connectors.exe", "Scripts/python.exe")
        } else {
            ("bin/cortana-connectors", "bin/python")
        };
        assert_eq!(connector_executable(&venv), venv.join(executable));
        assert_eq!(connector_python(&venv), venv.join(python));
    }

    #[test]
    fn the_connector_workspace_must_be_a_complete_python_project() {
        let directory = tempfile::tempdir().expect("tempdir");
        let incomplete = directory.path().join("incomplete");
        let complete = directory.path().join("complete");
        std::fs::create_dir_all(&incomplete).expect("incomplete");
        std::fs::create_dir_all(complete.join("src/cortana")).expect("complete");
        std::fs::write(complete.join("pyproject.toml"), "").expect("pyproject");
        assert_eq!(
            connector_workspace([incomplete.clone(), complete.clone()]),
            Ok(complete)
        );
        assert_eq!(
            connector_workspace([incomplete]),
            Err("bundled connector workspace is unavailable".into())
        );
    }
}
