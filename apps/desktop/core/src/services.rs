//! Cortana's per-user OS services (launchd, systemd or Task Scheduler jobs),
//! managed through the bundled runtime's `service` command.
//!
//! Every action records a `service.activity` audit event when it starts and
//! when it ends, and each report carries the latest one, so the renderer can
//! restore what happened after a reload. One action runs at a time.

use std::{collections::BTreeSet, path::Path, time::Duration, time::Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{cli::CortanaCli, schedule, settings, unix_now};

// A service restart can reopen the local index and cold-start the embedding
// model before the OS reports the command complete. The configured embedding
// startup ceiling is five minutes, so a valid cold start is not reported as a
// failure before then.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_DETAIL_BYTES: usize = 4096;
const SERVICE_NAMES: [&str; 5] = ["embedding", "server", "sync", "backup", "vault"];
const CORE_SERVICE_NAMES: [&str; 2] = ["embedding", "server"];
const ACTIONS: [&str; 3] = ["start", "stop", "restart"];
const ACTIVITY_ACTIONS: [&str; 4] = ["install", "start", "stop", "restart"];
const ACTIVITY_STATUSES: [&str; 4] = ["running", "succeeded", "failed", "cancelled"];
const CORE_TARGET: &str = "core services";
const SYNC_TARGET: &str = "recurring sync";

static ACTION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceReport {
    pub platform: String,
    pub supported: bool,
    pub services: Vec<ServiceStatus>,
    #[serde(default)]
    pub activity: Option<ServiceActivity>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceActivity {
    pub target: String,
    pub action: String,
    pub status: String,
    pub started_at_unix_seconds: u64,
    pub elapsed_ms: Option<u64>,
    pub detail: Option<String>,
    pub last_output: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceStatus {
    pub name: String,
    pub label: String,
    pub installed: bool,
    pub loaded: bool,
    pub state: Option<String>,
    pub pid: Option<u32>,
    pub last_exit_status: Option<i32>,
}

impl ServiceStatus {
    /// Running, or loaded by an OS that does not report a state.
    pub fn is_running(&self) -> bool {
        self.state.as_deref() == Some("running") || (self.loaded && self.state.is_none())
    }
}

/// The installed services and the latest recorded activity.
pub async fn status(cli: &CortanaCli, config_path: &Path) -> Result<ServiceReport, String> {
    Ok(with_latest_activity(report(cli).await?, config_path))
}

/// Install the services with the Desktop-owned schedule: the query-only core
/// set (`recurring_sync: false`), or that set plus the recurring sync job,
/// which the runtime installs only after it re-checks validation coverage for
/// every enabled source. The local embedding service is installed only for
/// the local embedding provider.
pub async fn install(
    cli: &CortanaCli,
    config_path: &Path,
    approved: bool,
    recurring_sync: bool,
) -> Result<ServiceReport, String> {
    if !approved {
        return Err(if recurring_sync {
            "recurring sync installation requires explicit approval".into()
        } else {
            "service installation requires explicit approval".into()
        });
    }
    let _guard = lock()?;
    let target = if recurring_sync {
        SYNC_TARGET
    } else {
        CORE_TARGET
    };
    let activity = Activity::begin(config_path, target, "install");
    let schedule = schedule::load(config_path).map_err(|error| activity.fail(error))?;
    let provider = settings::load_without_secret_states_at(config_path)
        .map_err(|error| activity.fail(error))?
        .embedding
        .provider;
    let args = install_args(&schedule, &provider, recurring_sync);
    let result = run(cli, &args).await;
    audit_install(config_path, &schedule, recurring_sync, result.is_ok());
    let stdout = result.map_err(|error| activity.fail(error))?;
    let report = report(cli).await.map_err(|error| activity.fail(error))?;
    activity.succeed(bounded_output(&stdout).as_deref());
    Ok(with_latest_activity(report, config_path))
}

/// Start, stop or restart one service.
pub async fn action(
    cli: &CortanaCli,
    config_path: &Path,
    service: &str,
    action: &str,
    approved: bool,
) -> Result<ServiceReport, String> {
    if !approved {
        return Err("service action requires explicit approval".into());
    }
    if !SERVICE_NAMES.contains(&service) {
        return Err("unsupported Cortana service".into());
    }
    if !ACTIONS.contains(&action) {
        return Err("unsupported Cortana service action".into());
    }
    let _guard = lock()?;
    let activity = Activity::begin(config_path, service, action);
    let stdout = run(cli, &["service", action, service])
        .await
        .map_err(|error| activity.fail(error))?;
    let report = report(cli).await.map_err(|error| activity.fail(error))?;
    activity.succeed(bounded_output(&stdout).as_deref());
    Ok(with_latest_activity(report, config_path))
}

/// Start, stop or restart the core services in dependency order (stop runs
/// in reverse).
pub async fn action_all(
    cli: &CortanaCli,
    config_path: &Path,
    action: &str,
    approved: bool,
) -> Result<ServiceReport, String> {
    if !approved {
        return Err("whole-app service action requires explicit approval".into());
    }
    if !ACTIONS.contains(&action) {
        return Err("unsupported whole-app service action".into());
    }
    let _guard = lock()?;
    let activity = Activity::begin(config_path, CORE_TARGET, action);
    // A cloud embedding provider deliberately omits the local embedding
    // service. Do not send a whole-app action to that absent task: doing so
    // would make an otherwise healthy server report a failed aggregate action.
    let local_embedding = settings::load_without_secret_states_at(config_path)
        .map_err(|error| activity.fail(error))?
        .embedding
        .provider
        == "local";
    let mut services = core_service_names(local_embedding);
    if action == "stop" {
        services.reverse();
    }
    for service in services {
        run(cli, &["service", action, service])
            .await
            .map_err(|error| activity.fail_as(service, format!("{service}: {error}")))?;
    }
    let report = report(cli).await.map_err(|error| activity.fail(error))?;
    activity.succeed(None);
    Ok(with_latest_activity(report, config_path))
}

fn lock() -> Result<tokio::sync::MutexGuard<'static, ()>, String> {
    ACTION_LOCK
        .try_lock()
        .map_err(|_| "a Cortana service action is already running; wait for it to finish".into())
}

fn core_service_names(use_local_embedding: bool) -> Vec<&'static str> {
    if use_local_embedding {
        CORE_SERVICE_NAMES.to_vec()
    } else {
        vec!["server"]
    }
}

/// Arguments for the runtime's `service install`, always carrying the
/// Desktop-owned intervals.
fn install_args(
    schedule: &schedule::ScheduleSettings,
    embedding_provider: &str,
    recurring_sync: bool,
) -> Vec<String> {
    let mut args = vec!["service".into(), "install".into(), "--no-web".into()];
    if recurring_sync {
        args.push("--enable-sync-service".into());
        args.push("--sync-seconds".into());
        args.push(schedule.sync_interval_seconds.to_string());
    }
    args.push("--backup-seconds".into());
    args.push(schedule.backup_interval_seconds.to_string());
    if embedding_provider != "local" {
        args.push("--no-embedding-service".into());
    }
    args
}

/// Run a `service` command; its stdout on success, its bounded stderr as the
/// error otherwise.
async fn run(cli: &CortanaCli, args: &[impl AsRef<str>]) -> Result<Vec<u8>, String> {
    let output = cli
        .run(
            args.iter().map(AsRef::as_ref),
            MAX_OUTPUT_BYTES,
            COMMAND_TIMEOUT,
        )
        .await?;
    if output.success {
        Ok(output.stdout)
    } else {
        Err(bounded_error(&output.stderr))
    }
}

async fn report(cli: &CortanaCli) -> Result<ServiceReport, String> {
    parse_report(&run(cli, &["service", "status", "--json"]).await?)
}

fn parse_report(stdout: &[u8]) -> Result<ServiceReport, String> {
    if stdout.len() >= MAX_OUTPUT_BYTES {
        return Err("Cortana service report exceeded 64 KiB".into());
    }
    let report: ServiceReport =
        serde_json::from_slice(stdout).map_err(|_| "Cortana service report was invalid")?;
    let names = report
        .services
        .iter()
        .map(|item| item.name.as_str())
        .collect::<BTreeSet<_>>();
    if report.services.len() != SERVICE_NAMES.len()
        || names.len() != SERVICE_NAMES.len()
        || names.iter().any(|name| !SERVICE_NAMES.contains(name))
    {
        return Err("Cortana service report contained unsupported services".into());
    }
    Ok(report)
}

fn bounded_error(bytes: &[u8]) -> String {
    sanitize_activity_text(
        &String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_DETAIL_BYTES)]),
        MAX_DETAIL_BYTES,
    )
}

fn bounded_output(bytes: &[u8]) -> Option<String> {
    (!bytes.is_empty()).then(|| {
        sanitize_activity_text(
            &String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_OUTPUT_BYTES)]),
            MAX_OUTPUT_BYTES,
        )
    })
}

/// Drop control characters, collapse whitespace, redact `token=`-style
/// values and keep at most `max_bytes`.
fn sanitize_activity_text(value: &str, max_bytes: usize) -> String {
    let value = value
        .chars()
        .filter(|character| *character == '\n' || *character == '\t' || !character.is_control())
        .collect::<String>()
        .split_whitespace()
        .map(|part| {
            let lower = part.to_ascii_lowercase();
            if ["token=", "password=", "secret=", "api_key="]
                .iter()
                .any(|prefix| lower.starts_with(prefix))
            {
                part.split('=').next().unwrap_or("value").to_string() + "=<redacted>"
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut bounded = String::new();
    for character in value.chars() {
        if bounded.len() + character.len_utf8() > max_bytes {
            break;
        }
        bounded.push(character);
    }
    if bounded.is_empty() {
        "Cortana service command failed".into()
    } else {
        bounded
    }
}

/// One recorded service action.
struct Activity<'a> {
    config_path: &'a Path,
    target: &'a str,
    action: &'a str,
    started_at: u64,
    started: Instant,
}

impl<'a> Activity<'a> {
    fn begin(config_path: &'a Path, target: &'a str, action: &'a str) -> Self {
        let activity = Self {
            config_path,
            target,
            action,
            started_at: unix_now(),
            started: Instant::now(),
        };
        activity.record(target, "running", None, None);
        activity
    }

    /// Record the failure and hand the error back.
    fn fail(&self, error: String) -> String {
        self.fail_as(self.target, error)
    }

    /// Record the failure against one service of a whole-app action.
    fn fail_as(&self, target: &str, error: String) -> String {
        self.record(target, "failed", Some(&error), Some(&error));
        error
    }

    fn succeed(&self, last_output: Option<&str>) {
        self.record(self.target, "succeeded", None, last_output);
    }

    fn record(&self, target: &str, status: &str, detail: Option<&str>, last_output: Option<&str>) {
        let elapsed_ms = (status != "running").then(|| self.started.elapsed().as_millis() as u64);
        let event = json!({
            "at_unix_seconds": unix_now(),
            "event": "service.activity",
            "service_target": target,
            "service_action": self.action,
            "service_status": status,
            "service_started_at_unix_seconds": self.started_at,
            "service_elapsed_ms": elapsed_ms,
            "service_detail": detail.map(|value| sanitize_activity_text(value, MAX_DETAIL_BYTES)),
            "service_last_output": last_output.map(|value| sanitize_activity_text(value, MAX_OUTPUT_BYTES)),
            "secret_values_recorded": false,
        });
        let _ = settings::append_audit_event(self.config_path, &event);
    }
}

fn audit_install(
    config_path: &Path,
    schedule: &schedule::ScheduleSettings,
    recurring_sync: bool,
    succeeded: bool,
) {
    let mut event = json!({
        "at_unix_seconds": unix_now(),
        "event": if recurring_sync { "service.sync_install" } else { "service.install" },
        "services": if recurring_sync {
            json!(["sync", "backup"])
        } else {
            json!(["embedding", "server", "backup"])
        },
        "outcome": if succeeded { "completed" } else { "failed" },
        "backup_interval_seconds": schedule.backup_interval_seconds,
        "approved": true,
        "secret_values_recorded": false,
    });
    if recurring_sync {
        event["sync_interval_seconds"] = json!(schedule.sync_interval_seconds);
    }
    let _ = settings::append_audit_event(config_path, &event);
}

fn with_latest_activity(mut report: ServiceReport, config_path: &Path) -> ServiceReport {
    report.activity = settings::desktop_audit_events_at(config_path, 100)
        .ok()
        .and_then(|events| events.iter().find_map(parse_activity));
    report
}

fn parse_activity(event: &Value) -> Option<ServiceActivity> {
    if event.get("event")?.as_str()? != "service.activity" {
        return None;
    }
    let action = event.get("service_action")?.as_str()?.to_string();
    let target = event.get("service_target")?.as_str()?.to_string();
    let status = event.get("service_status")?.as_str()?.to_string();
    if !ACTIVITY_ACTIONS.contains(&action.as_str())
        || (!SERVICE_NAMES.contains(&target.as_str())
            && target != CORE_TARGET
            && target != SYNC_TARGET)
        || !ACTIVITY_STATUSES.contains(&status.as_str())
    {
        return None;
    }
    Some(ServiceActivity {
        target,
        action,
        status,
        started_at_unix_seconds: event.get("service_started_at_unix_seconds")?.as_u64()?,
        elapsed_ms: event.get("service_elapsed_ms").and_then(Value::as_u64),
        detail: event
            .get("service_detail")
            .and_then(Value::as_str)
            .map(|value| sanitize_activity_text(value, MAX_DETAIL_BYTES)),
        last_output: event
            .get("service_last_output")
            .and_then(Value::as_str)
            .map(|value| sanitize_activity_text(value, MAX_OUTPUT_BYTES)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::test_support;

    fn schedule(sync: u64, backup: u64) -> schedule::ScheduleSettings {
        schedule::ScheduleSettings {
            sync_interval_seconds: sync,
            backup_interval_seconds: backup,
        }
    }

    fn flag_value<'a>(args: &'a [String], flag: &str) -> &'a str {
        let index = args
            .iter()
            .position(|arg| arg == flag)
            .unwrap_or_else(|| panic!("expected {flag} in {args:?}"));
        &args[index + 1]
    }

    #[test]
    fn install_always_carries_the_desktop_schedule() {
        let args = install_args(&schedule::ScheduleSettings::default(), "local", false);
        assert_eq!(
            args,
            [
                "service",
                "install",
                "--no-web",
                "--backup-seconds",
                "86400"
            ]
        );
        let args = install_args(&schedule(1_800, 7_200), "local", true);
        assert!(args.iter().any(|arg| arg == "--enable-sync-service"));
        assert_eq!(flag_value(&args, "--sync-seconds"), "1800");
        assert_eq!(flag_value(&args, "--backup-seconds"), "7200");
        let args = install_args(&schedule(1_800, 7_200), "local", false);
        assert!(!args.iter().any(|arg| arg.contains("sync")));
        let args = install_args(&schedule::ScheduleSettings::default(), "cloud", false);
        assert_eq!(
            args.last().map(String::as_str),
            Some("--no-embedding-service")
        );
    }

    #[test]
    fn reports_reject_unknown_services_and_errors_are_bounded() {
        let service =
            |name: &str| json!({"name": name, "label": name, "installed": true, "loaded": true});
        let valid = json!({
            "platform": "macos",
            "supported": true,
            "services": (SERVICE_NAMES.map(service)),
        });
        assert!(parse_report(valid.to_string().as_bytes()).is_ok());
        let unknown = json!({
            "platform": "macos",
            "supported": true,
            "services": (["embedding", "server", "sync", "backup", "other"].map(service)),
        });
        assert!(parse_report(unknown.to_string().as_bytes()).is_err());
        assert!(parse_report(&vec![b' '; MAX_OUTPUT_BYTES]).is_err());
        assert_eq!(bounded_error(b"bad\x1b[31m\0 result"), "bad[31m result");
        assert_eq!(bounded_error(b""), "Cortana service command failed");
    }

    #[test]
    fn cloud_embedding_aggregate_actions_skip_the_absent_local_service() {
        assert_eq!(core_service_names(false), ["server"]);
        assert_eq!(core_service_names(true), CORE_SERVICE_NAMES);
        assert!(COMMAND_TIMEOUT >= Duration::from_secs(5 * 60));
    }

    #[test]
    fn activity_round_trips_through_the_audit_log_redacted_and_bounded() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("config.toml");
        let activity = Activity::begin(&config, "embedding", "restart");
        let error = activity.fail("embedding failed with token=private-value".into());
        assert!(error.contains("private-value"), "the caller sees the error");
        let report = with_latest_activity(
            ServiceReport {
                platform: "test".into(),
                supported: true,
                services: Vec::new(),
                activity: None,
            },
            &config,
        );
        let latest = report.activity.expect("latest activity");
        assert_eq!(
            (
                latest.target.as_str(),
                latest.action.as_str(),
                latest.status.as_str()
            ),
            ("embedding", "restart", "failed")
        );
        assert!(latest.elapsed_ms.is_some());
        assert!(!latest.detail.unwrap_or_default().contains("private-value"));
        assert!(
            parse_activity(&json!({
                "event": "service.activity",
                "service_action": "shell",
                "service_target": "../../config",
                "service_status": "unknown",
                "service_started_at_unix_seconds": 10
            }))
            .is_none()
        );
    }

    #[tokio::test]
    async fn actions_validate_before_running_anything() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("config.toml");
        let cli = CortanaCli::new(directory.path().join("missing-cortana"));
        let error = |result: Result<ServiceReport, String>| result.expect_err("rejected");
        assert_eq!(
            error(install(&cli, &config, false, false).await),
            "service installation requires explicit approval"
        );
        assert_eq!(
            error(install(&cli, &config, false, true).await),
            "recurring sync installation requires explicit approval"
        );
        assert_eq!(
            error(action(&cli, &config, "server", "restart", false).await),
            "service action requires explicit approval"
        );
        assert_eq!(
            error(action(&cli, &config, "../x", "restart", true).await),
            "unsupported Cortana service"
        );
        assert_eq!(
            error(action(&cli, &config, "server", "shell", true).await),
            "unsupported Cortana service action"
        );
        assert_eq!(
            error(action_all(&cli, &config, "restart", false).await),
            "whole-app service action requires explicit approval"
        );
        assert_eq!(
            error(action_all(&cli, &config, "shell", true).await),
            "unsupported whole-app service action"
        );
        assert!(!config.exists(), "nothing was recorded");
    }

    #[tokio::test]
    async fn status_reports_the_real_platform_state() {
        let Some(cli) = test_support::bundled_cli() else {
            return test_support::skip("status_reports_the_real_platform_state");
        };
        let directory = tempfile::tempdir().expect("tempdir");
        let report = status(&cli, &directory.path().join("config.toml"))
            .await
            .expect("service status");
        assert_eq!(report.platform, std::env::consts::OS);
        let names = report
            .services
            .iter()
            .map(|service| service.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, SERVICE_NAMES);
        assert!(report.activity.is_none());
    }
}
