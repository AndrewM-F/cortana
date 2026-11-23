//! Verified database backups and restores through the bundled runtime's
//! `backup` and `restore` commands.
//!
//! The shell chooses the snapshot path with its native dialog. Each function
//! takes that choice as a future, so the approval check runs before any
//! dialog opens, and a cancelled dialog returns `Ok(None)`.

use std::{
    ffi::OsStr,
    fs,
    future::Future,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use serde::Serialize;

use crate::{
    cli::CortanaCli,
    services::{self, ServiceReport},
    settings, unix_now,
};

/// Time allowed for a backup or restore of an empty database. Larger
/// databases get [`COMMAND_SECONDS_PER_GIB`] more per GiB, since the runtime
/// copies and then integrity-checks the whole file.
const BASE_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const COMMAND_SECONDS_PER_GIB: u64 = 120;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_DETAIL_BYTES: usize = 4 * 1024;
/// The Desktop control plane refuses snapshots larger than this bound before
/// restore and after backup. This keeps picker-selected paths and runtime
/// output bounded even when a machine contains an unexpectedly large index.
pub const MAX_BACKUP_BYTES: u64 = 8 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct DatabaseActionResult {
    pub action: String,
    pub path: String,
    pub bytes: u64,
    pub detail: String,
}

/// Write a verified snapshot of the database to the path `pick` chooses,
/// which must not exist yet.
pub async fn backup(
    cli: &CortanaCli,
    config_path: &Path,
    approved: bool,
    pick: impl Future<Output = Result<Option<String>, String>>,
) -> Result<Option<DatabaseActionResult>, String> {
    if !approved {
        return Err("database backup requires explicit approval".into());
    }
    let Some(path) = pick.await? else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    let audit = |outcome: &str, bytes: Option<u64>, detail: Option<&str>| {
        audit(config_path, "backup", &path, outcome, bytes, detail)
    };
    let fail = |bytes: Option<u64>, error: String| {
        audit("failed", bytes, Some(&error));
        error
    };
    validate_export_path(&path).map_err(|error| fail(None, error))?;
    let timeout = command_timeout(database_bytes(config_path));
    let detail = match run(cli, config_path, "backup", &path, &[], timeout).await {
        Ok(detail) => detail,
        Err(error) => {
            // A killed or failed backup can leave the runtime's staging file
            // (`<name>.<uuid>.partial`) next to the chosen destination.
            remove_partial_snapshots(&path);
            return Err(fail(None, error));
        }
    };
    let bytes = validate_snapshot_file(&path, false).map_err(|error| fail(None, error))?;
    if !detail.contains("backup verified") {
        return Err(fail(
            Some(bytes),
            "bundled Cortana backup returned an unexpected result".into(),
        ));
    }
    audit("succeeded", Some(bytes), None);
    Ok(Some(DatabaseActionResult {
        action: "backup".into(),
        path: path.display().to_string(),
        bytes,
        detail,
    }))
}

/// Replace the database with the snapshot `pick` chooses. Every Cortana
/// service must be stopped first.
pub async fn restore(
    cli: &CortanaCli,
    config_path: &Path,
    approved: bool,
    pick: impl Future<Output = Result<Option<String>, String>>,
) -> Result<Option<DatabaseActionResult>, String> {
    if !approved {
        return Err("database restore requires explicit approval".into());
    }
    let Some(path) = pick.await? else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    let audit = |outcome: &str, bytes: Option<u64>, detail: Option<&str>| {
        audit(config_path, "restore", &path, outcome, bytes, detail)
    };
    let fail = |bytes: Option<u64>, error: String| {
        audit("failed", bytes, Some(&error));
        error
    };
    let bytes = validate_snapshot_file(&path, true).map_err(|error| fail(None, error))?;
    let report = services::status(cli, config_path)
        .await
        .map_err(|error| fail(Some(bytes), error))?;
    ensure_services_stopped(&report).map_err(|error| fail(Some(bytes), error))?;
    let detail = run(
        cli,
        config_path,
        "restore",
        &path,
        &["--force"],
        command_timeout(bytes),
    )
    .await
    .map_err(|error| fail(Some(bytes), error))?;
    if !detail.contains("database restored") {
        return Err(fail(
            Some(bytes),
            "bundled Cortana restore returned an unexpected result".into(),
        ));
    }
    audit("succeeded", Some(bytes), None);
    Ok(Some(DatabaseActionResult {
        action: "restore".into(),
        path: path.display().to_string(),
        bytes,
        detail,
    }))
}

/// `cortana --config <config> <command> <path> [extra]`; its bounded stdout
/// on success, its bounded stderr as the error otherwise.
async fn run(
    cli: &CortanaCli,
    config_path: &Path,
    command: &str,
    path: &Path,
    extra: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let mut args = vec![
        "--config".as_ref(),
        config_path.as_os_str(),
        command.as_ref(),
        path.as_os_str(),
    ];
    args.extend(extra.iter().map(OsStr::new));
    let output = cli.run(args, MAX_OUTPUT_BYTES, timeout).await?;
    if output.success {
        Ok(bounded_text(&output.stdout, MAX_DETAIL_BYTES))
    } else {
        Err(bounded_error(&output.stderr))
    }
}

/// The command time limit for a database of `bytes` (rounded up to whole GiB).
fn command_timeout(bytes: u64) -> Duration {
    let bytes = bytes.min(MAX_BACKUP_BYTES);
    let gibibytes = bytes.div_ceil(1024 * 1024 * 1024);
    BASE_COMMAND_TIMEOUT + Duration::from_secs(gibibytes * COMMAND_SECONDS_PER_GIB)
}

/// The size of the configured database, or the Desktop maximum when it
/// cannot be read, so an unknown size never shortens the time limit.
fn database_bytes(config_path: &Path) -> u64 {
    settings::load_without_secret_states_at(config_path)
        .ok()
        .and_then(|snapshot| {
            fs::metadata(Path::new(&snapshot.runtime.data_dir).join("cortana.sqlite3")).ok()
        })
        .map_or(MAX_BACKUP_BYTES, |metadata| metadata.len())
}

/// Remove the runtime's backup staging files for `destination`: regular
/// files named `<stem>.<uuid>.partial` in its directory.
fn remove_partial_snapshots(destination: &Path) {
    let (Some(parent), Some(stem)) = (
        destination.parent(),
        destination.file_stem().and_then(OsStr::to_str),
    ) else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let is_staging = name
            .strip_prefix(stem)
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|rest| rest.strip_suffix(".partial"))
            .is_some_and(is_uuid);
        if is_staging && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.char_indices().all(|(index, character)| match index {
            8 | 13 | 18 | 23 => character == '-',
            _ => character.is_ascii_hexdigit(),
        })
}

fn validate_export_path(path: &Path) -> Result<(), String> {
    validate_absolute_path(path)?;
    validate_extension(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| "backup destination has no parent directory".to_string())?;
    if !parent.is_dir() {
        return Err("backup destination parent directory does not exist".into());
    }
    reject_symlink_components(path)?;
    if path.exists() {
        return Err("backup destination already exists; choose a new snapshot path".into());
    }
    Ok(())
}

fn validate_snapshot_file(path: &Path, must_exist: bool) -> Result<u64, String> {
    validate_absolute_path(path)?;
    validate_extension(path)?;
    reject_symlink_components(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !must_exist => {
            return Err("backup command did not create a snapshot".into());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("selected backup snapshot does not exist".into());
        }
        Err(error) => return Err(format!("inspect backup snapshot: {error}")),
    };
    if metadata.file_type().is_symlink() {
        return Err("backup snapshot must not be a symlink".into());
    }
    if !metadata.is_file() {
        return Err("backup snapshot must be a regular file".into());
    }
    if metadata.len() == 0 {
        return Err("backup snapshot is empty".into());
    }
    if metadata.len() > MAX_BACKUP_BYTES {
        return Err(format!(
            "backup snapshot exceeds the {MAX_BACKUP_BYTES} byte Desktop limit"
        ));
    }
    Ok(metadata.len())
}

fn validate_absolute_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path.parent().is_none()
        || path.parent().is_none_or(|parent| parent.parent().is_none())
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err("backup paths require an absolute non-root path".into());
    }
    Ok(())
}

fn validate_extension(path: &Path) -> Result<(), String> {
    if path.extension().and_then(|value| value.to_str()) != Some("sqlite3") {
        return Err("backup paths must use a .sqlite3 file".into());
    }
    Ok(())
}

fn reject_symlink_components(path: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        // A Windows volume prefix is only a filesystem path once its root is appended.
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "refusing symlinked backup path component {}",
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(format!("inspect backup path: {error}")),
        }
    }
    Ok(())
}

fn ensure_services_stopped(report: &ServiceReport) -> Result<(), String> {
    if !report.supported {
        return Err("restore requires supported local service control".into());
    }
    let running = report
        .services
        .iter()
        .filter(|service| {
            matches!(
                service.name.as_str(),
                "embedding" | "server" | "sync" | "backup" | "vault"
            ) && service.is_running()
        })
        .map(|service| service.name.as_str())
        .collect::<Vec<_>>();
    if running.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "stop Cortana services before restore: {}",
            running.join(", ")
        ))
    }
}

fn bounded_error(bytes: &[u8]) -> String {
    let value = bounded_text(bytes, MAX_DETAIL_BYTES);
    if value.is_empty() {
        "Cortana database command failed".into()
    } else {
        value
    }
}

fn bounded_text(bytes: &[u8], max_bytes: usize) -> String {
    let end = bytes.len().min(max_bytes);
    String::from_utf8_lossy(&bytes[..end])
        .chars()
        .filter(|character| *character == '\n' || *character == '\t' || !character.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn audit(
    config_path: &Path,
    action: &str,
    path: &Path,
    outcome: &str,
    bytes: Option<u64>,
    detail: Option<&str>,
) {
    let event = serde_json::json!({
        "at_unix_seconds": unix_now(),
        "event": format!("desktop.database.{action}"),
        "action": action,
        "path": path.display().to_string(),
        "bytes": bytes,
        "outcome": outcome,
        "detail": detail.map(|value| bounded_text(value.as_bytes(), MAX_DETAIL_BYTES)),
        "secret_values_recorded": false,
    });
    let _ = settings::append_audit_event(config_path, &event);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(supported: bool, running: &[&str]) -> ServiceReport {
        ServiceReport {
            platform: "test".into(),
            supported,
            activity: None,
            services: ["embedding", "server", "sync", "backup", "vault"]
                .into_iter()
                .map(|name| services::ServiceStatus {
                    name: name.into(),
                    label: name.into(),
                    installed: true,
                    loaded: running.contains(&name),
                    state: running.contains(&name).then(|| "running".into()),
                    pid: None,
                    last_exit_status: None,
                })
                .collect(),
        }
    }

    #[test]
    fn command_timeout_scales_with_database_size() {
        assert_eq!(command_timeout(0), BASE_COMMAND_TIMEOUT);
        assert_eq!(
            command_timeout(1),
            BASE_COMMAND_TIMEOUT + Duration::from_secs(COMMAND_SECONDS_PER_GIB)
        );
        assert_eq!(
            command_timeout(u64::MAX),
            BASE_COMMAND_TIMEOUT + Duration::from_secs(8 * COMMAND_SECONDS_PER_GIB)
        );
        let temp = tempfile::tempdir().expect("temp directory");
        let data = temp.path().join("data");
        let config = temp.path().join("config.toml");
        fs::write(
            &config,
            format!("data_dir = {:?}\n", data.display().to_string()),
        )
        .expect("config");
        assert_eq!(
            database_bytes(&config),
            MAX_BACKUP_BYTES,
            "an unreadable database size never shortens the limit"
        );
        fs::create_dir_all(&data).expect("data directory");
        fs::write(data.join("cortana.sqlite3"), [0_u8; 512]).expect("database");
        assert_eq!(database_bytes(&config), 512);
    }

    #[test]
    fn failed_backup_removes_only_its_staging_files() {
        let temp = tempfile::tempdir().expect("temp directory");
        let destination = temp.path().join("snapshot.sqlite3");
        let staging = temp
            .path()
            .join("snapshot.0f8fad5b-d9cb-469f-a165-70867728950e.partial");
        let other = temp
            .path()
            .join("other.0f8fad5b-d9cb-469f-a165-70867728950e.partial");
        let unrelated = temp.path().join("snapshot.notes.partial");
        for path in [&staging, &other, &unrelated] {
            fs::write(path, b"partial").expect("fixture");
        }
        remove_partial_snapshots(&destination);
        assert!(!staging.exists());
        assert!(other.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn backup_paths_require_regular_sqlite3_paths_and_reject_symlinks() {
        let temp = tempfile::tempdir().expect("temp directory");
        // macOS exposes `/var` and `/tmp` as symlinks; validate the physical
        // temp root so this fixture exercises the selected path itself rather
        // than rejecting an OS-owned parent alias.
        let root = temp
            .path()
            .canonicalize()
            .expect("canonical temp directory");
        let destination = root.join("backup.sqlite3");
        assert!(validate_export_path(&destination).is_ok());
        assert!(validate_export_path(&root.join("backup.db")).is_err());
        assert!(validate_export_path(Path::new("relative.sqlite3")).is_err());

        let target = root.join("existing.sqlite3");
        fs::write(&target, b"snapshot").expect("snapshot");
        assert!(validate_export_path(&target).is_err());
        assert_eq!(
            validate_snapshot_file(&target, true).expect("valid snapshot"),
            8
        );

        #[cfg(unix)]
        {
            let link = root.join("link.sqlite3");
            std::os::unix::fs::symlink(&target, &link).expect("symlink");
            assert!(validate_snapshot_file(&link, true).is_err());
        }
    }

    #[test]
    fn restore_requires_supported_and_stopped_services() {
        assert!(ensure_services_stopped(&report(false, &[])).is_err());
        assert!(ensure_services_stopped(&report(true, &[])).is_ok());
        let error = ensure_services_stopped(&report(true, &["server"]))
            .expect_err("running core service must block restore");
        assert!(error.contains("server"));
        let error = ensure_services_stopped(&report(true, &["sync"]))
            .expect_err("running sync must block restore");
        assert!(error.contains("sync"));

        let mut loaded_not_running = report(true, &[]);
        let backup = loaded_not_running
            .services
            .iter_mut()
            .find(|service| service.name == "backup")
            .expect("backup service");
        backup.loaded = true;
        backup.state = Some("not running".into());
        assert!(ensure_services_stopped(&loaded_not_running).is_ok());
    }

    #[test]
    fn details_are_bounded_and_failures_readable() {
        assert!(
            bounded_text(&vec![b'x'; MAX_DETAIL_BYTES + 100], MAX_DETAIL_BYTES).len()
                <= MAX_DETAIL_BYTES
        );
        assert_eq!(bounded_error(b"bad\x1b\0  news"), "bad news");
        assert_eq!(bounded_error(b""), "Cortana database command failed");
    }

    #[tokio::test]
    async fn approval_comes_before_the_dialog_and_a_cancelled_dialog_does_nothing() {
        let directory = tempfile::tempdir_in(
            std::env::temp_dir()
                .canonicalize()
                .expect("canonical tempdir"),
        )
        .expect("tempdir");
        let config = directory.path().join("config.toml");
        let cli = CortanaCli::new(directory.path().join("missing-cortana"));
        let never = || async { panic!("the dialog must not open without approval") };
        assert_eq!(
            backup(&cli, &config, false, never())
                .await
                .expect_err("unapproved"),
            "database backup requires explicit approval"
        );
        assert_eq!(
            restore(&cli, &config, false, never())
                .await
                .expect_err("unapproved"),
            "database restore requires explicit approval"
        );
        let cancelled = || async { Ok(None) };
        assert!(
            backup(&cli, &config, true, cancelled())
                .await
                .expect("cancel")
                .is_none()
        );
        assert!(
            restore(&cli, &config, true, cancelled())
                .await
                .expect("cancel")
                .is_none()
        );
        let missing = directory.path().join("missing.sqlite3");
        let error = restore(&cli, &config, true, async {
            Ok(Some(missing.display().to_string()))
        })
        .await
        .expect_err("missing snapshot");
        assert_eq!(error, "selected backup snapshot does not exist");
        let events = settings::desktop_audit_events_at(&config, 10).expect("audit");
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["event"], "desktop.database.restore");
        assert_eq!(events[0]["outcome"], "failed");
    }
}
