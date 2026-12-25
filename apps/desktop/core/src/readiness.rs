//! System readiness: the bundled runtime's own readiness report plus the
//! local tools ingestion depends on, and the embedding-generation migration
//! the readiness view offers.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime},
};

use serde::Serialize;
use serde_json::Value;
use tokio::{process::Command, time::timeout};

use crate::{
    cli::{CliOutput, CortanaCli},
    installer::{InstallJobSnapshot, Installer},
    settings,
    tools::{self, find_executable, is_executable},
    unix_now,
};

// A cold Python start (first launch after boot, antivirus scanning a new
// virtualenv) can take several seconds; a short limit turns that into an
// unknown version.
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);
// The bundled CLI's comprehensive readiness gate allows 240 seconds for the
// observed large local corpus. Keep process/IPC margin for the CLI's maximum
// 300-second embedding probe so Desktop does not report a false timeout while
// the CLI is still fail-closed.
const READINESS_TIMEOUT: Duration = Duration::from_secs(330);
const EMBEDDING_MIGRATION_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_READINESS_DETAIL_BYTES: usize = 2_048;
const MAX_READINESS_BYTES: usize = 64 * 1024;
const MAX_EMBEDDING_FINGERPRINT_BYTES: usize = 512;

#[derive(Debug, Clone, Serialize)]
pub struct ToolStatus {
    pub id: &'static str,
    pub label: &'static str,
    pub required: bool,
    pub available: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub install_supported: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadinessSnapshot {
    pub scanned_at_unix_seconds: u64,
    pub platform: &'static str,
    pub tools_ready: bool,
    pub core: Option<Value>,
    pub core_error: Option<String>,
    pub tools: Vec<ToolStatus>,
}

/// Scan the runtime and every tool. `connector_workspace` is the connector
/// workspace this shell bundles, when it has a complete one; `owner_error` is
/// why the owner credential could not be set up at startup.
pub async fn scan(
    cli: &CortanaCli,
    config_path: &Path,
    connector_workspace: Option<&Path>,
    owner_error: Option<&str>,
) -> ReadinessSnapshot {
    // These probes are independent and each has its own bounded timeout. Run
    // them together so first-launch readiness is limited by the slowest local
    // tool instead of the sum of every probe.
    let (bundled_version, uv, connector, rust, embedding_runtime) = tokio::join!(
        runtime_version(cli),
        tool_status("uv", "uv", &["uv"], true, uv_install_supported()),
        connector_status(connector_workspace),
        tool_status("rust", "Rust toolchain", &["rustc"], false, false),
        embedding_runtime_status(config_path),
    );
    let cortana = bundled_runtime_status(bundled_version.as_ref());
    let connector = enforce_connector_version_match(connector, cortana.version.as_deref());
    let python = python_status(uv.available).await;
    let mut tools = vec![
        cortana.clone(),
        uv,
        python,
        connector,
        embedding_runtime,
        rust,
    ];
    tools.extend(owner_credential_status(config_path, owner_error).await);
    let (core, core_error) = if bundled_version.is_ok() {
        match runtime_readiness(cli, config_path).await {
            Ok(report) => (Some(report), None),
            Err(error) => (None, Some(error)),
        }
    } else {
        (
            None,
            Some(
                "The bundled Cortana runtime is unavailable; reinstall this Desktop release."
                    .into(),
            ),
        )
    };

    ReadinessSnapshot {
        scanned_at_unix_seconds: unix_now(),
        platform: std::env::consts::OS,
        tools_ready: tools
            .iter()
            .filter(|tool| tool.required)
            .all(|tool| tool.available),
        core,
        core_error,
        tools,
    }
}

/// Desktop's own credential for the runtime, listed only when it has a problem.
/// It is required only while Desktop cannot sign in at all: without a keyring
/// the runtime itself creates a file-backed owner token when it first starts.
async fn owner_credential_status(
    config_path: &Path,
    owner_error: Option<&str>,
) -> Option<ToolStatus> {
    let path = config_path.to_path_buf();
    let bearer =
        tokio::task::spawn_blocking(move || settings::desktop_bearer_at(&path, "status")).await;
    let sign_in_error = bearer.ok().and_then(Result::err);
    let detail = sign_in_error.as_deref().or(owner_error)?.to_string();
    Some(ToolStatus {
        id: "owner-credential",
        label: "Desktop sign-in",
        required: sign_in_error.is_some(),
        available: false,
        path: None,
        version: None,
        install_supported: false,
        detail,
    })
}

/// Start repairing the user-scoped connector environment from the connector
/// workspace bundled with this Desktop release, when it needs it. Both shells
/// call this once at startup. A missing or version-mismatched environment
/// needs attention, but only a previously configured environment is repaired
/// without asking, so normal updates do not require the user to rediscover or
/// approve this maintenance step. A true first run waits for explicit approval
/// from System readiness. Returns the started job, or `None` when nothing
/// needed repair.
pub async fn reconcile_connectors(
    cli: &CortanaCli,
    config_path: &Path,
    connector_workspace: Option<&Path>,
    installer: &Installer,
) -> Result<Option<InstallJobSnapshot>, String> {
    if !settings::connector_command_configured_at(config_path)
        || !connector_needs_reconcile(cli, connector_workspace).await
    {
        return Ok(None);
    }
    installer
        .start(config_path, connector_workspace, "connectors", true)
        .await
        .map(Some)
}

async fn connector_needs_reconcile(cli: &CortanaCli, connector_workspace: Option<&Path>) -> bool {
    // Both probes spawn a process (the connector's Python entry point is the
    // slow one); run them together so the startup check costs the slower one.
    let (connector, bundled_version) =
        tokio::join!(connector_status(connector_workspace), runtime_version(cli));
    let cortana = bundled_runtime_status(bundled_version.as_ref());
    should_reconcile_connector(&connector, cortana.version.as_deref())
}

fn should_reconcile_connector(connector: &ToolStatus, bundled_version: Option<&str>) -> bool {
    // A missing connector is a clean-install state. Leave installation behind
    // the explicit Readiness action instead of downloading or writing a
    // per-user environment during first launch. Existing environments may be
    // repaired automatically after an app update when their version drifts.
    //
    // An unreadable version (a probe that timed out on a cold start, say) is
    // not evidence of drift, so it never triggers a reinstall on its own.
    connector.install_supported
        && connector.available
        && connector
            .version
            .as_deref()
            .and_then(release_version)
            .is_some()
        && !enforce_connector_version_match(connector.clone(), bundled_version).available
}

fn bundled_runtime_status(result: Result<&CliOutput, &String>) -> ToolStatus {
    match result {
        Ok(version) => ToolStatus {
            id: "cortana",
            label: "Cortana runtime",
            required: true,
            available: true,
            path: Some("bundled sidecar".into()),
            version: Some(bounded_output(&version.stdout)),
            install_supported: false,
            detail: "Cryptographically bound to this desktop release.".into(),
        },
        Err(_) => ToolStatus {
            id: "cortana",
            label: "Cortana runtime",
            required: true,
            available: false,
            path: None,
            version: None,
            install_supported: false,
            detail: "Bundled Cortana runtime unavailable; reinstall this Desktop release.".into(),
        },
    }
}

async fn runtime_version(cli: &CortanaCli) -> Result<CliOutput, String> {
    let stamp = executable_stamp(cli.executable());
    if let Some(stamp) = stamp
        && let Some(cached) = cached_version(&RUNTIME_VERSIONS, cli.executable(), stamp)
    {
        return Ok(cached);
    }
    let output = cli
        .run(["--version"], MAX_READINESS_DETAIL_BYTES, VERSION_TIMEOUT)
        .await
        .and_then(|output| {
            output
                .success
                .then_some(output)
                .ok_or_else(|| "the bundled Cortana runtime did not report its version".into())
        })?;
    if let Some(stamp) = stamp {
        remember_version(&RUNTIME_VERSIONS, cli.executable(), stamp, output.clone());
    }
    Ok(output)
}

/// A binary's identity for the version caches: its size and mtime. A
/// replaced or upgraded executable gets a new stamp and is probed again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ExecutableStamp {
    modified: SystemTime,
    len: u64,
}

type VersionCache<T> = OnceLock<Mutex<HashMap<PathBuf, (ExecutableStamp, T)>>>;

/// Successful `--version` probes, per executable path. Readiness scans and the
/// startup reconcile run these on every launch and every refresh; the answer
/// only changes when the binary does. Failures are not cached, so a probe that
/// timed out on a cold start is retried.
static RUNTIME_VERSIONS: VersionCache<CliOutput> = OnceLock::new();
static COMMAND_VERSIONS: VersionCache<String> = OnceLock::new();

fn executable_stamp(path: &Path) -> Option<ExecutableStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(ExecutableStamp {
        modified: metadata.modified().ok()?,
        len: metadata.len(),
    })
}

fn cached_version<T: Clone>(
    cache: &VersionCache<T>,
    path: &Path,
    stamp: ExecutableStamp,
) -> Option<T> {
    let cache = cache.get_or_init(Mutex::default);
    let cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .get(path)
        .filter(|(cached, _)| *cached == stamp)
        .map(|(_, value)| value.clone())
}

fn remember_version<T>(cache: &VersionCache<T>, path: &Path, stamp: ExecutableStamp, value: T) {
    cache
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(path.to_path_buf(), (stamp, value));
}

async fn runtime_readiness(cli: &CortanaCli, config_path: &Path) -> Result<Value, String> {
    let output = cli
        .run(
            [
                "--config".as_ref(),
                config_path.as_os_str(),
                "readiness".as_ref(),
            ],
            MAX_READINESS_BYTES + 1,
            READINESS_TIMEOUT,
        )
        .await?;
    parse_readiness_output(&output.stdout, &output.stderr)
}

/// Re-embed the corpus away from the embedding generation `from`, after the
/// user approved it.
pub async fn migrate_embedding_generation(
    cli: &CortanaCli,
    config_path: &Path,
    from: &str,
    approved: bool,
) -> Result<String, String> {
    if !approved {
        return Err("embedding generation migration requires explicit approval".into());
    }
    validate_embedding_fingerprint(from)?;
    let output = cli
        .run(
            [
                "--config".as_ref(),
                config_path.as_os_str(),
                "migrate-embedding".as_ref(),
                "--from".as_ref(),
                from.as_ref(),
                "--force".as_ref(),
            ],
            MAX_READINESS_DETAIL_BYTES,
            EMBEDDING_MIGRATION_TIMEOUT,
        )
        .await?;
    if !output.success {
        let detail = bounded_output(if output.stderr.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        });
        return Err(if detail.is_empty() {
            "embedding generation migration failed".into()
        } else {
            detail
        });
    }
    Ok(bounded_output(&output.stdout))
}

fn validate_embedding_fingerprint(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_EMBEDDING_FINGERPRINT_BYTES {
        return Err(format!(
            "embedding fingerprint must contain 1 to {MAX_EMBEDDING_FINGERPRINT_BYTES} bytes"
        ));
    }
    if value.chars().any(char::is_control) {
        return Err("embedding fingerprint must not contain control characters".into());
    }
    Ok(())
}

async fn tool_status(
    id: &'static str,
    label: &'static str,
    candidates: &[&str],
    required: bool,
    install_supported: bool,
) -> ToolStatus {
    let path = candidates
        .iter()
        .find_map(|candidate| find_executable(candidate));
    let version = match path.as_deref() {
        Some(path) => command_version(path).await,
        None => None,
    };
    ToolStatus {
        id,
        label,
        required,
        available: path.is_some(),
        path: path.as_ref().map(|path| path.display().to_string()),
        version,
        install_supported,
        detail: if let Some(path) = &path {
            format!("Found {}", path.display())
        } else if required {
            "Required for the local ingestion runtime.".into()
        } else {
            "Optional; only needed to build Cortana from source.".into()
        },
    }
}

async fn connector_status(connector_workspace: Option<&Path>) -> ToolStatus {
    let path = connector_candidates()
        .into_iter()
        .find(|candidate| is_executable(candidate));
    let version = match path.as_deref() {
        Some(path) => command_version(path).await,
        None => None,
    };
    let resource_available = connector_workspace.is_some();
    let uv_available = find_executable("uv").is_some();
    let install_supported = resource_available && uv_available;
    ToolStatus {
        id: "connectors",
        label: "Connector environment",
        required: true,
        available: path.is_some(),
        path: path.as_ref().map(|path| path.display().to_string()),
        version,
        install_supported,
        detail: path.as_ref().map_or_else(
            || {
                if !resource_available {
                    "This Desktop build is missing its bundled connector workspace.".into()
                } else if uv_available {
                    "Install from System readiness to enable connectors; previously installed environments are repaired automatically after Desktop updates.".into()
                } else {
                    "Install uv before installing the bundled ingestion workspace.".into()
                }
            },
            |path| {
                format!(
                    "Found {}; reconciled automatically after Desktop updates",
                    path.display()
                )
            },
        ),
    }
}

/// The connector virtualenv is installed outside the application bundle and
/// can therefore survive a Desktop upgrade. Treat a version mismatch as an
/// unavailable required tool so the UI offers a reinstall before any source
/// job reaches a stale CLI/parser.
fn enforce_connector_version_match(
    mut connector: ToolStatus,
    bundled_version: Option<&str>,
) -> ToolStatus {
    if !connector.available {
        return connector;
    }
    let Some(bundled_version) = bundled_version.and_then(release_version) else {
        return connector;
    };
    let Some(connector_version) = connector.version.as_deref().and_then(release_version) else {
        connector.available = false;
        connector.detail = "Connector version could not be read; refresh System readiness, or reinstall the connector environment if this persists.".into();
        return connector;
    };
    if connector_version != bundled_version {
        connector.available = false;
        connector.detail = format!(
            "Connector version {connector_version} does not match bundled Cortana {bundled_version}; reconciling automatically."
        );
    }
    connector
}

fn release_version(value: &str) -> Option<&str> {
    value.split_whitespace().find(|candidate| {
        let mut parts = candidate.split('.');
        let valid = (0..3).all(|_| {
            parts.next().is_some_and(|part| {
                !part.is_empty() && part.chars().all(|character| character.is_ascii_digit())
            })
        });
        valid && parts.next().is_none()
    })
}

async fn embedding_runtime_status(config_path: &Path) -> ToolStatus {
    let settings = settings::load_without_secret_states_at(config_path).ok();
    let managed = settings::embedding_runtime_managed_at(config_path);
    let required = !managed
        && settings
            .as_ref()
            .is_none_or(|snapshot| snapshot.embedding.provider == "local");
    let configured_program = settings
        .as_ref()
        .and_then(|snapshot| snapshot.embedding_service_program.as_deref());
    let path = embedding_runtime_path(configured_program);
    let install_supported =
        required && cfg!(target_os = "macos") && find_executable("brew").is_some();
    let detail = match (required, path.as_ref(), configured_program) {
        (false, Some(path), _) => format!("Found optional local runtime at {}", path.display()),
        (false, None, _) if managed => {
            "Not required: Cortana runs the activated local model itself.".into()
        }
        (false, None, _) => "Not required for the configured cloud embedding provider.".into(),
        (true, Some(path), _) => format!("Found {}", path.display()),
        (true, None, Some(program)) if install_supported => format!(
            "Configured embedding service `{program}` was not found; approve installation of the Homebrew runtime."
        ),
        (true, None, Some(program)) => format!(
            "Configured embedding service `{program}` was not found. Install text-embeddings-inference with your platform package manager."
        ),
        (true, None, None) if install_supported => {
            "Install the text-embeddings-inference runtime with Homebrew.".into()
        }
        (true, None, None) => {
            "The local text-embeddings-router runtime is required for local embeddings.".into()
        }
    };
    let version = match path.as_deref() {
        Some(path) => command_version(path).await,
        None => None,
    };
    ToolStatus {
        id: "embedding-runtime",
        label: "Local embedding runtime",
        required,
        available: path.is_some(),
        path: path.map(|path| path.display().to_string()),
        version,
        install_supported,
        detail,
    }
}

fn embedding_runtime_path(configured_program: Option<&str>) -> Option<PathBuf> {
    configured_program
        .and_then(|program| {
            let candidate = Path::new(program);
            if candidate.is_absolute() {
                Some(candidate.to_path_buf())
            } else {
                find_executable(program)
            }
        })
        .filter(|candidate| is_executable(candidate))
        .or_else(|| {
            configured_program
                .is_none()
                .then(|| find_executable("text-embeddings-router"))
                .flatten()
        })
}

fn connector_candidates() -> Vec<PathBuf> {
    tools::connector_venv_dirs()
        .iter()
        .map(|venv| tools::connector_executable(venv))
        .collect()
}

fn parse_readiness_output(stdout: &[u8], stderr: &[u8]) -> Result<Value, String> {
    if stdout.len() > MAX_READINESS_BYTES {
        return Err("Cortana readiness response exceeded 64 KiB".into());
    }
    let body = String::from_utf8_lossy(stdout);
    serde_json::from_str(&body).map_err(|error| {
        let detail = bounded_output(stderr);
        format!("Cortana readiness returned invalid JSON: {error}; {detail}")
    })
}

async fn python_status(install_supported: bool) -> ToolStatus {
    let candidates = ["python3.13", "python3.12", "python3.11", "python3"];
    // Probe every installed candidate at once (a cold interpreter can take
    // seconds), then pick the first supported one in preference order.
    let mut probes = tokio::task::JoinSet::new();
    for (rank, candidate) in candidates.into_iter().enumerate() {
        if let Some(path) = find_executable(candidate) {
            probes.spawn(async move {
                let version = command_version(&path).await;
                (rank, path, version)
            });
        }
    }
    let mut found = probes.join_all().await;
    found.sort_by_key(|(rank, _, _)| *rank);
    for (_, path, version) in found {
        if version.as_deref().is_some_and(python_version_supported) {
            return ToolStatus {
                id: "python",
                label: "Python 3.11+",
                required: true,
                available: true,
                path: Some(path.display().to_string()),
                version,
                install_supported,
                detail: format!("Found {}", path.display()),
            };
        }
    }
    if let Some(path) = uv_managed_python().await {
        let version = command_version(&path).await;
        if version.as_deref().is_some_and(python_version_supported) {
            return ToolStatus {
                id: "python",
                label: "Python 3.11+",
                required: true,
                available: true,
                path: Some(path.display().to_string()),
                version,
                install_supported,
                detail: format!("Found uv-managed interpreter at {}", path.display()),
            };
        }
    }
    ToolStatus {
        id: "python",
        label: "Python 3.11+",
        required: true,
        available: false,
        path: None,
        version: None,
        install_supported,
        detail: "Python 3.11 or newer is required for the ingestion runtime.".into(),
    }
}

async fn uv_managed_python() -> Option<PathBuf> {
    let uv = find_executable("uv")?;
    let output = timeout(
        VERSION_TIMEOUT,
        no_window(Command::new(uv).args(["python", "find", "3.11"]))
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if output.stdout.len() > MAX_READINESS_DETAIL_BYTES {
        return None;
    }
    let path = parse_uv_python_path(&output.stdout)?;
    is_executable(&path).then_some(path)
}

fn parse_uv_python_path(bytes: &[u8]) -> Option<PathBuf> {
    let output = String::from_utf8_lossy(bytes);
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let path = PathBuf::from(line);
    path.is_absolute().then_some(path)
}

fn python_version_supported(value: &str) -> bool {
    let Some(version) = value.split_whitespace().find(|part| {
        part.chars()
            .next()
            .is_some_and(|first| first.is_ascii_digit())
    }) else {
        return false;
    };
    let mut segments = version.split('.');
    matches!(
        (
            segments.next().and_then(|part| part.parse::<u32>().ok()),
            segments.next().and_then(|part| part.parse::<u32>().ok()),
        ),
        (Some(major), Some(minor)) if major > 3 || (major == 3 && minor >= 11)
    )
}

async fn command_version(path: &Path) -> Option<String> {
    let stamp = executable_stamp(path);
    if let Some(stamp) = stamp
        && let Some(cached) = cached_version(&COMMAND_VERSIONS, path, stamp)
    {
        return Some(cached);
    }
    let output = timeout(
        VERSION_TIMEOUT,
        no_window(Command::new(path).arg("--version"))
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let value = if output.stdout.is_empty() {
        bounded_output(&output.stderr)
    } else {
        bounded_output(&output.stdout)
    };
    if value.is_empty() {
        return None;
    }
    if let Some(stamp) = stamp {
        remember_version(&COMMAND_VERSIONS, path, stamp, value.clone());
    }
    Some(value)
}

/// Never flash a console window from a GUI app.
fn no_window(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn bounded_output(bytes: &[u8]) -> String {
    let end = bytes.len().min(MAX_READINESS_DETAIL_BYTES);
    String::from_utf8_lossy(&bytes[..end])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn uv_install_supported() -> bool {
    match std::env::consts::OS {
        "macos" => find_executable("brew").is_some(),
        "windows" => find_executable("winget").is_some(),
        "linux" => find_executable("curl").is_some() && find_executable("sh").is_some(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::test_support;

    #[test]
    fn bounded_output_removes_multiline_log_injection_and_limits_size() {
        let output = bounded_output(format!("one\n two\r\n{}", "x".repeat(4_000)).as_bytes());
        assert!(output.starts_with("one two "));
        assert!(output.len() <= MAX_READINESS_DETAIL_BYTES);
        assert!(!output.contains('\n'));
    }

    #[test]
    fn missing_bundled_runtime_fails_closed_without_path_fallback() {
        let error = "sidecar unavailable".to_string();
        let status = bundled_runtime_status(Err(&error));
        assert!(status.required);
        assert!(!status.available);
        assert!(status.path.is_none());
        assert!(!status.install_supported);
        assert!(status.detail.contains("reinstall"));
    }

    #[test]
    fn configured_embedding_runtime_does_not_fall_back_to_a_different_binary() {
        assert!(embedding_runtime_path(Some("cortana-tool-that-does-not-exist")).is_none());
    }

    #[tokio::test]
    async fn an_activated_local_model_does_not_need_a_separate_embedding_runtime() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config = temp.path().join("config.toml");
        std::fs::write(
            &config,
            "[embedding.service.managed.selection]\nruntime = \"mlx\"\n",
        )
        .expect("config");
        let status = embedding_runtime_status(&config).await;
        assert!(!status.required, "{status:?}");
        assert!(!status.install_supported, "{status:?}");
        std::fs::write(&config, "[embedding]\nmodel = \"local\"\n").expect("config");
        assert!(embedding_runtime_status(&config).await.required);
    }

    #[tokio::test]
    async fn a_failed_owner_credential_is_reported_with_its_reason() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config = temp.path().join("config.toml");
        assert!(owner_credential_status(&config, None).await.is_none());
        // Not set up yet: the runtime creates its own token when it starts.
        let status = owner_credential_status(&config, Some("no keyring"))
            .await
            .expect("problem");
        assert_eq!(status.detail, "no keyring");
        assert!(!status.required && !status.available);
        // Configured for a credential that cannot be read: nothing works.
        std::fs::write(
            &config,
            "[[auth.tokens]]\nprincipal = \"reader\"\ntoken_env = \"CORTANA_TEST_UNSET_TOKEN\"\nscopes = [\"status\"]\n",
        )
        .expect("config");
        let status = owner_credential_status(&config, None)
            .await
            .expect("problem");
        assert!(status.required, "{status:?}");
    }

    #[test]
    fn connector_version_must_match_the_bundled_runtime() {
        let current_version = "1.2.3";
        let connector = ToolStatus {
            id: "connectors",
            label: "Connector environment",
            required: true,
            available: true,
            path: Some("/tmp/cortana-connectors".into()),
            version: Some("0.0.0".into()),
            install_supported: true,
            detail: "Found connector".into(),
        };
        let status =
            enforce_connector_version_match(connector, Some(&format!("cortana {current_version}")));
        assert!(!status.available);
        assert!(status.detail.contains("does not match"));

        let connector = ToolStatus {
            id: "connectors",
            label: "Connector environment",
            required: true,
            available: true,
            path: Some("/tmp/cortana-connectors".into()),
            version: Some(current_version.into()),
            install_supported: true,
            detail: "Found connector".into(),
        };
        assert!(enforce_connector_version_match(
            connector,
            Some(&format!("cortana {current_version}")),
        )
        .available);
    }

    #[test]
    fn missing_connector_never_triggers_automatic_reconciliation() {
        let connector = ToolStatus {
            id: "connectors",
            label: "Connector environment",
            required: true,
            available: false,
            path: None,
            version: None,
            install_supported: true,
            detail: "Install the bundled connector environment after approval.".into(),
        };

        assert!(!should_reconcile_connector(&connector, Some("0.56.3")));

        let installed_connector = ToolStatus {
            available: true,
            path: Some("/tmp/cortana-connectors".into()),
            version: Some("0.55.0".into()),
            ..connector
        };
        assert!(should_reconcile_connector(
            &installed_connector,
            Some("0.56.3")
        ));
    }

    #[test]
    fn an_unreadable_connector_version_is_flagged_but_never_reinstalled() {
        let connector = ToolStatus {
            id: "connectors",
            label: "Connector environment",
            required: true,
            available: true,
            path: Some("/tmp/cortana-connectors".into()),
            version: None,
            install_supported: true,
            detail: "Found connector".into(),
        };
        assert!(!should_reconcile_connector(
            &connector,
            Some("cortana 0.56.3")
        ));
        let status = enforce_connector_version_match(connector, Some("cortana 0.56.3"));
        assert!(!status.available);
        assert!(status.detail.contains("could not be read"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_versions_are_cached_until_the_binary_changes() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("temp directory");
        let counter = temp.path().join("count");
        let tool = temp.path().join("tool");
        let write_tool = |version: &str| {
            std::fs::write(
                &tool,
                format!(
                    "#!/bin/sh\necho x >> \"{}\"\necho tool {version}\n",
                    counter.display()
                ),
            )
            .expect("tool");
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        };
        write_tool("1.0.0");
        let runs = || {
            std::fs::read_to_string(&counter)
                .map(|body| body.lines().count())
                .unwrap_or(0)
        };
        assert_eq!(command_version(&tool).await.as_deref(), Some("tool 1.0.0"));
        assert_eq!(command_version(&tool).await.as_deref(), Some("tool 1.0.0"));
        assert_eq!(runs(), 1, "an unchanged binary is probed once");
        write_tool("10.0.0");
        assert_eq!(command_version(&tool).await.as_deref(), Some("tool 10.0.0"));
        assert_eq!(runs(), 2, "a replaced binary is probed again");
    }

    #[test]
    fn release_version_parser_ignores_command_labels() {
        assert_eq!(release_version("cortana 1.2.3"), Some("1.2.3"));
        assert_eq!(release_version("1.2.3"), Some("1.2.3"));
        assert_eq!(release_version("unknown"), None);
        assert_eq!(release_version("0.29"), None);
    }

    #[test]
    fn python_version_gate_rejects_old_or_malformed_versions() {
        assert!(python_version_supported("Python 3.11.9"));
        assert!(python_version_supported("Python 3.13.1"));
        assert!(!python_version_supported("Python 3.10.14"));
        assert!(!python_version_supported("unknown"));
    }

    #[test]
    fn uv_python_path_parser_accepts_only_an_absolute_path_line() {
        let interpreter = if cfg!(windows) {
            r"C:\Users\example\AppData\Local\uv\python\cpython-3.11\python.exe"
        } else {
            "/Users/example/.local/share/uv/python/cpython-3.11/bin/python3.11"
        };
        assert_eq!(
            parse_uv_python_path(format!("{interpreter}\n").as_bytes()),
            Some(PathBuf::from(interpreter))
        );
        assert!(parse_uv_python_path(b"python3.11\n").is_none());
        assert!(parse_uv_python_path(b"\n\n").is_none());
    }

    #[test]
    fn readiness_json_is_not_silently_truncated() {
        assert!(parse_readiness_output(br#"{"ready":true}"#, b"").is_ok());
        assert!(parse_readiness_output(&vec![b'x'; MAX_READINESS_BYTES + 1], b"").is_err());
    }

    #[test]
    fn embedding_fingerprint_validation_is_exact_and_bounded() {
        assert!(
            validate_embedding_fingerprint("openai:http://127.0.0.1:6999/v1:model:256").is_ok()
        );
        assert!(validate_embedding_fingerprint("").is_err());
        assert!(validate_embedding_fingerprint("legacy\nmodel").is_err());
        assert!(
            validate_embedding_fingerprint(&"x".repeat(MAX_EMBEDDING_FINGERPRINT_BYTES + 1))
                .is_err()
        );
    }

    #[tokio::test]
    async fn migration_checks_approval_and_the_fingerprint_before_running() {
        let cli = CortanaCli::new("/nonexistent/cortana");
        let config = Path::new("/nonexistent/config.toml");
        assert_eq!(
            migrate_embedding_generation(&cli, config, "local:model", false).await,
            Err("embedding generation migration requires explicit approval".into())
        );
        assert!(
            migrate_embedding_generation(&cli, config, "legacy\nmodel", true)
                .await
                .expect_err("control characters")
                .contains("control characters")
        );
    }

    #[tokio::test]
    async fn the_bundled_runtime_reports_its_version() {
        let Some(cli) = test_support::bundled_cli() else {
            return test_support::skip("the_bundled_runtime_reports_its_version");
        };
        let version = runtime_version(&cli).await;
        let status = bundled_runtime_status(version.as_ref());
        assert!(status.available, "{version:?}");
        assert!(
            status
                .version
                .as_deref()
                .and_then(release_version)
                .is_some(),
            "{status:?}"
        );
        let missing = runtime_version(&CortanaCli::new("/nonexistent/cortana")).await;
        assert!(!bundled_runtime_status(missing.as_ref()).available);
    }
}
