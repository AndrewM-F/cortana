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
/// The config whose action holds [`ACTION_LOCK`]. A recorded activity that
/// says `running` while its config is not here was interrupted.
static ACTION_CONFIG: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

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
    Ok(with_latest_activity(shared_report(cli).await?, config_path))
}

type ReportResult = Result<ServiceReport, String>;
type ReportWatch = tokio::sync::watch::Receiver<Option<ReportResult>>;

/// Status probes in flight, per runtime executable. Each window and the
/// background poller ask for status on their own timers; callers that overlap
/// share one `service status` run instead of each spawning the runtime.
static STATUS_IN_FLIGHT: std::sync::Mutex<
    Option<std::collections::HashMap<std::path::PathBuf, ReportWatch>>,
> = std::sync::Mutex::new(None);

fn in_flight() -> std::sync::MutexGuard<
    'static,
    Option<std::collections::HashMap<std::path::PathBuf, ReportWatch>>,
> {
    STATUS_IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Clears the in-flight entry when the probe finishes or its caller is
/// cancelled, so a later call starts a fresh probe.
struct InFlightSlot(std::path::PathBuf);

impl Drop for InFlightSlot {
    fn drop(&mut self) {
        if let Some(map) = in_flight().as_mut() {
            map.remove(&self.0);
        }
    }
}

async fn shared_report(cli: &CortanaCli) -> ReportResult {
    let key = cli.executable().to_path_buf();
    let joined = {
        let mut slot = in_flight();
        let map = slot.get_or_insert_with(Default::default);
        match map.get(&key) {
            Some(receiver) => Err(receiver.clone()),
            None => {
                let (sender, receiver) = tokio::sync::watch::channel(None);
                map.insert(key.clone(), receiver);
                Ok(sender)
            }
        }
    };
    match joined {
        Ok(sender) => {
            let slot = InFlightSlot(key);
            let result = report(cli).await;
            drop(slot);
            let _ = sender.send(Some(result.clone()));
            result
        }
        Err(mut receiver) => {
            let shared = receiver
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|result| result.clone());
            match shared {
                Some(result) => result,
                // The probe's caller was cancelled before it finished.
                None => report(cli).await,
            }
        }
    }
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
    let _guard = lock(config_path)?;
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

/// What the runtime's `service refresh` did, by service name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct RefreshReport {
    pub refreshed: Vec<String>,
    pub postponed: Vec<String>,
    pub skipped: Vec<String>,
}

/// Bring the installed service definitions up to date after an app update or
/// a saved schedule. The runtime installs, enables and starts nothing and
/// leaves unchanged definitions alone, so this needs no approval. The host
/// calls it once at startup.
///
/// It is not a recorded activity: the owner did not ask for it, and the
/// service status shows anything that needs attention.
pub async fn refresh(cli: &CortanaCli, config_path: &Path) -> Result<RefreshReport, String> {
    let _guard = lock(config_path)?;
    let mut args = vec!["service".to_string(), "refresh".into(), "--json".into()];
    // Without a saved schedule the intervals belong to whoever installed the
    // services, possibly on the command line.
    if let Some(schedule) = schedule::load_saved(config_path)? {
        for (flag, seconds) in [
            ("--sync-seconds", schedule.sync_interval_seconds),
            ("--backup-seconds", schedule.backup_interval_seconds),
        ] {
            args.extend([flag.into(), seconds.to_string()]);
        }
    }
    let result = run(cli, &args).await.and_then(|stdout| {
        serde_json::from_slice::<RefreshReport>(&stdout)
            .map_err(|_| "Cortana service refresh report was invalid".into())
    });
    let (services, outcome) = match &result {
        Ok(report) => (report.refreshed.clone(), "completed"),
        Err(_) => (Vec::new(), "failed"),
    };
    if result.is_err() || !services.is_empty() {
        let event = json!({
            "at_unix_seconds": unix_now(),
            "event": "service.refresh",
            "services": services,
            "outcome": outcome,
            "secret_values_recorded": false,
        });
        let _ = settings::append_audit_event(config_path, &event);
    }
    result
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
    let _guard = lock(config_path)?;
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
    let _guard = lock(config_path)?;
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

fn action_config() -> std::sync::MutexGuard<'static, Option<std::path::PathBuf>> {
    ACTION_CONFIG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Held while an action runs, including when its caller gives up on it.
struct ActionGuard {
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl Drop for ActionGuard {
    fn drop(&mut self) {
        *action_config() = None;
    }
}

fn lock(config_path: &Path) -> Result<ActionGuard, String> {
    let lock = ACTION_LOCK
        .try_lock()
        .map_err(|_| "a Cortana service action is already running; wait for it to finish")?;
    *action_config() = Some(config_path.to_path_buf());
    Ok(ActionGuard { _lock: lock })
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

/// Drop control characters, collapse whitespace, redact credential values
/// and keep at most `max_bytes`. A value is redacted after a credential-named
/// key in `key=value`, `key: value`, JSON (`"key": "value"`, also compact)
/// and `--key value` forms, including quoted values that contain spaces, and
/// after `Bearer`/`Basic`.
fn sanitize_activity_text(value: &str, max_bytes: usize) -> String {
    let cleaned = value
        .chars()
        .filter(|character| *character == '\n' || *character == '\t' || !character.is_control())
        .collect::<String>();
    let value = redact_credentials(cleaned.split_whitespace());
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

const CREDENTIAL_KEY_SUFFIXES: [&str; 9] = [
    "token",
    "password",
    "passwd",
    "secret",
    "api_key",
    "apikey",
    "authorization",
    "credential",
    "private_key",
];
const REDACTED: &str = "<redacted>";

fn is_credential_key(key: &str) -> bool {
    let key = key
        .trim_matches(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .to_ascii_lowercase()
        .replace('-', "_");
    !key.is_empty()
        && CREDENTIAL_KEY_SUFFIXES
            .iter()
            .any(|suffix| key.ends_with(suffix))
}

/// The quote character `value` opens without closing, if any.
fn unclosed_quote(value: &str) -> Option<char> {
    let first = value
        .chars()
        .next()
        .filter(|first| matches!(first, '"' | '\''))?;
    let closed = value.len() > 1
        && value
            .trim_end_matches([',', '}', ']', ';'])
            .ends_with(first)
        && value.trim_end_matches([',', '}', ']', ';']).len() > 1;
    (!closed).then_some(first)
}

/// Redact credential values in whitespace-separated `parts`, joined by spaces.
fn redact_credentials<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let mut output = Vec::new();
    let mut redact_next = false;
    let mut skip_until: Option<char> = None;
    for part in parts {
        if let Some(quote) = skip_until {
            // Inside a redacted quoted value: drop words through the close.
            if part.trim_end_matches([',', '}', ']', ';']).ends_with(quote) {
                skip_until = None;
            }
            continue;
        }
        if redact_next && matches!(part.to_ascii_lowercase().as_str(), "bearer" | "basic") {
            // `Authorization: Bearer <value>`: the scheme is not the secret.
            output.push(part.to_string());
            continue;
        }
        if redact_next {
            redact_next = false;
            skip_until = unclosed_quote(part);
            output.push(REDACTED.to_string());
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if matches!(lower.as_str(), "bearer" | "basic") {
            output.push(part.to_string());
            redact_next = true;
            continue;
        }
        if part.starts_with("--") && !part.contains('=') && is_credential_key(part) {
            output.push(part.to_string());
            redact_next = true;
            continue;
        }
        // `key:` or `"key":` with the value in the next word.
        if let Some(key) = part.strip_suffix(':')
            && is_credential_key(key)
        {
            output.push(part.to_string());
            redact_next = true;
            continue;
        }
        // `key=value`, `key:value` and compact JSON pairs within one word.
        let mut redacted = String::new();
        for (index, piece) in part.split(',').enumerate() {
            if index > 0 {
                redacted.push(',');
            }
            let separator = piece.find(['=', ':']);
            match separator {
                Some(at) if is_credential_key(&piece[..at]) && at + 1 < piece.len() => {
                    let value = &piece[at + 1..];
                    redacted.push_str(&piece[..=at]);
                    redacted.push_str(REDACTED);
                    // Keep JSON closers so the shape stays readable.
                    redacted.push_str(&value[value.trim_end_matches(['}', ']']).len()..]);
                    if let Some(quote) = unclosed_quote(value) {
                        skip_until = Some(quote);
                    }
                }
                _ => redacted.push_str(piece),
            }
        }
        output.push(redacted);
    }
    output.join(" ")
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
    let running = || action_config().as_deref() == Some(config_path);
    // Checked on both sides of the read, so an action that starts or ends
    // meanwhile is not taken for an interrupted one.
    let running_before = running();
    report.activity = settings::desktop_audit_events_at(config_path, 100)
        .ok()
        .and_then(|events| events.iter().find_map(parse_activity));
    if let Some(activity) = report.activity.as_mut()
        && activity.status == "running"
        && !running_before
        && !running()
    {
        activity.status = "failed".into();
        activity.detail = Some("The action was interrupted before it finished.".into());
    }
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
    fn activity_text_redacts_quoted_json_and_bearer_credentials() {
        let secret = ["s3cr", "et-value"].concat();
        let cases = [
            format!("failed with token={secret}"),
            format!("failed with API_TOKEN=\"{secret} and more\" done"),
            format!("response {{\"access_token\": \"{secret}\", \"ok\": false}}"),
            format!("response {{\"password\":\"{secret}\",\"ok\":false}}"),
            format!("Authorization: Bearer {secret}"),
            format!("ran with --api-key {secret}"),
            format!("client_secret: '{secret} with spaces' tail"),
        ];
        for case in cases {
            let sanitized = sanitize_activity_text(&case, MAX_DETAIL_BYTES);
            assert!(!sanitized.contains("s3cr"), "{case} -> {sanitized}");
            assert!(!sanitized.contains("spaces"), "{case} -> {sanitized}");
            assert!(sanitized.contains(REDACTED), "{case} -> {sanitized}");
        }
        assert_eq!(
            sanitize_activity_text("max_tokens=8000 done", MAX_DETAIL_BYTES),
            "max_tokens=8000 done"
        );
        assert!(
            sanitize_activity_text("API_TOKEN=\"a b\" done", MAX_DETAIL_BYTES).ends_with(" done")
        );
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

    #[test]
    fn an_action_the_app_died_in_is_reported_as_interrupted() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("config.toml");
        // The app quit (or gave up on the call) before the action ended, so
        // no end was recorded.
        let _ = Activity::begin(&config, "server", "restart");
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
        assert_eq!(latest.status, "failed");
        assert!(latest.detail.unwrap_or_default().contains("interrupted"));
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

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_status_calls_share_one_runtime_probe() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().expect("tempdir");
        let count = directory.path().join("count");
        let services = SERVICE_NAMES
            .iter()
            .map(|name| {
                format!(
                    r#"{{"name":"{name}","label":"{name}","installed":false,"loaded":false,"state":null,"pid":null,"last_exit_status":null}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let script = directory.path().join("cortana");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho x >> \"{}\"\nsleep 0.5\nprintf '%s' '{{\"platform\":\"test\",\"supported\":true,\"services\":[{services}]}}'\n",
                count.display()
            ),
        )
        .expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("executable");
        let cli = CortanaCli::new(&script);
        let config = directory.path().join("config.toml");
        let (first, second) = tokio::join!(status(&cli, &config), status(&cli, &config));
        assert_eq!(first.expect("first").platform, "test");
        assert_eq!(second.expect("second").platform, "test");
        let runs = std::fs::read_to_string(&count).expect("count");
        assert_eq!(runs.lines().count(), 1, "overlapping calls share one probe");
        status(&cli, &config).await.expect("later call");
        let runs = std::fs::read_to_string(&count).expect("count");
        assert_eq!(runs.lines().count(), 2, "a later call probes again");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refresh_passes_only_a_saved_schedule_and_records_only_changes() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("config.toml");
        let script = directory.path().join("cortana");
        let reply = |body: &str| {
            std::fs::write(
                &script,
                format!("#!/bin/sh\necho \"$*\" >> \"$0.calls\"\n{body}\n"),
            )
            .expect("script");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        };
        let events = || {
            settings::desktop_audit_events_at(&config, 100)
                .unwrap_or_default()
                .into_iter()
                .filter(|event| event["event"] == "service.refresh")
                .collect::<Vec<_>>()
        };
        let cli = CortanaCli::new(&script);
        reply(r#"echo '{"refreshed":[],"postponed":["embedding"],"skipped":["vault"]}'"#);
        let report = refresh(&cli, &config).await.expect("nothing to do");
        assert_eq!(report.postponed, ["embedding"]);
        assert!(events().is_empty());

        schedule::save(&config, schedule(1_800, 7_200)).expect("schedule");
        reply(r#"echo '{"refreshed":["server"],"postponed":[],"skipped":[]}'"#);
        refresh(&cli, &config).await.expect("refreshed");
        assert_eq!(events()[0]["services"], json!(["server"]));

        reply("echo 'systemctl --user daemon-reload failed: denied' >&2; exit 1");
        let error = refresh(&cli, &config).await.expect_err("failed");
        assert!(error.contains("daemon-reload failed: denied"), "{error}");
        assert_eq!(events().len(), 2);
        let status = with_latest_activity(
            ServiceReport {
                platform: "test".into(),
                supported: true,
                services: Vec::new(),
                activity: None,
            },
            &config,
        );
        assert!(status.activity.is_none(), "not an action the owner took");

        let calls = std::fs::read_to_string(directory.path().join("cortana.calls"));
        let scheduled = "service refresh --json --sync-seconds 1800 --backup-seconds 7200";
        assert_eq!(
            calls.expect("calls").lines().collect::<Vec<_>>(),
            ["service refresh --json", scheduled, scheduled]
        );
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
