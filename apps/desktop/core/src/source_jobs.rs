//! Source operations that run the bundled `cortana` runtime: read-only
//! discovery (repositories, channels, workspaces, communities) and the
//! background jobs that validate, check, authorize and sync a configured
//! source. The renderer names only a configured source, a fixed budget tier
//! and, to execute an initial sync, a plan id this module issued; every
//! command line is built here from the saved configuration.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    cli::{CliEvent, CliProcess, CortanaCli, sanitize_log},
    settings, unix_now,
};

const MAX_LOG_BYTES: usize = 64 * 1024;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DISCOVERY_DETAIL_CHARS: usize = 2048;
const MAX_DISCORD_GUILDS: usize = 100;
const MAX_DISCORD_CHANNELS_PER_GUILD: usize = 100;
const MAX_DISCORD_NAME_CHARS: usize = 100;
const MAX_DISCORD_SNOWFLAKE_CHARS: usize = 20;
const MAX_SLACK_TEAMS: usize = 100;
const MAX_SLACK_TEAM_ID_CHARS: usize = 12;
const MAX_SLACK_TEAM_NAME_CHARS: usize = 80;
const MAX_BUZZ_COMMUNITIES: usize = 100;
const MAX_BUZZ_COMMUNITY_ID_CHARS: usize = 128;
const MAX_BUZZ_COMMUNITY_NAME_CHARS: usize = 128;
const MAX_JOBS: usize = 20;
const VALIDATION_MAX_DOCUMENTS: &str = "25";
const VALIDATION_MAX_BYTES: &str = "5242880";
const TRIAL_SYNC_MAX_SECONDS: &str = "300";
const MAX_PENDING_PLANS: usize = 8;
const PLAN_TTL_SECONDS: u64 = 600;
const MAX_VALIDATION_STATE_BYTES: u64 = 1024 * 1024;
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

/// Fixed Desktop initial-sync budgets. The webview can select only one of
/// these tiers; every value below is resolved natively and the matching CLI
/// limits are constructed here, never from renderer input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InitialSyncBudget {
    Small,
    Medium,
    Large,
}

impl InitialSyncBudget {
    pub fn limits(self) -> (usize, u64, u64) {
        match self {
            InitialSyncBudget::Small => (100, 25 * 1024 * 1024, 15 * 60),
            InitialSyncBudget::Medium => (500, 64 * 1024 * 1024, 30 * 60),
            InitialSyncBudget::Large => (2_000, 128 * 1024 * 1024, 60 * 60),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            InitialSyncBudget::Small => "small",
            InitialSyncBudget::Medium => "medium",
            InitialSyncBudget::Large => "large",
        }
    }
}

/// Plan-only requests are read-only and need no approval; execution requires
/// an explicit approval and a plan id issued by a prior plan request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InitialSyncOperation {
    Plan,
    Execute,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "lowercase")]
pub enum InitialSyncOutcome {
    Plan(InitialSyncPlan),
    Job(SourceJobSnapshot),
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceJobSnapshot {
    pub id: String,
    pub operation: &'static str,
    pub source: String,
    pub kind: String,
    pub project: String,
    pub acl: Vec<String>,
    pub status: &'static str,
    pub summary: String,
    pub log: String,
    pub started_at_unix_seconds: u64,
    pub completed_at_unix_seconds: Option<u64>,
    pub exit_code: Option<i32>,
    pub retryable: bool,
    pub writes_indexed_data: bool,
    pub budget: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SetupOpenOutcome {
    pub source: String,
    pub kind: String,
    pub url: &'static str,
    pub opened: bool,
}

/// Read-only discovery the bundled CLI performs for one configured source.
/// Discovery never reads message content, starts a sync or prints a
/// credential, and its payload is re-validated here before it reaches the
/// renderer so a defective or compromised runtime cannot push unsafe
/// metadata into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discovery {
    /// Repositories visible to a GitHub source's stored token.
    GithubRepositories,
    /// Guilds and channels from Discord Desktop RPC.
    DiscordChannels,
    /// Guilds (servers) for a Discord source's stored authorization.
    DiscordServers,
    /// The workspace a Slack source's user token is scoped to.
    SlackWorkspaces,
    /// Communities in a Buzz source's read-only `agents/teams.json`.
    BuzzCommunities,
}

struct DiscoverySpec {
    kind: &'static str,
    command: &'static str,
    label: &'static str,
    wrong_kind: &'static str,
    max_bytes: usize,
    /// What to check when the CLI fails without explaining why.
    hint: &'static str,
    /// The prefix for the CLI's sanitized explanation, or `None` to never
    /// show it.
    detail_hint: Option<&'static str>,
    validate: fn(&Value) -> Result<(), String>,
}

impl Discovery {
    fn spec(self) -> DiscoverySpec {
        match self {
            Discovery::GithubRepositories => DiscoverySpec {
                kind: "github",
                command: "github-repositories",
                label: "GitHub repository discovery",
                wrong_kind: "repository discovery is available only for GitHub sources",
                max_bytes: 512 * 1024,
                hint: "check source authorization",
                detail_hint: None,
                validate: validate_github_repository_payload,
            },
            // The CLI bounds every Discord RPC response at 512 KiB, but the
            // payload can reach 100 guilds x 100 channels with 100-character
            // names (~1.7 MiB); the validator still caps every field.
            Discovery::DiscordChannels => DiscoverySpec {
                kind: "discord",
                command: "discord-channels",
                label: "Discord channel discovery",
                wrong_kind: "channel discovery is available only for Discord sources",
                max_bytes: 2 * 1024 * 1024,
                hint: "check Discord Desktop is running and the RPC authorization is complete",
                detail_hint: Some("check Discord Desktop RPC authorization"),
                validate: validate_discord_channels_payload,
            },
            Discovery::DiscordServers => DiscoverySpec {
                kind: "discord",
                command: "discord-servers",
                label: "Discord server discovery",
                wrong_kind: "server discovery is available only for Discord sources",
                max_bytes: 512 * 1024,
                hint: "check Discord Desktop is running and RPC authorization is complete",
                detail_hint: Some("check Discord Desktop RPC authorization"),
                validate: validate_discord_servers_payload,
            },
            Discovery::SlackWorkspaces => DiscoverySpec {
                kind: "slack",
                command: "slack-workspaces",
                label: "Slack workspace discovery",
                wrong_kind: "workspace discovery is available only for Slack sources",
                max_bytes: 512 * 1024,
                hint: "check browser authorization",
                detail_hint: Some("check browser authorization"),
                validate: validate_slack_workspaces_payload,
            },
            Discovery::BuzzCommunities => DiscoverySpec {
                kind: "buzz",
                command: "buzz-communities",
                label: "Buzz community discovery",
                wrong_kind: "community discovery is available only for Buzz sources",
                max_bytes: 512 * 1024,
                hint: "check the configured Buzz data directory",
                detail_hint: Some("check the configured Buzz data directory"),
                validate: validate_buzz_communities_payload,
            },
        }
    }
}

/// Run `discovery` for the source named `source_name` in the config at
/// `config_path`. A source of another kind fails before the CLI starts.
pub async fn discover(
    cli: &CortanaCli,
    config_path: &Path,
    source_name: &str,
    discovery: Discovery,
) -> Result<Value, String> {
    let spec = discovery.spec();
    let source = settings::configured_source(config_path, source_name)?;
    if source.kind != spec.kind {
        return Err(spec.wrong_kind.into());
    }
    let output = cli
        .run(
            with_config(config_path, [spec.command, source.name.as_str()]),
            spec.max_bytes,
            DISCOVERY_TIMEOUT,
        )
        .await
        .map_err(|error| format!("{} failed: {error}", spec.label))?;
    if !output.success {
        let detail = sanitize_log(
            &String::from_utf8_lossy(&output.stderr),
            MAX_DISCOVERY_DETAIL_CHARS,
        );
        return Err(match spec.detail_hint {
            Some(hint) if !detail.is_empty() => format!("{} failed; {hint}: {detail}", spec.label),
            _ => format!("{} failed; {}", spec.label, spec.hint),
        });
    }
    if output.stdout.len() >= spec.max_bytes {
        return Err(format!(
            "{} response exceeded {}",
            spec.label,
            size_label(spec.max_bytes)
        ));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| format!("{} returned invalid JSON", spec.label))?;
    (spec.validate)(&value)?;
    Ok(value)
}

/// `--config <path>` ahead of a CLI command, so the runtime reads the same
/// config file this module resolved the source from.
fn with_config<'a>(
    config_path: &Path,
    args: impl IntoIterator<Item = &'a str>,
) -> Vec<std::ffi::OsString> {
    let mut command = vec!["--config".into(), config_path.as_os_str().to_owned()];
    command.extend(args.into_iter().map(Into::into));
    command
}

fn size_label(bytes: usize) -> String {
    const MIB: usize = 1024 * 1024;
    if bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{} KiB", bytes / 1024)
    }
}

fn validate_github_repository_payload(value: &Value) -> Result<(), String> {
    let repositories = value
        .get("repositories")
        .and_then(Value::as_array)
        .ok_or_else(|| "GitHub repository discovery returned an invalid list".to_string())?;
    if repositories.len() > 1_000 {
        return Err("GitHub repository discovery returned too many repositories".into());
    }
    for repository in repositories {
        let object = repository.as_object().ok_or_else(|| {
            "GitHub repository discovery returned an invalid repository".to_string()
        })?;
        let full_name = object
            .get("full_name")
            .and_then(Value::as_str)
            .ok_or_else(|| "GitHub repository discovery returned an invalid name".to_string())?;
        if full_name.len() > 256
            || full_name.matches('/').count() != 1
            || full_name.chars().any(char::is_control)
        {
            return Err("GitHub repository discovery returned an unsafe repository name".into());
        }
        let html_url = object
            .get("html_url")
            .and_then(Value::as_str)
            .ok_or_else(|| "GitHub repository discovery returned an invalid URL".to_string())?;
        let url = url::Url::parse(html_url)
            .map_err(|_| "GitHub repository discovery returned an invalid URL".to_string())?;
        if url.scheme() != "https" || url.host_str() != Some("github.com") {
            return Err("GitHub repository discovery returned an unsafe URL".into());
        }
    }
    Ok(())
}

/// Re-validate the sidecar's Discord discovery payload before it crosses the
/// IPC boundary. Guilds, channels, names, and ids are bounded exactly like the
/// CLI enforces them so a defective or compromised runtime cannot push unsafe
/// metadata into the renderer.
fn validate_discord_channels_payload(value: &Value) -> Result<(), String> {
    let guilds = value
        .get("guilds")
        .and_then(Value::as_array)
        .ok_or_else(|| "Discord channel discovery returned an invalid list".to_string())?;
    if guilds.len() > MAX_DISCORD_GUILDS {
        return Err("Discord channel discovery returned too many guilds".into());
    }
    for guild in guilds {
        let object = guild
            .as_object()
            .ok_or_else(|| "Discord channel discovery returned an invalid guild".to_string())?;
        validate_discord_snowflake(object.get("id").and_then(Value::as_str).ok_or_else(|| {
            "Discord channel discovery returned an invalid guild id".to_string()
        })?)?;
        validate_discord_name(
            object.get("name").and_then(Value::as_str).ok_or_else(|| {
                "Discord channel discovery returned an invalid guild name".to_string()
            })?,
            "guild",
        )?;
        let channels = object
            .get("channels")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                "Discord channel discovery returned an invalid channel list".to_string()
            })?;
        if channels.len() > MAX_DISCORD_CHANNELS_PER_GUILD {
            return Err("Discord channel discovery returned too many channels".into());
        }
        for channel in channels {
            let channel = channel.as_object().ok_or_else(|| {
                "Discord channel discovery returned an invalid channel".to_string()
            })?;
            validate_discord_snowflake(channel.get("id").and_then(Value::as_str).ok_or_else(
                || "Discord channel discovery returned an invalid channel id".to_string(),
            )?)?;
            validate_discord_name(
                channel.get("name").and_then(Value::as_str).ok_or_else(|| {
                    "Discord channel discovery returned an invalid channel name".to_string()
                })?,
                "channel",
            )?;
            let kind = channel.get("kind").and_then(Value::as_str).ok_or_else(|| {
                "Discord channel discovery returned an invalid channel kind".to_string()
            })?;
            if kind.is_empty()
                || kind.len() > 32
                || !kind
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            {
                return Err("Discord channel discovery returned an unsafe channel kind".into());
            }
        }
    }
    Ok(())
}

/// Re-validate the sidecar's Discord server payload before it crosses the
/// IPC boundary. Guild ids and names are bounded exactly like the CLI
/// enforces them so a defective or compromised runtime cannot push unsafe
/// metadata into the renderer.
fn validate_discord_servers_payload(value: &Value) -> Result<(), String> {
    let guilds = value
        .get("guilds")
        .and_then(Value::as_array)
        .ok_or_else(|| "Discord server discovery returned an invalid list".to_string())?;
    if guilds.len() > MAX_DISCORD_GUILDS {
        return Err("Discord server discovery returned too many guilds".into());
    }
    for guild in guilds {
        let object = guild
            .as_object()
            .ok_or_else(|| "Discord server discovery returned an invalid guild".to_string())?;
        validate_discord_snowflake(
            object.get("id").and_then(Value::as_str).ok_or_else(|| {
                "Discord server discovery returned an invalid guild id".to_string()
            })?,
        )?;
        validate_discord_name(
            object.get("name").and_then(Value::as_str).ok_or_else(|| {
                "Discord server discovery returned an invalid guild name".to_string()
            })?,
            "guild",
        )?;
    }
    Ok(())
}

fn validate_discord_snowflake(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_DISCORD_SNOWFLAKE_CHARS
        || !value.bytes().all(|byte| byte.is_ascii_digit())
        || value.parse::<u64>().map_or(true, |parsed| parsed == 0)
    {
        return Err("Discord channel discovery returned an invalid snowflake id".into());
    }
    Ok(())
}

fn validate_discord_name(value: &str, label: &str) -> Result<(), String> {
    let sanitized = value
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>();
    if sanitized.trim().is_empty()
        || sanitized.chars().count() > MAX_DISCORD_NAME_CHARS
        || sanitized != value
    {
        return Err(format!(
            "Discord channel discovery returned an unsafe {label} name"
        ));
    }
    Ok(())
}

/// Re-validate the sidecar's Slack workspace payload before it crosses the
/// IPC boundary. Team ids and names are bounded exactly like the CLI enforces
/// them so a defective or compromised runtime cannot push unsafe metadata
/// into the renderer.
fn validate_slack_workspaces_payload(value: &Value) -> Result<(), String> {
    let teams = value
        .get("teams")
        .and_then(Value::as_array)
        .ok_or_else(|| "Slack workspace discovery returned an invalid list".to_string())?;
    if teams.len() > MAX_SLACK_TEAMS {
        return Err("Slack workspace discovery returned too many teams".into());
    }
    for team in teams {
        let object = team
            .as_object()
            .ok_or_else(|| "Slack workspace discovery returned an invalid team".to_string())?;
        validate_slack_team_id(
            object.get("id").and_then(Value::as_str).ok_or_else(|| {
                "Slack workspace discovery returned an invalid team id".to_string()
            })?,
        )?;
        validate_slack_team_name(object.get("name").and_then(Value::as_str).ok_or_else(|| {
            "Slack workspace discovery returned an invalid team name".to_string()
        })?)?;
    }
    Ok(())
}

fn validate_slack_team_id(value: &str) -> Result<(), String> {
    if value.is_empty()
        || !(9..=MAX_SLACK_TEAM_ID_CHARS).contains(&value.len())
        || !value.starts_with('T')
        || !value
            .bytes()
            .skip(1)
            .all(|byte| byte.is_ascii_alphanumeric())
    {
        return Err("Slack workspace discovery returned an invalid team id".into());
    }
    Ok(())
}

fn validate_slack_team_name(value: &str) -> Result<(), String> {
    let sanitized = value
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>();
    if sanitized.trim().is_empty()
        || sanitized.chars().count() > MAX_SLACK_TEAM_NAME_CHARS
        || sanitized != value
    {
        return Err("Slack workspace discovery returned an unsafe team name".into());
    }
    Ok(())
}

/// Re-validate the sidecar's Buzz community payload before it crosses the
/// IPC boundary. Community ids and names are bounded exactly like the CLI
/// enforces them so a defective or compromised runtime cannot push unsafe
/// identity metadata into the renderer.
fn validate_buzz_communities_payload(value: &Value) -> Result<(), String> {
    let communities = value
        .get("communities")
        .and_then(Value::as_array)
        .ok_or_else(|| "Buzz community discovery returned an invalid list".to_string())?;
    if communities.len() > MAX_BUZZ_COMMUNITIES {
        return Err("Buzz community discovery returned too many communities".into());
    }
    let mut seen = BTreeSet::new();
    for community in communities {
        let object = community
            .as_object()
            .ok_or_else(|| "Buzz community discovery returned an invalid community".to_string())?;
        let id = object.get("id").and_then(Value::as_str).ok_or_else(|| {
            "Buzz community discovery returned an invalid community id".to_string()
        })?;
        validate_buzz_community_id(id)?;
        if !seen.insert(id) {
            return Err("Buzz community discovery returned duplicate community ids".into());
        }
        validate_buzz_community_name(object.get("name").and_then(Value::as_str).ok_or_else(
            || "Buzz community discovery returned an invalid community name".to_string(),
        )?)?;
    }
    Ok(())
}

fn validate_buzz_community_id(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_BUZZ_COMMUNITY_ID_CHARS
        || value != value.trim()
        || value.chars().any(char::is_control)
    {
        return Err("Buzz community discovery returned an invalid community id".into());
    }
    Ok(())
}

fn validate_buzz_community_name(value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_BUZZ_COMMUNITY_NAME_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err("Buzz community discovery returned an unsafe community name".into());
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct InitialSyncPlan {
    pub source: String,
    pub kind: String,
    pub project: String,
    pub acl: Vec<String>,
    pub enabled: bool,
    pub budget: InitialSyncBudget,
    pub budget_documents: usize,
    pub budget_bytes: u64,
    pub budget_seconds: u64,
    pub writes_indexed_data: bool,
    pub requires_validation: bool,
    pub validation_covers_budget: Option<bool>,
    pub validation_complete: Option<bool>,
    pub plan_id: String,
}

struct SourceJob {
    snapshot: SourceJobSnapshot,
    /// The running CLI; dropping it ends the process group.
    process: Option<CliProcess>,
}

struct PendingPlan {
    source: String,
    budget: InitialSyncBudget,
    created_at: u64,
}

/// One source operation at a time, a bounded history of finished ones, and
/// the initial-sync plans awaiting confirmation.
#[derive(Clone, Default)]
pub struct SourceJobs {
    jobs: Arc<Mutex<BTreeMap<String, SourceJob>>>,
    plans: Arc<Mutex<BTreeMap<String, PendingPlan>>>,
}

impl SourceJobs {
    /// Validate a source read-only, with the fixed default limits or those
    /// of `budget`.
    pub fn start_validation(
        &self,
        cli: &CortanaCli,
        config_path: &Path,
        source_name: &str,
        budget: Option<InitialSyncBudget>,
    ) -> Result<SourceJobSnapshot, String> {
        let source = settings::configured_source(config_path, source_name)?;
        // Filesystem sources are validated as a bounded sample: a root larger
        // than the requested budget records a partial validation instead of
        // failing, so an equally bounded non-reconciling initial or trial sync
        // can proceed while full-corpus sync stays blocked on a complete
        // validation. The persisted record carries the completeness marker.
        let sample = source.kind == "filesystem";
        let (args, summary) = match budget {
            Some(budget) => {
                let (documents, bytes, seconds) = budget.limits();
                (
                    validation_args_with(source_name, documents, bytes, seconds, sample),
                    format!(
                        "Read-only connector validation is running with a {documents} document, {} MiB, {} minute limit.{}",
                        bytes / (1024 * 1024),
                        seconds / 60,
                        sample_summary_suffix(sample),
                    ),
                )
            }
            None => (
                validation_args(source_name, sample),
                format!(
                    "Read-only connector validation is running with a 25 document, 5 MiB, 60 second limit.{}",
                    sample_summary_suffix(sample),
                ),
            ),
        };
        self.start(
            cli,
            config_path,
            source,
            "validation",
            args,
            summary,
            None,
            false,
        )
    }

    pub fn start_connection_check(
        &self,
        cli: &CortanaCli,
        config_path: &Path,
        source_name: &str,
    ) -> Result<SourceJobSnapshot, String> {
        let source = settings::configured_source(config_path, source_name)?;
        self.start(
            cli,
            config_path,
            source,
            "connection-check",
            connection_check_args(source_name),
            "Checking source credentials and connection. No documents will be indexed or recorded as validation coverage.".into(),
            None,
            false,
        )
    }

    /// Plan an initial sync (read-only, no approval needed) or execute a
    /// plan issued earlier.
    #[allow(clippy::too_many_arguments)]
    pub fn initial_sync(
        &self,
        cli: &CortanaCli,
        config_path: &Path,
        source_name: &str,
        budget: InitialSyncBudget,
        operation: InitialSyncOperation,
        plan_id: &str,
        approved: bool,
    ) -> Result<InitialSyncOutcome, String> {
        let source = settings::configured_source(config_path, source_name)?;
        let data_dir = PathBuf::from(
            settings::load_without_secret_states_at(config_path)?
                .runtime
                .data_dir,
        );
        match operation {
            InitialSyncOperation::Plan => self
                .build_initial_sync_plan(config_path, &source, budget, &data_dir)
                .map(InitialSyncOutcome::Plan),
            InitialSyncOperation::Execute => {
                self.confirm_initial_sync_execution(&source, budget, plan_id, approved, &data_dir)?;
                let snapshot = self.start(
                    cli,
                    config_path,
                    source,
                    "initial-sync",
                    initial_sync_args(source_name, budget),
                    initial_sync_summary(budget),
                    Some(budget),
                    true,
                )?;
                // The plan is one-shot only for executions that actually
                // start; a transient spawn failure must not burn it.
                self.consume_initial_sync_plan(plan_id);
                Ok(InitialSyncOutcome::Job(snapshot))
            }
        }
    }

    fn build_initial_sync_plan(
        &self,
        config_path: &Path,
        source: &settings::SourceSettings,
        budget: InitialSyncBudget,
        data_dir: &Path,
    ) -> Result<InitialSyncPlan, String> {
        let (budget_documents, budget_bytes, budget_seconds) = budget.limits();
        let (validation_covers_budget, validation_complete) =
            validation_coverage_at(data_dir, &source.name, budget)?;
        let plan_id = format!(
            "plan-{}-{}",
            unix_now(),
            NEXT_JOB.fetch_add(1, Ordering::Relaxed)
        );
        let mut plans = self
            .plans
            .lock()
            .map_err(|_| "source plan state is unavailable".to_string())?;
        prune_plans(&mut plans);
        plans.insert(
            plan_id.clone(),
            PendingPlan {
                source: source.name.clone(),
                budget,
                created_at: unix_now(),
            },
        );
        drop(plans);
        let event = serde_json::json!({
            "at_unix_seconds": unix_now(),
            "event": "source.initial-sync-plan.requested",
            "source": &source.name,
            "kind": &source.kind,
            "project": &source.project,
            "acl": &source.acl,
            "budget": budget.as_str(),
            "budget_documents": budget_documents,
            "budget_bytes": budget_bytes,
            "budget_seconds": budget_seconds,
            "writes_indexed_data": true,
            "source_content_recorded": false,
            "secret_values_recorded": false,
        });
        let _ = settings::append_audit_event(config_path, &event);
        Ok(InitialSyncPlan {
            source: source.name.clone(),
            kind: source.kind.clone(),
            project: source.project.clone(),
            acl: source.acl.clone(),
            enabled: source.enabled,
            budget,
            budget_documents,
            budget_bytes,
            budget_seconds,
            writes_indexed_data: true,
            requires_validation: true,
            validation_covers_budget,
            validation_complete,
            plan_id,
        })
    }

    fn confirm_initial_sync_execution(
        &self,
        source: &settings::SourceSettings,
        budget: InitialSyncBudget,
        plan_id: &str,
        approved: bool,
        data_dir: &Path,
    ) -> Result<(), String> {
        if !approved {
            return Err("initial sync requires explicit plan confirmation".into());
        }
        if !source.enabled {
            return Err("save and enable this source before an initial sync".into());
        }
        validate_plan_id(plan_id)?;
        match validation_covers_budget_at(data_dir, &source.name, budget)? {
            Some(true) => {}
            _ => {
                return Err(
                    "initial sync requires a successful validation at equal or larger limits; validate with this budget first"
                        .into(),
                );
            }
        }
        if self.active()? {
            return Err("another source operation is already running".into());
        }
        let mut plans = self
            .plans
            .lock()
            .map_err(|_| "source plan state is unavailable".to_string())?;
        prune_plans(&mut plans);
        let pending = plans.get(plan_id).ok_or_else(|| {
            "initial sync plan was not found or has expired; request a new plan".to_string()
        })?;
        if pending.source != source.name || pending.budget != budget {
            return Err("initial sync plan does not match this source and budget".into());
        }
        Ok(())
    }

    fn consume_initial_sync_plan(&self, plan_id: &str) {
        if let Ok(mut plans) = self.plans.lock() {
            plans.remove(plan_id);
        }
    }

    /// Authorize a Google, GitHub, Discord or Slack source in the system
    /// browser (or Discord Desktop). Incomplete setup fails before the CLI
    /// starts, so no browser opens.
    pub fn start_authorization(
        &self,
        cli: &CortanaCli,
        config_path: &Path,
        source_name: &str,
    ) -> Result<SourceJobSnapshot, String> {
        let source = settings::configured_source(config_path, source_name)?;
        let provider = match source.kind.as_str() {
            "google-drive" | "gmail" | "google-calendar" => "google",
            "github" => "github",
            "discord" => "discord",
            "slack" => "slack",
            _ => {
                return Err(
                    "browser authorization is available only for Google, GitHub, Discord, and Slack sources"
                        .into(),
                );
            }
        };
        if provider == "google" {
            if (source.token_path.is_none() && source.token_env.is_none())
                || source.oauth_client_path.is_none()
            {
                return Err(
                    "save a Google token destination (file or path environment variable) and Desktop OAuth client path first"
                        .into(),
                );
            }
            if source.token_path.is_none() {
                let token_env = source.token_env.as_deref().ok_or_else(|| {
                    "Google token path environment variable is missing".to_string()
                })?;
                let value =
                    settings::secret_value_for_env(config_path, token_env)?.ok_or_else(|| {
                        format!("configure {token_env} with an absolute token path first")
                    })?;
                if !Path::new(value.trim()).is_absolute() {
                    return Err(format!(
                        "{token_env} must contain an absolute Google token path"
                    ));
                }
            }
        } else if source.token_path.is_none() || source.oauth_client_path.is_none() {
            return Err(match provider {
                "discord" => {
                    "save a Discord RPC token destination file and OAuth client JSON path first"
                }
                "slack" => {
                    "save a Slack user token destination file and OAuth client JSON path first"
                }
                _ => "save a GitHub token destination file and OAuth client JSON path first",
            }
            .into());
        }
        let summary = match provider {
            "github" => {
                "Waiting for GitHub authorization in the system browser. No repository data is being read."
            }
            "discord" => {
                "Waiting for approval in the running Discord Desktop client. No server or channel data is being read."
            }
            "slack" => {
                "Waiting for Slack authorization in the system browser. No workspace or message data is being read. Register the loopback redirect URI http://127.0.0.1:47521/callback in the Slack app first."
            }
            _ => {
                "Waiting for Google authorization in the system browser. No source data is being read."
            }
        };
        self.start(
            cli,
            config_path,
            source,
            "authorization",
            authorization_args(provider, source_name),
            summary.into(),
            None,
            false,
        )
    }

    pub fn start_trial_sync(
        &self,
        cli: &CortanaCli,
        config_path: &Path,
        source_name: &str,
        approved: bool,
    ) -> Result<SourceJobSnapshot, String> {
        if !approved {
            return Err("trial sync requires explicit approval".into());
        }
        let source = settings::configured_source(config_path, source_name)?;
        if !source.enabled {
            return Err("save and enable this source before a trial sync".into());
        }
        self.start(
            cli,
            config_path,
            source,
            "trial-sync",
            trial_sync_args(source_name),
            "Guarded trial sync may index up to 25 documents or 5 MiB for at most 5 minutes. Reconciliation is disabled.".into(),
            None,
            true,
        )
    }

    /// Sync one source again and, if it still holds no documents, remove the
    /// ones an earlier empty sync kept. The CLI makes that decision, so a
    /// drive that is mounted again keeps its documents.
    pub fn start_emptied_removal(
        &self,
        cli: &CortanaCli,
        config_path: &Path,
        source_name: &str,
        approved: bool,
    ) -> Result<SourceJobSnapshot, String> {
        if !approved {
            return Err("removing a source's documents requires explicit approval".into());
        }
        let source = settings::configured_source(config_path, source_name)?;
        if !source.enabled {
            return Err("save and enable this source before removing its documents".into());
        }
        self.start(
            cli,
            config_path,
            source,
            "document-removal",
            emptied_removal_args(source_name),
            "Checking the source again. Its documents are removed only if it is still empty."
                .into(),
            None,
            true,
        )
    }

    fn active(&self) -> Result<bool, String> {
        Ok(self
            .jobs
            .lock()
            .map_err(|_| "source job state is unavailable".to_string())?
            .values()
            .any(|job| matches!(job.snapshot.status, "running" | "cancelling")))
    }

    /// Start the CLI and watch it on the async runtime, so the caller must
    /// run inside one.
    #[allow(clippy::too_many_arguments)]
    fn start(
        &self,
        cli: &CortanaCli,
        config_path: &Path,
        source: settings::SourceSettings,
        operation: &'static str,
        args: Vec<String>,
        summary: String,
        budget: Option<InitialSyncBudget>,
        writes_indexed_data: bool,
    ) -> Result<SourceJobSnapshot, String> {
        let mut jobs = self
            .jobs
            .lock()
            .map_err(|_| "source job state is unavailable".to_string())?;
        if jobs
            .values()
            .any(|job| matches!(job.snapshot.status, "running" | "cancelling"))
        {
            return Err("another source operation is already running".into());
        }
        prune_jobs(&mut jobs);

        let (process, mut events) = cli
            .spawn(with_config(config_path, args.iter().map(String::as_str)))
            .map_err(|error| format!("start source {operation}: {error}"))?;
        let started_at = unix_now();
        let id = format!(
            "source-{started_at}-{}",
            NEXT_JOB.fetch_add(1, Ordering::Relaxed)
        );
        let snapshot = SourceJobSnapshot {
            id: id.clone(),
            operation,
            source: source.name,
            kind: source.kind,
            project: source.project,
            status: "running",
            summary,
            log: String::new(),
            acl: source.acl,
            started_at_unix_seconds: started_at,
            completed_at_unix_seconds: None,
            exit_code: None,
            retryable: false,
            writes_indexed_data,
            budget: budget.map(InitialSyncBudget::as_str).map(str::to_string),
        };
        jobs.insert(
            id.clone(),
            SourceJob {
                snapshot: snapshot.clone(),
                process: Some(process),
            },
        );
        drop(jobs);
        audit(config_path, &snapshot, "started");

        let state = self.clone();
        let config_path = config_path.to_path_buf();
        tokio::spawn(async move {
            let mut exit = None;
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            while let Some(event) = events.recv().await {
                match event {
                    CliEvent::Stdout(bytes) => {
                        state.log(&id, &whole_characters(&mut stdout, bytes))
                    }
                    CliEvent::Stderr(bytes) => {
                        state.log(&id, &whole_characters(&mut stderr, bytes))
                    }
                    CliEvent::Error(error) => {
                        state.log(&id, error.as_bytes());
                        break;
                    }
                    CliEvent::Exited(code) => {
                        exit = Some(code);
                        break;
                    }
                }
            }
            state.finish(&config_path, &id, exit);
        });
        Ok(snapshot)
    }

    pub fn status(&self, id: &str) -> Result<SourceJobSnapshot, String> {
        validate_job_id(id)?;
        self.jobs
            .lock()
            .map_err(|_| "source job state is unavailable".to_string())?
            .get(id)
            .map(|job| job.snapshot.clone())
            .ok_or_else(|| "source job was not found".into())
    }

    /// Return the bounded in-memory job history so a remounted webview can
    /// recover activity that started before the current renderer instance.
    pub fn snapshots(&self) -> Result<Vec<SourceJobSnapshot>, String> {
        let mut snapshots = self
            .jobs
            .lock()
            .map_err(|_| "source job state is unavailable".to_string())?
            .values()
            .map(|job| job.snapshot.clone())
            .collect::<Vec<_>>();
        snapshots.sort_by(|left, right| compare_job_order(right, left));
        snapshots.truncate(MAX_JOBS);
        Ok(snapshots)
    }

    /// Kill a running job's whole process group, connector helpers
    /// included, so no orphaned sync keeps running.
    pub fn cancel(&self, id: &str) -> Result<SourceJobSnapshot, String> {
        validate_job_id(id)?;
        let mut jobs = self
            .jobs
            .lock()
            .map_err(|_| "source job state is unavailable".to_string())?;
        let job = jobs
            .get_mut(id)
            .ok_or_else(|| "source job was not found".to_string())?;
        if job.snapshot.status != "running" {
            return Ok(job.snapshot.clone());
        }
        job.snapshot.status = "cancelling";
        job.snapshot.summary = format!("Cancelling source {}…", job.snapshot.operation);
        if let Some(mut process) = job.process.take() {
            process.kill();
        }
        Ok(job.snapshot.clone())
    }

    fn log(&self, id: &str, bytes: &[u8]) {
        if let Ok(mut jobs) = self.jobs.lock()
            && let Some(job) = jobs.get_mut(id)
        {
            append_bounded_log(&mut job.snapshot.log, bytes);
        }
    }

    /// Record how a job ended: `Some(code)` when the process exited, `None`
    /// when its result was lost. A job that already finished is left alone.
    fn finish(&self, config_path: &Path, id: &str, exit: Option<Option<i32>>) {
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        let Some(job) = jobs.get_mut(id) else {
            return;
        };
        if !matches!(job.snapshot.status, "running" | "cancelling") {
            return;
        }
        job.process = None;
        let snapshot = &mut job.snapshot;
        snapshot.completed_at_unix_seconds = Some(unix_now());
        snapshot.exit_code = exit.flatten();
        snapshot.status = if snapshot.status == "cancelling" {
            "cancelled"
        } else if exit == Some(Some(0)) {
            "succeeded"
        } else {
            "failed"
        };
        snapshot.summary = terminal_summary(
            snapshot.operation,
            snapshot.status,
            exit.is_none(),
            &snapshot.kind,
        );
        // Removing documents again needs its own approval, from the source's mark.
        snapshot.retryable =
            snapshot.status != "succeeded" && snapshot.operation != "document-removal";
        audit(config_path, snapshot, "completed");
    }
}

fn setup_url(kind: &str) -> Result<&'static str, String> {
    match kind {
        "google-drive" | "gmail" | "google-calendar" => {
            Ok("https://console.cloud.google.com/apis/credentials")
        }
        "github" => Ok("https://github.com/settings/tokens"),
        "slack" => Ok("https://api.slack.com/apps"),
        "discord" => Ok("https://discord.com/developers/applications"),
        "apple-notes" if std::env::consts::OS == "macos" => {
            Ok("x-apple.systempreferences:com.apple.preference.security?Privacy_Automation")
        }
        "apple-notes" => Err(
            "Apple Notes setup is available only on macOS; grant Automation access to Cortana in System Settings > Privacy & Security > Automation".into(),
        ),
        _ => Err("this source does not have a setup handoff".into()),
    }
}

/// Open the provider page where the user creates the credentials a source
/// needs. Only fixed URLs open; the renderer names a configured source.
pub fn open_setup(config_path: &Path, source_name: &str) -> Result<SetupOpenOutcome, String> {
    let source = settings::configured_source(config_path, source_name)?;
    let url = setup_url(&source.kind)?;
    open::that_detached(url).map_err(|error| format!("open source setup page: {error}"))?;
    let event = serde_json::json!({
        "at_unix_seconds": unix_now(),
        "event": "source.setup.opened",
        "source": &source.name,
        "kind": &source.kind,
        "project": &source.project,
        "url_origin": url::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_string)),
        "secret_values_recorded": false,
    });
    let _ = settings::append_audit_event(config_path, &event);
    Ok(SetupOpenOutcome {
        source: source.name,
        kind: source.kind,
        url,
        opened: true,
    })
}

fn prune_jobs(jobs: &mut BTreeMap<String, SourceJob>) {
    while jobs.len() >= MAX_JOBS {
        let completed = jobs
            .iter()
            .filter(|(_, job)| !matches!(job.snapshot.status, "running" | "cancelling"))
            .min_by(|(_, left), (_, right)| compare_job_order(&left.snapshot, &right.snapshot))
            .map(|(id, _)| id.clone());
        if let Some(id) = completed {
            jobs.remove(&id);
        } else {
            break;
        }
    }
}

/// Job ids include a monotonic process-local sequence after the launch time.
/// Compare that suffix numerically so jobs created within one second retain
/// their actual launch order instead of relying on lexicographic ordering.
fn compare_job_order(left: &SourceJobSnapshot, right: &SourceJobSnapshot) -> std::cmp::Ordering {
    left.started_at_unix_seconds
        .cmp(&right.started_at_unix_seconds)
        .then_with(|| match (job_sequence(&left.id), job_sequence(&right.id)) {
            (Some(left), Some(right)) => left.cmp(&right),
            _ => left.id.cmp(&right.id),
        })
        .then_with(|| left.id.cmp(&right.id))
}

fn job_sequence(id: &str) -> Option<u64> {
    id.rsplit_once('-')?.1.parse().ok()
}

fn validation_args(source: &str, sample: bool) -> Vec<String> {
    validation_args_with(source, 25, 5_242_880, 60, sample)
}

fn connection_check_args(source: &str) -> Vec<String> {
    ["check-source", source]
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn validation_args_with(
    source: &str,
    documents: usize,
    bytes: u64,
    seconds: u64,
    sample: bool,
) -> Vec<String> {
    let mut args = [
        "validate-source",
        source,
        "--max-documents",
        &documents.to_string(),
        "--max-bytes",
        &bytes.to_string(),
        "--max-seconds",
        &seconds.to_string(),
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    if sample {
        args.push("--sample".to_string());
    }
    args
}

fn sample_summary_suffix(sample: bool) -> &'static str {
    if sample {
        " A larger folder records a bounded sample that cannot authorize full-corpus sync."
    } else {
        ""
    }
}

fn authorization_args(provider: &str, source: &str) -> Vec<String> {
    let command = match provider {
        "github" => "authorize-github",
        "discord" => "authorize-discord",
        "slack" => "authorize-slack",
        _ => "authorize-google",
    };
    [command, source].into_iter().map(str::to_string).collect()
}

fn trial_sync_args(source: &str) -> Vec<String> {
    [
        "sync",
        "--source",
        source,
        "--require-validation",
        "--no-reconcile",
        "--max-documents",
        VALIDATION_MAX_DOCUMENTS,
        "--max-bytes",
        VALIDATION_MAX_BYTES,
        "--max-seconds",
        TRIAL_SYNC_MAX_SECONDS,
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// The scheduled sync of one source, with its configured budgets, plus the
/// confirmation that it may be empty.
fn emptied_removal_args(source: &str) -> Vec<String> {
    [
        "sync",
        "--source",
        source,
        "--require-validation",
        "--remove-emptied",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn initial_sync_args(source: &str, budget: InitialSyncBudget) -> Vec<String> {
    let (documents, bytes, seconds) = budget.limits();
    [
        "sync",
        "--source",
        source,
        "--require-validation",
        "--no-reconcile",
        "--max-documents",
        &documents.to_string(),
        "--max-bytes",
        &bytes.to_string(),
        "--max-seconds",
        &seconds.to_string(),
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn initial_sync_summary(budget: InitialSyncBudget) -> String {
    let (documents, bytes, seconds) = budget.limits();
    format!(
        "Guarded initial sync may index up to {documents} documents or {} MiB for at most {} minutes. Reconciliation is disabled.",
        bytes / (1024 * 1024),
        seconds / 60
    )
}

fn prune_plans(plans: &mut BTreeMap<String, PendingPlan>) {
    let cutoff = unix_now().saturating_sub(PLAN_TTL_SECONDS);
    plans.retain(|_, plan| plan.created_at >= cutoff);
    while plans.len() > MAX_PENDING_PLANS {
        let oldest = plans
            .iter()
            .min_by_key(|(_, plan)| plan.created_at)
            .map(|(id, _)| id.clone());
        if let Some(id) = oldest {
            plans.remove(&id);
        } else {
            break;
        }
    }
}

fn validate_plan_id(id: &str) -> Result<(), String> {
    if id.len() > 96
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err("initial sync plan id is invalid".into());
    }
    Ok(())
}

/// Read-only hint about whether the latest validation record for a source
/// covers the selected budget and whether that validation was complete. The
/// sidecar remains the authoritative gate via `--require-validation`; this
/// only drives Desktop plan messaging. A bounded sample that meets the budget
/// still covers a non-reconciling initial sync (which never deletes records),
/// so coverage does not depend on completeness; the completeness marker is
/// surfaced separately so the UI can warn that full-corpus sync stays blocked.
fn validation_coverage_at(
    data_dir: &Path,
    source_name: &str,
    budget: InitialSyncBudget,
) -> Result<(Option<bool>, Option<bool>), String> {
    let path = data_dir.join("source-validations.json");
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "refusing to read symlinked file {}",
                    path.display()
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((None, None));
        }
        Err(error) => return Err(format!("inspect source validation state: {error}")),
    }
    let file = open_validation_state(&path)?;
    let mut bytes = Vec::new();
    file.take(MAX_VALIDATION_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read source validation state: {error}"))?;
    if bytes.len() as u64 > MAX_VALIDATION_STATE_BYTES {
        return Err("source validation state exceeds the 1 MiB Desktop read limit".into());
    }
    let root: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid source validation state: {error}"))?;
    let Some(record) = root
        .get("sources")
        .and_then(Value::as_object)
        .and_then(|sources| sources.get(source_name))
    else {
        return Ok((None, None));
    };
    let (Some(status), Some(max_documents), Some(max_bytes), Some(max_seconds)) = (
        record.get("status").and_then(Value::as_str),
        record.get("max_documents").and_then(Value::as_u64),
        record.get("max_bytes").and_then(Value::as_u64),
        record.get("max_seconds").and_then(Value::as_u64),
    ) else {
        // A record that omits any coverage field cannot be proven to cover the
        // budget; treat it as unknown so the UI asks for a fresh validation.
        return Ok((None, None));
    };
    let (documents, bytes, seconds) = budget.limits();
    let covers = status == "succeeded"
        && max_documents >= documents as u64
        && max_bytes >= bytes
        && max_seconds >= seconds;
    Ok((
        Some(covers),
        record.get("complete").and_then(Value::as_bool),
    ))
}

fn validation_covers_budget_at(
    data_dir: &Path,
    source_name: &str,
    budget: InitialSyncBudget,
) -> Result<Option<bool>, String> {
    Ok(validation_coverage_at(data_dir, source_name, budget)?.0)
}

fn open_validation_state(path: &Path) -> Result<fs::File, String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("open source validation state: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("inspect source validation state: {error}"))?;
    if !metadata.is_file() {
        return Err("source validation state is not a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err("source validation state is not owned by the current user".into());
        }
        if metadata.nlink() != 1 {
            return Err("source validation state has multiple hard links".into());
        }
    }
    Ok(file)
}

fn terminal_summary(operation: &str, status: &str, disconnected: bool, kind: &str) -> String {
    match (operation, status, disconnected) {
        ("connection-check", "succeeded", _) => {
            "Connection check passed. No documents were indexed or recorded as validation coverage.".into()
        }
        ("connection-check", "cancelled", _) => {
            "Connection check was cancelled. No documents were indexed or recorded as validation coverage.".into()
        }
        ("connection-check", _, true) => {
            "Connection check ended without a process result. No documents were indexed or recorded as validation coverage.".into()
        }
        ("connection-check", _, false) => {
            "Connection check failed. No documents were indexed or recorded as validation coverage.".into()
        }
        ("trial-sync", "succeeded", _) => {
            "Guarded trial sync completed without deletion reconciliation.".into()
        }
        ("trial-sync", "cancelled", _) => {
            "Guarded trial sync was cancelled. Committed batches remain indexed; reconciliation did not run.".into()
        }
        ("trial-sync", _, true) => {
            "Guarded trial sync ended without a process result; reconciliation did not run.".into()
        }
        ("trial-sync", _, false) => {
            "Guarded trial sync failed; deletion reconciliation did not run.".into()
        }
        ("initial-sync", "succeeded", _) => {
            "Guarded initial sync completed within its selected budget without deletion reconciliation.".into()
        }
        ("initial-sync", "cancelled", _) => {
            "Guarded initial sync was cancelled. Committed batches remain indexed; reconciliation did not run.".into()
        }
        ("initial-sync", _, true) => {
            "Guarded initial sync ended without a process result; reconciliation did not run.".into()
        }
        ("initial-sync", _, false) => {
            "Guarded initial sync failed; deletion reconciliation did not run.".into()
        }
        ("document-removal", "succeeded", _) => {
            "Checked the source again. Its documents were removed only if it was still empty.".into()
        }
        ("document-removal", "cancelled", _) => {
            "Removing the source's documents was cancelled.".into()
        }
        ("document-removal", _, _) => {
            "The source could not be checked again, so its documents were not removed.".into()
        }
        ("authorization", "succeeded", _) => match kind {
            "discord" => {
                "Discord Desktop RPC authorization completed and the access token was stored privately.".into()
            }
            "github" => {
                "GitHub authorization completed and the token was stored privately.".into()
            }
            "slack" => {
                "Slack authorization completed and the user token was stored privately.".into()
            }
            _ => "Google authorization completed and the token was stored privately.".into(),
        },
        ("authorization", "cancelled", _) => match kind {
            "discord" => "Discord authorization was cancelled.".into(),
            "github" => "GitHub authorization was cancelled.".into(),
            "slack" => "Slack authorization was cancelled.".into(),
            _ => "Google authorization was cancelled.".into(),
        },
        ("authorization", _, true) => match kind {
            "discord" => "Discord authorization ended without a process result.".into(),
            "github" => "GitHub authorization ended without a process result.".into(),
            "slack" => "Slack authorization ended without a process result.".into(),
            _ => "Google authorization ended without a process result.".into(),
        },
        ("authorization", _, false) => match kind {
            "discord" => "Discord authorization failed.".into(),
            "github" => "GitHub authorization failed.".into(),
            "slack" => "Slack authorization failed.".into(),
            _ => "Google authorization failed.".into(),
        },
        (_, "succeeded", _) => "Source validation passed. No documents were indexed.".into(),
        (_, "cancelled", _) => "Source validation was cancelled. No documents were indexed.".into(),
        (_, _, true) => {
            "Source validation ended without a process result. No documents were indexed.".into()
        }
        _ => "Source validation failed. No documents were indexed.".into(),
    }
}

fn validate_job_id(id: &str) -> Result<(), String> {
    if id.len() > 96
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err("source validation job id is invalid".into());
    }
    Ok(())
}

/// The bytes of one stream that end on a whole UTF-8 character: what an
/// earlier read left in `pending`, then `bytes`. A character cut off by the end
/// of this read stays in `pending` for the next one.
fn whole_characters(pending: &mut Vec<u8>, bytes: Vec<u8>) -> Vec<u8> {
    pending.extend(bytes);
    let start = pending
        .iter()
        .rposition(|byte| byte & 0b1100_0000 != 0b1000_0000)
        .unwrap_or(0);
    let expected = match pending.get(start) {
        Some(0xC2..=0xDF) => 2,
        Some(0xE0..=0xEF) => 3,
        Some(0xF0..=0xF4) => 4,
        _ => 1,
    };
    let end = if pending.len() - start < expected {
        start
    } else {
        pending.len()
    };
    let rest = pending.split_off(end);
    std::mem::replace(pending, rest)
}

/// Append one output chunk to the job log, keeping the most recent
/// [`MAX_LOG_BYTES`]: the end of a failing run is what explains it. Chunks are
/// pipe reads that can split a line at any character, so they are joined as-is, with
/// control characters other than newline and tab removed.
fn append_bounded_log(log: &mut String, bytes: &[u8]) {
    log.extend(String::from_utf8_lossy(bytes).chars().filter(|character| {
        *character == '\n'
            || *character == '\t'
            || (!character.is_control() && *character != '\u{1b}')
    }));
    if log.len() > MAX_LOG_BYTES {
        let mut start = log.len() - MAX_LOG_BYTES;
        while !log.is_char_boundary(start) {
            start += 1;
        }
        log.drain(..start);
    }
}

fn audit(config_path: &Path, snapshot: &SourceJobSnapshot, phase: &str) {
    let event = audit_event_json(snapshot, phase);
    let _ = settings::append_audit_event(config_path, &event);
}

fn audit_event_json(snapshot: &SourceJobSnapshot, phase: &str) -> serde_json::Value {
    let mut event = serde_json::json!({
        "at_unix_seconds": unix_now(),
        "event": format!("source.{}.{phase}", snapshot.operation),
        "job_id": snapshot.id,
        "source": snapshot.source,
        "kind": snapshot.kind,
        "project": snapshot.project,
        "acl": snapshot.acl,
        "status": snapshot.status,
        "exit_code": snapshot.exit_code,
        "writes_indexed_data": snapshot.writes_indexed_data,
        "source_content_recorded": false,
        "secret_values_recorded": false,
    });
    if let Some(budget) = &snapshot.budget {
        event["budget"] = serde_json::Value::String(budget.clone());
    }
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::test_support;

    fn snapshot_for(id: &str, started_at_unix_seconds: u64) -> SourceJobSnapshot {
        SourceJobSnapshot {
            id: id.into(),
            operation: "validation",
            source: "work-code".into(),
            kind: "filesystem".into(),
            project: "work".into(),
            acl: vec!["work".into()],
            status: "succeeded",
            summary: "done".into(),
            log: String::new(),
            started_at_unix_seconds,
            completed_at_unix_seconds: Some(started_at_unix_seconds + 1),
            exit_code: Some(0),
            retryable: false,
            writes_indexed_data: false,
            budget: None,
        }
    }

    #[test]
    fn job_ids_are_narrowly_validated() {
        assert!(validate_job_id("source-123-4").is_ok());
        assert!(validate_job_id("../source").is_err());
        assert!(validate_job_id(&"x".repeat(97)).is_err());
    }

    #[test]
    fn snapshots_return_newest_bounded_history_first() {
        let state = SourceJobs::default();
        let mut jobs = state.jobs.lock().expect("job state");
        for index in 0..(MAX_JOBS + 3) {
            let id = format!("source-{index}");
            let snapshot = snapshot_for(&id, index as u64);
            jobs.insert(
                id,
                SourceJob {
                    snapshot,
                    process: None,
                },
            );
        }
        drop(jobs);

        let snapshots = state.snapshots().expect("snapshots");
        assert_eq!(snapshots.len(), MAX_JOBS);
        assert_eq!(
            snapshots.first().map(|item| item.id.as_str()),
            Some("source-22")
        );
        assert_eq!(
            snapshots.last().map(|item| item.id.as_str()),
            Some("source-3")
        );
    }

    #[test]
    fn snapshots_order_same_second_jobs_by_numeric_sequence() {
        let state = SourceJobs::default();
        let mut jobs = state.jobs.lock().expect("job state");
        for id in ["source-1785000000-9", "source-1785000000-10"] {
            let snapshot = snapshot_for(id, 1_785_000_000);
            jobs.insert(
                id.into(),
                SourceJob {
                    snapshot,
                    process: None,
                },
            );
        }
        drop(jobs);

        let snapshots = state.snapshots().expect("snapshots");
        assert_eq!(
            snapshots
                .iter()
                .map(|snapshot| snapshot.id.as_str())
                .collect::<Vec<_>>(),
            vec!["source-1785000000-10", "source-1785000000-9"]
        );
    }

    #[test]
    fn finishing_maps_exits_and_lost_results_once() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config = temp.path().join("config.toml");
        let state = SourceJobs::default();
        let insert = |id: &str, status: &'static str| {
            let mut snapshot = snapshot_for(id, 1_785_000_000);
            snapshot.status = status;
            snapshot.exit_code = None;
            snapshot.completed_at_unix_seconds = None;
            state.jobs.lock().expect("job state").insert(
                id.into(),
                SourceJob {
                    snapshot,
                    process: None,
                },
            );
        };
        insert("source-1-1", "running");
        insert("source-1-2", "running");
        insert("source-1-3", "cancelling");
        insert("source-1-4", "running");
        state.finish(&config, "source-1-1", Some(Some(0)));
        state.finish(&config, "source-1-2", Some(Some(3)));
        state.finish(&config, "source-1-3", Some(None));
        state.finish(&config, "source-1-4", None);
        let status = |id: &str| state.status(id).expect("snapshot");
        assert_eq!(status("source-1-1").status, "succeeded");
        assert!(!status("source-1-1").retryable);
        assert_eq!(status("source-1-2").status, "failed");
        assert_eq!(status("source-1-2").exit_code, Some(3));
        assert_eq!(status("source-1-3").status, "cancelled");
        assert_eq!(status("source-1-4").status, "failed");
        assert!(
            status("source-1-4")
                .summary
                .contains("ended without a process result")
        );
        // A late result never rewrites a finished job.
        state.finish(&config, "source-1-2", Some(Some(0)));
        assert_eq!(status("source-1-2").status, "failed");
        let audit =
            std::fs::read_to_string(temp.path().join("desktop-audit.jsonl")).expect("audit log");
        assert_eq!(audit.lines().count(), 4, "{audit}");
    }

    #[test]
    fn logs_are_sanitized_and_bounded() {
        let mut log = String::new();
        append_bounded_log(&mut log, b"hello\x1b[31m\0world");
        assert_eq!(log, "hello[31mworld");
        append_bounded_log(&mut log, &vec![b'x'; MAX_LOG_BYTES * 2]);
        assert!(log.len() <= MAX_LOG_BYTES);
    }

    #[test]
    fn logs_keep_the_tail_and_join_split_chunks() {
        let mut log = String::new();
        append_bounded_log(&mut log, b"progress 4");
        append_bounded_log(&mut log, b"2%\nnext line\n");
        assert_eq!(log, "progress 42%\nnext line\n");
        append_bounded_log(&mut log, &vec![b'x'; MAX_LOG_BYTES]);
        append_bounded_log(&mut log, "\u{e9}rror: final cause".as_bytes());
        assert!(log.len() <= MAX_LOG_BYTES);
        assert!(
            log.ends_with("\u{e9}rror: final cause"),
            "the newest output is kept"
        );
        assert!(!log.contains("progress"), "the oldest output is dropped");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn job_logs_keep_characters_split_between_reads() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config = temp.path().join("config.toml");
        std::fs::write(
            &config,
            "[[sources]]\nname = \"notes\"\nkind = \"filesystem\"\nroot = \"/tmp/notes\"\n",
        )
        .expect("config");
        let script = temp.path().join("cortana");
        // The pause splits the two bytes of \u{e9} across two pipe reads.
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf 'read r\\303'\nsleep 0.3\nprintf '\\251sum\\303\\251.md\\n'\n",
        )
        .expect("script");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        }
        let jobs = SourceJobs::default();
        let started = jobs
            .start_validation(&CortanaCli::new(&script), &config, "notes", None)
            .expect("start");
        let finished = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snapshot = jobs.status(&started.id).expect("snapshot");
                if snapshot.status != "running" {
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("job finished");
        assert_eq!(finished.log, "read r\u{e9}sum\u{e9}.md\n");
    }

    #[test]
    fn validation_command_has_fixed_read_only_limits() {
        assert_eq!(
            validation_args("personal-drive", false),
            [
                "validate-source",
                "personal-drive",
                "--max-documents",
                "25",
                "--max-bytes",
                "5242880",
                "--max-seconds",
                "60",
            ]
        );
        assert_eq!(
            validation_args("work-code", true),
            [
                "validate-source",
                "work-code",
                "--max-documents",
                "25",
                "--max-bytes",
                "5242880",
                "--max-seconds",
                "60",
                "--sample",
            ]
        );
        assert!(sample_summary_suffix(false).is_empty());
        assert!(sample_summary_suffix(true).contains("bounded sample"));
        assert!(sample_summary_suffix(true).contains("full-corpus sync"));
    }

    #[test]
    fn connection_check_command_only_names_the_configured_source() {
        assert_eq!(
            connection_check_args("personal-drive"),
            ["check-source", "personal-drive"]
        );
    }

    #[test]
    fn authorization_command_accepts_only_the_configured_source_name() {
        assert_eq!(
            authorization_args("google", "personal-drive"),
            ["authorize-google", "personal-drive"]
        );
        assert_eq!(
            authorization_args("github", "work-github"),
            ["authorize-github", "work-github"]
        );
        assert_eq!(
            authorization_args("discord", "community-discord"),
            ["authorize-discord", "community-discord"]
        );
        assert_eq!(
            authorization_args("slack", "team-slack"),
            ["authorize-slack", "team-slack"]
        );
    }

    #[test]
    fn apple_notes_setup_targets_macos_automation_privacy() {
        if std::env::consts::OS == "macos" {
            assert_eq!(
                setup_url("apple-notes").expect("Apple Notes setup URL"),
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation"
            );
        } else {
            let error = setup_url("apple-notes").expect_err("Apple Notes is macOS-only");
            assert!(error.contains("available only on macOS"));
        }
    }

    #[test]
    fn unsupported_source_setup_fails_closed() {
        let error = setup_url("filesystem").expect_err("filesystem has no setup handoff");
        assert!(error.contains("does not have a setup handoff"));
    }

    #[test]
    fn trial_sync_is_validation_gated_bounded_and_never_reconciles() {
        assert_eq!(
            trial_sync_args("personal-drive"),
            [
                "sync",
                "--source",
                "personal-drive",
                "--require-validation",
                "--no-reconcile",
                "--max-documents",
                "25",
                "--max-bytes",
                "5242880",
                "--max-seconds",
                "300",
            ]
        );
    }

    #[test]
    fn initial_sync_budgets_are_fixed_and_never_escalate() {
        assert_eq!(InitialSyncBudget::Small.limits(), (100, 26_214_400, 900));
        assert_eq!(InitialSyncBudget::Medium.limits(), (500, 67_108_864, 1_800));
        assert_eq!(
            InitialSyncBudget::Large.limits(),
            (2_000, 134_217_728, 3_600)
        );
        assert_eq!(InitialSyncBudget::Small.as_str(), "small");
        assert_eq!(InitialSyncBudget::Medium.as_str(), "medium");
        assert_eq!(InitialSyncBudget::Large.as_str(), "large");
    }

    #[test]
    fn initial_sync_budget_enum_rejects_unbounded_or_unknown_values() {
        for tier in ["small", "medium", "large"] {
            assert!(serde_json::from_str::<InitialSyncBudget>(&format!("\"{tier}\"")).is_ok());
        }
        for unknown in [
            "huge",
            "1000000000",
            "--max-documents",
            "\"small\"; drop",
            "",
        ] {
            assert!(
                serde_json::from_str::<InitialSyncBudget>(&format!("\"{unknown}\"")).is_err(),
                "budget {unknown:?} must be rejected"
            );
        }
        assert!(serde_json::from_str::<InitialSyncBudget>("\"small\",\"medium\"").is_err());
        assert!(serde_json::from_str::<InitialSyncOperation>("\"plan\"").is_ok());
        assert!(serde_json::from_str::<InitialSyncOperation>("\"execute\"").is_ok());
        assert!(serde_json::from_str::<InitialSyncOperation>("\"plan-and-run\"").is_err());
    }

    #[test]
    fn emptied_removal_runs_one_validation_gated_sync_that_may_remove() {
        assert_eq!(
            emptied_removal_args("work-notes"),
            [
                "sync",
                "--source",
                "work-notes",
                "--require-validation",
                "--remove-emptied",
            ]
        );
    }

    #[test]
    fn initial_sync_command_is_validation_gated_bounded_and_never_reconciles() {
        assert_eq!(
            initial_sync_args("personal-drive", InitialSyncBudget::Small),
            [
                "sync",
                "--source",
                "personal-drive",
                "--require-validation",
                "--no-reconcile",
                "--max-documents",
                "100",
                "--max-bytes",
                "26214400",
                "--max-seconds",
                "900",
            ]
        );
        assert_eq!(
            initial_sync_args("personal-drive", InitialSyncBudget::Medium),
            [
                "sync",
                "--source",
                "personal-drive",
                "--require-validation",
                "--no-reconcile",
                "--max-documents",
                "500",
                "--max-bytes",
                "67108864",
                "--max-seconds",
                "1800",
            ]
        );
        assert_eq!(
            initial_sync_args("personal-drive", InitialSyncBudget::Large),
            [
                "sync",
                "--source",
                "personal-drive",
                "--require-validation",
                "--no-reconcile",
                "--max-documents",
                "2000",
                "--max-bytes",
                "134217728",
                "--max-seconds",
                "3600",
            ]
        );
    }

    #[test]
    fn budget_scoped_validation_uses_the_selected_limits_and_legacy_stays_fixed() {
        assert_eq!(
            validation_args_with("mail", 100, 26_214_400, 900, false),
            [
                "validate-source",
                "mail",
                "--max-documents",
                "100",
                "--max-bytes",
                "26214400",
                "--max-seconds",
                "900",
            ]
        );
        assert_eq!(
            validation_args_with("work-code", 100, 26_214_400, 900, true),
            [
                "validate-source",
                "work-code",
                "--max-documents",
                "100",
                "--max-bytes",
                "26214400",
                "--max-seconds",
                "900",
                "--sample",
            ]
        );
        assert_eq!(
            validation_args("mail", false),
            [
                "validate-source",
                "mail",
                "--max-documents",
                "25",
                "--max-bytes",
                "5242880",
                "--max-seconds",
                "60",
            ]
        );
        assert!(
            initial_sync_summary(InitialSyncBudget::Small)
                .contains("100 documents or 25 MiB for at most 15 minutes")
        );
    }

    fn test_source(name: &str, enabled: bool) -> settings::SourceSettings {
        settings::SourceSettings {
            name: name.into(),
            kind: "filesystem".into(),
            enabled,
            project: "work".into(),
            root: Some("/Users/example/docs".into()),
            source: None,
            channels: Vec::new(),
            folders: Vec::new(),
            exclude_folders: Vec::new(),
            repositories: Vec::new(),
            servers: Vec::new(),
            teams: Vec::new(),
            team_names: Vec::new(),
            communities: Vec::new(),
            community_names: Vec::new(),
            token_env: None,
            token_path: None,
            oauth_client_path: None,
            query: None,
            labels: Vec::new(),
            max_content_chars: None,
            permission_acl: false,
            urls: Vec::new(),
            allowed_domains: Vec::new(),
            max_documents: None,
            max_bytes: None,
            max_duration_seconds: None,
            exclude: Vec::new(),
            acl: Vec::new(),
            editable: true,
        }
    }

    fn covered_validation_state(data_dir: &std::path::Path, source: &str) {
        std::fs::create_dir_all(data_dir).expect("data directory");
        let path = data_dir.join("source-validations.json");
        let mut root = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .unwrap_or_else(|| serde_json::json!({ "sources": {} }));
        root["sources"][source] = serde_json::json!({
            "status": "succeeded",
            "max_documents": 500,
            "max_bytes": 67108864,
            "max_seconds": 1800,
        });
        std::fs::write(&path, serde_json::to_vec(&root).expect("validation state"))
            .expect("write validation state");
    }

    #[test]
    fn initial_sync_plan_reports_validation_coverage_without_reading_credentials() {
        let temp = tempfile::tempdir().expect("temp directory");
        let state = SourceJobs::default();
        let plan = state
            .build_initial_sync_plan(
                &temp.path().join("config.toml"),
                &test_source("work-code", true),
                InitialSyncBudget::Medium,
                temp.path(),
            )
            .expect("plan");
        assert_eq!(plan.source, "work-code");
        assert!(plan.enabled);
        assert_eq!(plan.budget_documents, 500);
        assert_eq!(plan.budget_bytes, 67_108_864);
        assert_eq!(plan.budget_seconds, 1_800);
        assert!(plan.writes_indexed_data);
        assert!(plan.requires_validation);
        assert_eq!(plan.validation_covers_budget, None);
        assert_eq!(plan.validation_complete, None);
        assert!(plan.acl.is_empty());
        assert!(plan.plan_id.starts_with("plan-"));

        covered_validation_state(temp.path(), "work-code");
        let plan = state
            .build_initial_sync_plan(
                &temp.path().join("config.toml"),
                &test_source("work-code", true),
                InitialSyncBudget::Small,
                temp.path(),
            )
            .expect("covered plan");
        assert_eq!(plan.validation_covers_budget, Some(true));
        assert_eq!(plan.validation_complete, None);
    }

    #[test]
    fn initial_sync_execution_requires_plan_confirmation_and_matching_budget() {
        let temp = tempfile::tempdir().expect("temp directory");
        let state = SourceJobs::default();
        let source = test_source("work-code", true);

        let error = state
            .confirm_initial_sync_execution(
                &source,
                InitialSyncBudget::Small,
                "plan-1-1",
                false,
                temp.path(),
            )
            .expect_err("unconfirmed execution must fail");
        assert!(error.contains("explicit plan confirmation"));

        covered_validation_state(temp.path(), "work-code");
        covered_validation_state(temp.path(), "other-code");
        let error = state
            .confirm_initial_sync_execution(
                &source,
                InitialSyncBudget::Small,
                "plan-1-1",
                true,
                temp.path(),
            )
            .expect_err("execution without a pending plan must fail");
        assert!(error.contains("plan was not found"));

        let plan = state
            .build_initial_sync_plan(
                &temp.path().join("config.toml"),
                &source,
                InitialSyncBudget::Small,
                temp.path(),
            )
            .expect("plan");
        let error = state
            .confirm_initial_sync_execution(
                &source,
                InitialSyncBudget::Medium,
                &plan.plan_id,
                true,
                temp.path(),
            )
            .expect_err("budget mismatch must fail");
        assert!(error.contains("does not match this source and budget"));

        let error = state
            .confirm_initial_sync_execution(
                &test_source("other-code", true),
                InitialSyncBudget::Small,
                &plan.plan_id,
                true,
                temp.path(),
            )
            .expect_err("source mismatch must fail");
        assert!(error.contains("does not match this source and budget"));

        state
            .confirm_initial_sync_execution(
                &source,
                InitialSyncBudget::Small,
                &plan.plan_id,
                true,
                temp.path(),
            )
            .expect("matching plan and approval must pass");
        // Confirmation alone must not consume the plan: a transient start
        // failure must not burn the token.
        state
            .confirm_initial_sync_execution(
                &source,
                InitialSyncBudget::Small,
                &plan.plan_id,
                true,
                temp.path(),
            )
            .expect("a passing confirmation keeps the plan pending");
        // Consumption happens only once the job actually started.
        state.consume_initial_sync_plan(&plan.plan_id);
        let error = state
            .confirm_initial_sync_execution(
                &source,
                InitialSyncBudget::Small,
                &plan.plan_id,
                true,
                temp.path(),
            )
            .expect_err("a consumed plan must not be reusable");
        assert!(error.contains("plan was not found"));

        let disabled = settings::SourceSettings {
            enabled: false,
            ..source
        };
        let plan = state
            .build_initial_sync_plan(
                &temp.path().join("config.toml"),
                &disabled,
                InitialSyncBudget::Small,
                temp.path(),
            )
            .expect("disabled plan");
        let error = state
            .confirm_initial_sync_execution(
                &disabled,
                InitialSyncBudget::Small,
                &plan.plan_id,
                true,
                temp.path(),
            )
            .expect_err("disabled sources must fail execution");
        assert!(error.contains("save and enable this source"));
    }

    #[test]
    fn initial_sync_coverage_requires_seconds_at_least_the_budget() {
        let temp = tempfile::tempdir().expect("temp directory");
        let state_path = temp.path().join("source-validations.json");
        let write_record = |record: serde_json::Value| {
            std::fs::write(
                &state_path,
                serde_json::to_vec(&serde_json::json!({ "sources": { "work-code": record } }))
                    .expect("serialize state"),
            )
            .expect("write state")
        };

        // A record whose time budget is smaller than the selected tier never
        // covers it, even when document and byte limits would.
        write_record(serde_json::json!({
            "status": "succeeded",
            "max_documents": 500,
            "max_bytes": 67108864,
            "max_seconds": 60,
        }));
        assert_eq!(
            validation_covers_budget_at(temp.path(), "work-code", InitialSyncBudget::Small),
            Ok(Some(false))
        );

        // A record that omits max_seconds cannot prove time coverage.
        write_record(serde_json::json!({
            "status": "succeeded",
            "max_documents": 500,
            "max_bytes": 67108864,
        }));
        assert_eq!(
            validation_covers_budget_at(temp.path(), "work-code", InitialSyncBudget::Small),
            Ok(None)
        );

        // Sufficient time coverage still requires every limit to fit.
        write_record(serde_json::json!({
            "status": "succeeded",
            "max_documents": 500,
            "max_bytes": 67108864,
            "max_seconds": 1800,
        }));
        assert_eq!(
            validation_covers_budget_at(temp.path(), "work-code", InitialSyncBudget::Medium),
            Ok(Some(true))
        );
        assert_eq!(
            validation_covers_budget_at(temp.path(), "work-code", InitialSyncBudget::Large),
            Ok(Some(false))
        );
    }

    #[test]
    fn sampled_validation_still_covers_a_non_reconciling_initial_sync_budget() {
        let temp = tempfile::tempdir().expect("temp directory");
        let state = SourceJobs::default();
        std::fs::write(
            temp.path().join("source-validations.json"),
            serde_json::to_vec(&serde_json::json!({
                "sources": {
                    "work-code": {
                        "status": "succeeded",
                        "max_documents": 500,
                        "max_bytes": 67108864,
                        "max_seconds": 1800,
                        "complete": false,
                    }
                }
            }))
            .expect("serialize state"),
        )
        .expect("write state");

        // A bounded sample meeting the tier limits covers the non-reconciling
        // initial sync, and the completeness marker is surfaced for messaging
        // so the UI can warn that full-corpus sync stays blocked.
        assert_eq!(
            validation_coverage_at(temp.path(), "work-code", InitialSyncBudget::Medium),
            Ok((Some(true), Some(false)))
        );
        let plan = state
            .build_initial_sync_plan(
                &temp.path().join("config.toml"),
                &test_source("work-code", true),
                InitialSyncBudget::Medium,
                temp.path(),
            )
            .expect("plan");
        assert_eq!(plan.validation_covers_budget, Some(true));
        assert_eq!(plan.validation_complete, Some(false));

        // A complete record at the same limits covers and is marked complete.
        std::fs::write(
            temp.path().join("source-validations.json"),
            serde_json::to_vec(&serde_json::json!({
                "sources": {
                    "work-code": {
                        "status": "succeeded",
                        "max_documents": 500,
                        "max_bytes": 67108864,
                        "max_seconds": 1800,
                        "complete": true,
                    }
                }
            }))
            .expect("serialize state"),
        )
        .expect("write state");
        assert_eq!(
            validation_coverage_at(temp.path(), "work-code", InitialSyncBudget::Medium),
            Ok((Some(true), Some(true)))
        );
    }

    #[test]
    fn initial_sync_plan_guard_rejects_unsafe_plan_ids_and_missing_coverage() {
        assert!(validate_plan_id("plan-123-4").is_ok());
        assert!(validate_plan_id("../plan").is_err());
        assert!(validate_plan_id(&"p".repeat(97)).is_err());

        let temp = tempfile::tempdir().expect("temp directory");
        let state = SourceJobs::default();
        let source = test_source("work-code", true);
        let plan = state
            .build_initial_sync_plan(
                &temp.path().join("config.toml"),
                &source,
                InitialSyncBudget::Large,
                temp.path(),
            )
            .expect("plan");
        let error = state
            .confirm_initial_sync_execution(
                &source,
                InitialSyncBudget::Large,
                &plan.plan_id,
                true,
                temp.path(),
            )
            .expect_err("missing validation coverage must fail");
        assert!(error.contains("validate with this budget first"));

        covered_validation_state(temp.path(), "work-code");
        let mut record = serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(temp.path().join("source-validations.json")).expect("state"),
        )
        .expect("state json");
        record["sources"]["work-code"]["status"] = serde_json::json!("failed");
        std::fs::write(
            temp.path().join("source-validations.json"),
            serde_json::to_vec(&record).expect("state"),
        )
        .expect("write state");
        assert_eq!(
            validation_covers_budget_at(temp.path(), "work-code", InitialSyncBudget::Large),
            Ok(Some(false))
        );
    }

    #[test]
    fn validation_coverage_refuses_symlinked_or_oversized_state() {
        let temp = tempfile::tempdir().expect("temp directory");
        assert_eq!(
            validation_covers_budget_at(temp.path(), "work-code", InitialSyncBudget::Small),
            Ok(None)
        );
        std::fs::write(
            temp.path().join("source-validations.json"),
            vec![b'x'; MAX_VALIDATION_STATE_BYTES as usize + 1],
        )
        .expect("oversized state");
        assert!(
            validation_covers_budget_at(temp.path(), "work-code", InitialSyncBudget::Small)
                .expect_err("oversized state must fail")
                .contains("1 MiB Desktop read limit")
        );
        std::fs::remove_file(temp.path().join("source-validations.json")).expect("remove state");
        #[cfg(unix)]
        {
            let link = temp.path().join("source-validations.json");
            std::os::unix::fs::symlink(temp.path().join("secrets.env"), &link)
                .expect("symlink state");
            assert!(
                validation_covers_budget_at(temp.path(), "work-code", InitialSyncBudget::Small)
                    .expect_err("symlinked state must fail")
                    .contains("symlinked file")
            );
        }
    }

    #[test]
    fn initial_sync_terminal_summaries_cover_cancellation_and_disconnects() {
        assert!(
            terminal_summary("connection-check", "succeeded", false, "google-drive")
                .contains("Connection check passed")
        );
        assert!(
            terminal_summary("connection-check", "failed", false, "google-drive")
                .contains("validation coverage")
        );
        assert!(
            terminal_summary("initial-sync", "succeeded", false, "filesystem")
                .contains("without deletion reconciliation")
        );
        assert!(
            terminal_summary("initial-sync", "cancelled", false, "filesystem")
                .contains("Committed batches remain indexed")
        );
        assert!(
            terminal_summary("initial-sync", "failed", true, "filesystem")
                .contains("ended without a process result")
        );
        assert!(
            terminal_summary("initial-sync", "failed", false, "filesystem")
                .contains("reconciliation did not run")
        );
        assert!(
            terminal_summary("trial-sync", "cancelled", false, "filesystem")
                .contains("Committed batches remain indexed")
        );
    }

    #[test]
    fn discord_payload_validation_enforces_guild_and_channel_bounds() {
        let guild = || {
            serde_json::json!({
                "id": "175928847299117063",
                "name": "Engineering",
                "channels": [{"id": "175928847299117064", "name": "release", "kind": "text"}],
                "truncated": false,
            })
        };
        let mut guilds = Vec::new();
        for _ in 0..=MAX_DISCORD_GUILDS {
            guilds.push(guild());
        }
        let oversized = serde_json::json!({ "guilds": guilds, "truncated": true });
        assert!(
            validate_discord_channels_payload(&oversized)
                .expect_err("too many guilds must fail")
                .contains("too many guilds")
        );

        let mut channels = Vec::new();
        for _ in 0..=MAX_DISCORD_CHANNELS_PER_GUILD {
            channels.push(
                serde_json::json!({"id": "175928847299117064", "name": "release", "kind": "text"}),
            );
        }
        let oversized = serde_json::json!({
            "guilds": [{"id": "175928847299117063", "name": "Engineering", "channels": channels, "truncated": true}],
            "truncated": false,
        });
        assert!(
            validate_discord_channels_payload(&oversized)
                .expect_err("too many channels must fail")
                .contains("too many channels")
        );

        assert!(
            validate_discord_channels_payload(&serde_json::json!({
                "guilds": [guild()],
                "truncated": false,
            }))
            .is_ok()
        );
    }

    #[test]
    fn discord_payload_validation_rejects_unsafe_ids_names_and_kinds() {
        let valid = serde_json::json!({
            "id": "175928847299117063",
            "name": "Engineering",
            "channels": [],
            "truncated": false,
        });
        for (field, value) in [
            ("id", serde_json::json!("not-a-snowflake")),
            ("id", serde_json::json!("0")),
            ("id", serde_json::json!("")),
            ("name", serde_json::json!("\u{0}Engineering")),
            ("name", serde_json::json!("   ")),
            (
                "name",
                serde_json::json!("x".repeat(MAX_DISCORD_NAME_CHARS + 1)),
            ),
        ] {
            let mut guild = valid.clone();
            guild[field] = value;
            let payload = serde_json::json!({"guilds": [guild], "truncated": false});
            assert!(
                validate_discord_channels_payload(&payload).is_err(),
                "{field} payload must be rejected"
            );
        }

        let mut channel =
            serde_json::json!({"id": "175928847299117064", "name": "release", "kind": "text"});
        channel["kind"] = serde_json::json!("text; drop");
        let payload = serde_json::json!({
            "guilds": [{"id": "175928847299117063", "name": "Engineering", "channels": [channel], "truncated": false}],
            "truncated": false,
        });
        assert!(
            validate_discord_channels_payload(&payload)
                .expect_err("unsafe kind must fail")
                .contains("unsafe channel kind")
        );
    }

    #[test]
    fn discord_snowflake_and_name_validation_is_narrow() {
        assert!(validate_discord_snowflake("175928847299117063").is_ok());
        assert!(validate_discord_snowflake("18446744073709551615").is_ok());
        for invalid in ["", "0", "abc", "12.5", "-1", " 123", "18446744073709551616"] {
            assert!(validate_discord_snowflake(invalid).is_err(), "{invalid:?}");
        }
        assert!(validate_discord_name("Engineering", "guild").is_ok());
        assert!(validate_discord_name("release-notes", "channel").is_ok());
        assert!(validate_discord_name("\u{0}Engineering", "guild").is_err());
        assert!(validate_discord_name("   ", "guild").is_err());
        assert!(validate_discord_name(&"x".repeat(101), "guild").is_err());
    }

    #[test]
    fn discord_server_payload_validation_enforces_guild_bounds() {
        let guild = || serde_json::json!({ "id": "175928847299117063", "name": "Engineering" });
        assert!(
            validate_discord_servers_payload(&serde_json::json!({
                "guilds": [guild()],
                "truncated": false,
            }))
            .is_ok()
        );

        let mut guilds = Vec::new();
        for _ in 0..=MAX_DISCORD_GUILDS {
            guilds.push(guild());
        }
        assert!(
            validate_discord_servers_payload(
                &serde_json::json!({"guilds": guilds, "truncated": true})
            )
            .expect_err("too many servers must fail")
            .contains("too many guilds")
        );

        for (field, value) in [
            ("id", serde_json::json!("not-a-snowflake")),
            ("id", serde_json::json!("0")),
            ("name", serde_json::json!("\u{0}Engineering")),
            ("name", serde_json::json!("   ")),
            (
                "name",
                serde_json::json!("x".repeat(MAX_DISCORD_NAME_CHARS + 1)),
            ),
        ] {
            let mut guild = guild();
            guild[field] = value;
            assert!(
                validate_discord_servers_payload(&serde_json::json!({
                    "guilds": [guild],
                    "truncated": false,
                }))
                .is_err(),
                "{field} server payload must be rejected"
            );
        }

        assert!(
            validate_discord_servers_payload(&serde_json::json!({"truncated": false})).is_err(),
            "a missing guild list must fail closed"
        );
    }

    #[test]
    fn slack_workspace_payload_validation_enforces_team_bounds() {
        let team = || serde_json::json!({ "id": "T0123456789", "name": "Acme Engineering" });
        assert!(
            validate_slack_workspaces_payload(&serde_json::json!({
                "teams": [team()],
                "truncated": false,
            }))
            .is_ok()
        );

        let mut teams = Vec::new();
        for _ in 0..=MAX_SLACK_TEAMS {
            teams.push(team());
        }
        assert!(
            validate_slack_workspaces_payload(&serde_json::json!({"teams": teams}))
                .expect_err("too many teams must fail")
                .contains("too many teams")
        );

        for (field, value) in [
            ("id", serde_json::json!("C0123456789")),
            ("id", serde_json::json!("t0123456789")),
            ("id", serde_json::json!("T0123456789012")),
            ("id", serde_json::json!("T1234567")),
            ("name", serde_json::json!("\u{0}Acme")),
            ("name", serde_json::json!("   ")),
            (
                "name",
                serde_json::json!("x".repeat(MAX_SLACK_TEAM_NAME_CHARS + 1)),
            ),
        ] {
            let mut team = team();
            team[field] = value;
            assert!(
                validate_slack_workspaces_payload(&serde_json::json!({
                    "teams": [team],
                    "truncated": false,
                }))
                .is_err(),
                "{field} workspace payload must be rejected"
            );
        }

        assert!(
            validate_slack_workspaces_payload(&serde_json::json!({})).is_err(),
            "a missing team list must fail closed"
        );
    }

    #[test]
    fn buzz_community_payload_validation_enforces_identity_bounds() {
        let community =
            || serde_json::json!({ "id": "builtin-team:welcome", "name": "Welcome Team" });
        assert!(
            validate_buzz_communities_payload(&serde_json::json!({
                "communities": [community()],
                "truncated": false,
            }))
            .is_ok()
        );

        let mut communities = Vec::new();
        for _ in 0..=MAX_BUZZ_COMMUNITIES {
            communities.push(community());
        }
        assert!(
            validate_buzz_communities_payload(&serde_json::json!({"communities": communities}))
                .expect_err("too many communities must fail")
                .contains("too many communities")
        );

        for (field, value) in [
            ("id", serde_json::json!("")),
            ("id", serde_json::json!(" padded-id")),
            ("id", serde_json::json!("id\u{0}nul")),
            (
                "id",
                serde_json::json!("x".repeat(MAX_BUZZ_COMMUNITY_ID_CHARS + 1)),
            ),
            ("name", serde_json::json!("")),
            ("name", serde_json::json!("\u{0}Team")),
            (
                "name",
                serde_json::json!("x".repeat(MAX_BUZZ_COMMUNITY_NAME_CHARS + 1)),
            ),
        ] {
            let mut community = community();
            community[field] = value;
            assert!(
                validate_buzz_communities_payload(&serde_json::json!({
                    "communities": [community],
                    "truncated": false,
                }))
                .is_err(),
                "{field} community payload must be rejected"
            );
        }

        let duplicate = serde_json::json!({
            "communities": [
                {"id": "team:research", "name": "Research"},
                {"id": "team:research", "name": "Research Again"},
            ],
            "truncated": false,
        });
        assert!(
            validate_buzz_communities_payload(&duplicate)
                .expect_err("duplicate ids must fail")
                .contains("duplicate community ids")
        );

        assert!(
            validate_buzz_communities_payload(&serde_json::json!({})).is_err(),
            "a missing community list must fail closed"
        );
    }

    #[test]
    fn authorization_terminal_summaries_name_the_provider() {
        assert!(
            terminal_summary("authorization", "succeeded", false, "discord")
                .contains("Discord Desktop RPC authorization completed")
        );
        assert!(
            terminal_summary("authorization", "succeeded", false, "github")
                .contains("GitHub authorization completed")
        );
        assert!(
            terminal_summary("authorization", "succeeded", false, "slack")
                .contains("Slack authorization completed")
        );
        assert!(
            terminal_summary("authorization", "succeeded", false, "gmail")
                .contains("Google authorization completed")
        );
        assert!(
            terminal_summary("authorization", "cancelled", false, "discord")
                .contains("Discord authorization was cancelled")
        );
        assert!(
            terminal_summary("authorization", "cancelled", false, "slack")
                .contains("Slack authorization was cancelled")
        );
        assert!(
            terminal_summary("authorization", "failed", true, "discord")
                .contains("Discord authorization ended without a process result")
        );
        assert!(
            terminal_summary("authorization", "failed", true, "slack")
                .contains("Slack authorization ended without a process result")
        );
        assert!(
            terminal_summary("authorization", "failed", false, "discord")
                .contains("Discord authorization failed")
        );
        assert!(
            terminal_summary("authorization", "failed", false, "slack")
                .contains("Slack authorization failed")
        );
    }

    #[test]
    fn initial_sync_audit_events_are_metadata_only_and_include_the_budget() {
        let snapshot = SourceJobSnapshot {
            id: "source-1-1".into(),
            operation: "initial-sync",
            source: "work-code".into(),
            kind: "filesystem".into(),
            project: "work".into(),
            acl: vec!["work".into(), "admin".into()],
            status: "succeeded",
            summary: "done".into(),
            log: "secret output must never appear".into(),
            started_at_unix_seconds: 1,
            completed_at_unix_seconds: Some(2),
            exit_code: Some(0),
            retryable: false,
            writes_indexed_data: true,
            budget: Some("medium".into()),
        };
        let event = audit_event_json(&snapshot, "completed");
        assert_eq!(event["event"], "source.initial-sync.completed");
        assert_eq!(event["budget"], "medium");
        assert_eq!(event["writes_indexed_data"], true);
        assert_eq!(event["acl"], serde_json::json!(["work", "admin"]));
        assert_eq!(event["secret_values_recorded"], false);
        assert_eq!(event["source_content_recorded"], false);
        assert!(event.get("log").is_none());
        assert!(event.get("args").is_none());
        assert!(!format!("{event}").contains("secret output"));
    }

    fn toml_string(value: &Path) -> String {
        let value = value.display().to_string();
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }

    /// A config in a fresh directory with `data_dir` beside it and the
    /// given `[[sources]]` tables.
    fn write_config(directory: &Path, sources: &str) -> PathBuf {
        let config = directory.join("cortana/config.toml");
        std::fs::create_dir_all(config.parent().expect("config parent")).expect("config dir");
        std::fs::write(
            &config,
            format!(
                "data_dir = {}\n\n{sources}",
                toml_string(&directory.join("cortana/data"))
            ),
        )
        .expect("config");
        config
    }

    /// A runtime that cannot start, proving a check failed before the CLI ran.
    fn missing_cli() -> CortanaCli {
        CortanaCli::new("/nonexistent/cortana")
    }

    #[test]
    fn commands_name_the_config_and_sizes_read_naturally() {
        let args = with_config(Path::new("/tmp/config.toml"), ["check-source", "notes"]);
        assert_eq!(
            args,
            ["--config", "/tmp/config.toml", "check-source", "notes"]
        );
        assert_eq!(size_label(512 * 1024), "512 KiB");
        assert_eq!(size_label(2 * 1024 * 1024), "2 MiB");
    }

    #[tokio::test]
    async fn discovery_fails_closed_for_other_kinds_before_the_runtime_starts() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config = write_config(
            temp.path(),
            "[[sources]]\nname = \"work-notes\"\nkind = \"filesystem\"\nenabled = true\nproject = \"work\"\nroot = \"/tmp\"\n",
        );
        for (discovery, expected) in [
            (Discovery::GithubRepositories, "only for GitHub sources"),
            (Discovery::DiscordChannels, "only for Discord sources"),
            (Discovery::DiscordServers, "only for Discord sources"),
            (Discovery::SlackWorkspaces, "only for Slack sources"),
            (Discovery::BuzzCommunities, "only for Buzz sources"),
        ] {
            let error = discover(&missing_cli(), &config, "work-notes", discovery)
                .await
                .expect_err("other kinds fail closed");
            assert!(error.contains(expected), "{discovery:?}: {error}");
        }
        let error = discover(
            &missing_cli(),
            &config,
            "missing",
            Discovery::GithubRepositories,
        )
        .await
        .expect_err("unknown sources fail");
        assert!(error.contains("was not found"), "{error}");
    }

    #[test]
    fn authorization_and_setup_fail_closed_before_a_browser_opens() {
        let temp = tempfile::tempdir().expect("temp directory");
        let config = write_config(
            temp.path(),
            "[[sources]]\nname = \"work-drive\"\nkind = \"google-drive\"\nenabled = true\nproject = \"work\"\n\n\
             [[sources]]\nname = \"work-notes\"\nkind = \"filesystem\"\nenabled = true\nproject = \"work\"\nroot = \"/tmp\"\n\n\
             [[sources]]\nname = \"community\"\nkind = \"discord\"\nenabled = true\nproject = \"work\"\n\n\
             [[sources]]\nname = \"team-slack\"\nkind = \"slack\"\nenabled = true\nproject = \"work\"\nchannels = [\"C0123456789\"]\ntoken_env = \"CORTANA_TEST_SLACK_BOT_TOKEN\"\n",
        );
        let jobs = SourceJobs::default();
        for (source, expected) in [
            ("work-drive", "save a Google token destination"),
            ("community", "save a Discord RPC token destination file"),
            ("team-slack", "save a Slack user token destination file"),
            (
                "work-notes",
                "available only for Google, GitHub, Discord, and Slack",
            ),
        ] {
            let error = jobs
                .start_authorization(&missing_cli(), &config, source)
                .expect_err("incomplete setup fails closed");
            assert!(error.contains(expected), "{source}: {error}");
        }
        let error = open_setup(&config, "work-notes").expect_err("no setup handoff");
        assert!(error.contains("does not have a setup handoff"), "{error}");
        assert!(jobs.snapshots().expect("snapshots").is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn discovery_runs_the_real_runtime_and_fails_closed_without_credentials() {
        let Some(cli) = test_support::bundled_cli() else {
            return test_support::skip(
                "discovery_runs_the_real_runtime_and_fails_closed_without_credentials",
            );
        };
        let temp = tempfile::tempdir().expect("temp directory");
        let root = temp.path().join("buzz-root");
        std::fs::create_dir_all(root.join("agents")).expect("agents directory");
        std::fs::write(
            root.join("agents/teams.json"),
            r#"[{"id": "builtin-team:welcome", "name": "Welcome Team"}]"#,
        )
        .expect("identity file");
        let missing = temp.path().join("missing");
        let config = write_config(
            temp.path(),
            &format!(
                "[[sources]]\nname = \"agent-buzz\"\nkind = \"buzz\"\nenabled = true\nproject = \"agents\"\nroot = {}\n\n\
                 [[sources]]\nname = \"community\"\nkind = \"discord\"\nenabled = true\nproject = \"work\"\ntoken = {}\noauth_client = {}\n\n\
                 [[sources]]\nname = \"team-slack\"\nkind = \"slack\"\nenabled = true\nproject = \"work\"\nchannels = [\"C0123456789\"]\ntoken_env = \"CORTANA_TEST_SLACK_BOT_TOKEN\"\ntoken = {}\noauth_client = {}\n",
                toml_string(&root),
                toml_string(&missing.join("discord-token.json")),
                toml_string(&missing.join("discord-client.json")),
                toml_string(&missing.join("slack-token.json")),
                toml_string(&missing.join("slack-client.json")),
            ),
        );

        let communities = discover(&cli, &config, "agent-buzz", Discovery::BuzzCommunities)
            .await
            .expect("discover communities");
        assert_eq!(communities["communities"][0]["id"], "builtin-team:welcome");
        assert_eq!(communities["truncated"], false);

        for discovery in [Discovery::DiscordChannels, Discovery::DiscordServers] {
            let error = discover(&cli, &config, "community", discovery)
                .await
                .expect_err("missing Discord authorization fails closed");
            assert!(error.contains("Discord"), "{discovery:?}: {error}");
        }
        let error = discover(&cli, &config, "team-slack", Discovery::SlackWorkspaces)
            .await
            .expect_err("missing Slack authorization fails closed");
        assert!(
            error.contains("check browser authorization")
                || error.contains("requires browser authorization"),
            "{error}"
        );
        assert!(!error.contains("CORTANA_TEST_SLACK_BOT_TOKEN"), "{error}");
    }

    #[test]
    fn a_running_operation_blocks_every_other_start() {
        let temp = tempfile::tempdir().expect("temp directory");
        let root = temp.path().join("notes");
        std::fs::create_dir_all(&root).expect("notes");
        let config = write_config(
            temp.path(),
            &format!(
                "[[sources]]\nname = \"work-notes\"\nkind = \"filesystem\"\nenabled = true\nproject = \"work\"\nroot = {}\n",
                toml_string(&root)
            ),
        );
        let jobs = SourceJobs::default();
        let mut running = snapshot_for("source-1-1", 1_785_000_000);
        running.status = "running";
        running.completed_at_unix_seconds = None;
        running.exit_code = None;
        jobs.jobs.lock().expect("job state").insert(
            running.id.clone(),
            SourceJob {
                snapshot: running,
                process: None,
            },
        );
        // The check runs before any process starts, so the CLI is never spawned.
        let cli = CortanaCli::new(temp.path().join("unused-cortana"));
        let error = jobs
            .start_connection_check(&cli, &config, "work-notes")
            .expect_err("one source operation at a time");
        assert!(error.contains("already running"), "{error}");
        let error = jobs
            .start_validation(&cli, &config, "work-notes", None)
            .expect_err("one source operation at a time");
        assert!(error.contains("already running"), "{error}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn validation_lifecycle_runs_the_real_runtime_and_gates_initial_sync() {
        let Some(cli) = test_support::bundled_cli() else {
            return test_support::skip(
                "validation_lifecycle_runs_the_real_runtime_and_gates_initial_sync",
            );
        };
        let temp = tempfile::tempdir().expect("temp directory");
        let root = temp.path().join("notes");
        std::fs::create_dir_all(&root).expect("notes");
        std::fs::write(root.join("note-1.md"), "bounded acceptance note one").expect("note");
        std::fs::write(root.join("note-2.md"), "bounded acceptance note two").expect("note");
        let config = write_config(
            temp.path(),
            &format!(
                "[query]\napi_key_env = \"CORTANA_TEST_QUERY_API_KEY\"\n\n\
                 [[sources]]\nname = \"work-notes\"\nkind = \"filesystem\"\nenabled = true\nproject = \"work\"\nroot = {}\n",
                toml_string(&root)
            ),
        );
        let jobs = SourceJobs::default();
        let started = jobs
            .start_validation(&cli, &config, "work-notes", Some(InitialSyncBudget::Small))
            .expect("start validation");
        assert_eq!(started.operation, "validation");
        assert_eq!(started.status, "running");
        assert!(!started.writes_indexed_data);
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let finished = loop {
            let snapshot = jobs.status(&started.id).expect("status");
            if !matches!(snapshot.status, "running" | "cancelling") {
                break snapshot;
            }
            assert!(std::time::Instant::now() < deadline, "{snapshot:?}");
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        assert_eq!(finished.status, "succeeded", "log: {}", finished.log);
        assert_eq!(finished.exit_code, Some(0));
        assert!(finished.completed_at_unix_seconds.is_some());
        let state: Value = serde_json::from_slice(
            &std::fs::read(temp.path().join("cortana/data/source-validations.json"))
                .expect("validation state"),
        )
        .expect("validation state json");
        let record = &state["sources"]["work-notes"];
        assert_eq!(record["status"], "succeeded");
        assert_eq!(record["complete"], true);
        assert!(record["max_documents"].as_u64().expect("max documents") >= 100);

        assert_eq!(
            jobs.cancel(&started.id).expect("cancel").status,
            "succeeded"
        );
        assert!(
            jobs.cancel("source-0-0")
                .expect_err("unknown job")
                .contains("not found")
        );
        assert_eq!(jobs.snapshots().expect("snapshots")[0].id, started.id);

        let InitialSyncOutcome::Plan(plan) = jobs
            .initial_sync(
                &cli,
                &config,
                "work-notes",
                InitialSyncBudget::Small,
                InitialSyncOperation::Plan,
                "",
                false,
            )
            .expect("plan")
        else {
            panic!("a plan request returns a plan");
        };
        assert_eq!(plan.validation_covers_budget, Some(true));
        assert_eq!(plan.validation_complete, Some(true));
        let execute = |budget, approved| {
            jobs.initial_sync(
                &cli,
                &config,
                "work-notes",
                budget,
                InitialSyncOperation::Execute,
                &plan.plan_id,
                approved,
            )
        };
        assert!(
            execute(InitialSyncBudget::Small, false)
                .expect_err("unapproved")
                .contains("explicit plan confirmation")
        );
        assert!(
            execute(InitialSyncBudget::Medium, true)
                .expect_err("beyond the validated limits")
                .contains("equal or larger limits")
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn cancelling_kills_the_running_job() {
        let directory = tempfile::tempdir().expect("temp directory");
        let script = directory.path().join("fake-cortana");
        std::fs::write(&script, "#!/bin/sh\necho started\nexec sleep 30\n").expect("script");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("permissions");
        }
        let config = write_config(
            directory.path(),
            "[[sources]]\nname = \"work-notes\"\nkind = \"filesystem\"\nenabled = true\nproject = \"work\"\nroot = \"/tmp\"\n",
        );
        let jobs = SourceJobs::default();
        let started = jobs
            .start_connection_check(&CortanaCli::new(&script), &config, "work-notes")
            .expect("start");
        let cancelling = jobs.cancel(&started.id).expect("cancel");
        assert_eq!(cancelling.status, "cancelling");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let finished = loop {
            let snapshot = jobs.status(&started.id).expect("status");
            if snapshot.status != "cancelling" {
                break snapshot;
            }
            assert!(std::time::Instant::now() < deadline, "{snapshot:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(finished.status, "cancelled");
        assert!(finished.retryable);
        assert!(finished.summary.contains("Connection check was cancelled"));
    }
}
