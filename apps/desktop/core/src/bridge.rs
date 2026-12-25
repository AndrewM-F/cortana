//! Line-delimited JSON bridge between the desktop host and the
//! shared desktop logic. It implements the `@adea-ai/app-framework/sidecar`
//! protocol, so the Electrobun host runs it with the framework sidecar host.
//!
//! The host writes one request per line on the bridge's stdin:
//!
//! ```json
//! {"id": 1, "command": "desktop_settings_get", "args": {}}
//! ```
//!
//! and reads exactly one reply line per request on stdout:
//!
//! ```json
//! {"id": 1, "ok": true, "value": {}}
//! {"id": 1, "ok": false, "error": "readable message"}
//! ```
//!
//! Command and argument names are the ones the renderer passes to
//! `invokeDesktop(command, args)`. Requests
//! run concurrently and replies arrive as each finishes. A request line larger than [`MAX_REQUEST_BYTES`] is
//! discarded and answered with an error (with `id: null`, since the id cannot
//! be trusted), and a reply larger than [`MAX_RESPONSE_BYTES`] is replaced by
//! an error. stdout carries only protocol lines; diagnostics go to stderr.
//! The bridge exits when stdin closes, so it never outlives its host.

use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json, value::RawValue};
use tokio::{sync::Semaphore, task::AbortHandle};

use crate::{
    autostart::Autostart,
    backups,
    cli::CortanaCli,
    info,
    installer::Installer,
    links,
    native_runtime::{self, ReportKind},
    provider_models, readiness,
    runtime::{
        BackendClient, DocumentListRequest, GraphRequest, MemoryListRequest, RetrievalRequest,
    },
    save_targets::{self, SaveKind},
    schedule, services, settings,
    source_jobs::{self, Discovery, InitialSyncBudget, InitialSyncOperation, SourceJobs},
    vault_exports::VaultExports,
};

/// Largest accepted request line, excluding the newline.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Largest reply line the bridge will write, excluding the newline.
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Requests served at once; the reader waits for a free slot beyond this.
const MAX_IN_FLIGHT: usize = 32;
/// Largest JavaScript-safe integer; request ids above it are rejected so the
/// host can round-trip them as numbers.
const MAX_REQUEST_ID: u64 = (1 << 53) - 1;
const MAX_COMMAND_LENGTH: usize = 128;

/// Commands this bridge implements, in the order they were migrated.
pub const COMMANDS: &[&str] = &[
    "desktop_info",
    "desktop_settings_get",
    "desktop_settings_save",
    "brain_status",
    "brain_runtime_status",
    "brain_managed_principals",
    "brain_edit_managed_principal",
    "brain_answer",
    "brain_context",
    "brain_reflect",
    "brain_memory_candidates",
    "brain_memory_candidate_action",
    "brain_memory_consolidation_control",
    "brain_memory_derived",
    "brain_memory_export",
    "brain_memory_forget",
    "brain_documents",
    "brain_document",
    "brain_document_chunks",
    "brain_graph",
    "brain_audit",
    "desktop_audit",
    "desktop_secret_file_open",
    "desktop_url_open",
    "desktop_schedule_get",
    "desktop_schedule_save",
    "desktop_secret_storage_migrate",
    "desktop_settings_import_file",
    "desktop_services_status",
    "desktop_services_install",
    "desktop_services_install_sync",
    "desktop_service_action",
    "desktop_services_action_all",
    "desktop_database_restore_file",
    "desktop_autostart_set",
    "desktop_vault_export_start_at",
    "desktop_vault_export_status",
    "desktop_vault_export_cancel",
    "desktop_installer_start",
    "desktop_runtime_bootstrap_plan",
    "desktop_runtime_bootstrap_install",
    "desktop_native_runtime_plan",
    "desktop_native_runtime_install",
    "desktop_native_runtime_status",
    "desktop_native_runtime_uninstall_plan",
    "desktop_native_runtime_uninstall",
    "desktop_hardware_probe",
    "desktop_model_setup_plan",
    "desktop_model_activation_plan",
    "desktop_model_activate",
    "desktop_model_license_accept",
    "desktop_model_license_status",
    "desktop_model_verify",
    "desktop_model_download",
    "desktop_runtime_environment_list",
    "desktop_runtime_environment_plan",
    "desktop_runtime_environment_install",
    "desktop_runtime_environment_uninstall_plan",
    "desktop_runtime_environment_uninstall",
    "desktop_installer_status",
    "desktop_installer_cancel",
    "desktop_source_validation_start",
    "desktop_source_remove",
    "desktop_source_connection_check_start",
    "desktop_source_authorization_start",
    "desktop_source_trial_sync_start",
    "desktop_source_emptied_remove_start",
    "desktop_source_setup_open",
    "desktop_github_repositories",
    "desktop_discord_channels",
    "desktop_discord_servers",
    "desktop_slack_workspaces",
    "desktop_buzz_communities",
    "desktop_source_initial_sync",
    "desktop_source_validation_status",
    "desktop_source_jobs_status",
    "desktop_source_validation_cancel",
    "desktop_readiness_scan",
    "desktop_embedding_generation_migrate",
    "desktop_provider_models",
    "desktop_save_path_in",
    "desktop_settings_export_file",
    "desktop_database_backup_file",
    "desktop_connector_reconcile",
    "desktop_services_refresh",
];

/// What the host tells the bridge at spawn time.
#[derive(Clone)]
pub struct BridgeContext {
    /// Release version of the host shell, reported by `desktop_info`.
    pub desktop_version: String,
    /// Cortana config file the settings commands read and write.
    pub config_path: PathBuf,
    /// Why the Desktop owner credential could not be set up at startup.
    pub owner_error: Option<String>,
    /// Client for the local Cortana runtime, shared by the `brain_*` commands.
    pub backend: BackendClient,
    /// The bundled `cortana` command-line runtime the host shipped beside the bridge.
    pub cli: CortanaCli,
    /// The host's start-at-login entry.
    pub autostart: Autostart,
    /// Background vault export jobs.
    pub vault_exports: VaultExports,
    /// The connector workspace the host bundled, when it is complete.
    pub connector_workspace: Option<PathBuf>,
    /// Background tool installation jobs.
    pub installer: Installer,
    /// Background source validation, authorization and sync jobs.
    pub source_jobs: SourceJobs,
}

/// `{"cancel": id}`: the host gave up on call `id` (it timed out or was
/// aborted) and has already settled it, so the call is stopped and gets no reply.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    cancel: u64,
}

/// Calls being served, by request id, so a cancel can stop one. Each entry
/// carries the generation of the call that registered it, so a finished call
/// never removes a newer call that reused its id.
#[derive(Default)]
struct InFlight {
    calls: Mutex<HashMap<u64, (u64, AbortHandle)>>,
    generation: std::sync::atomic::AtomicU64,
}

impl InFlight {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, (u64, AbortHandle)>> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cancel(&self, id: u64) {
        if let Some((_, handle)) = self.lock().remove(&id) {
            handle.abort();
        }
    }
}

/// Removes its call from [`InFlight`] when the call finishes or is aborted.
struct Registration {
    in_flight: Arc<InFlight>,
    id: u64,
    generation: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut calls = self.in_flight.lock();
        if calls
            .get(&self.id)
            .is_some_and(|(generation, _)| *generation == self.generation)
        {
            calls.remove(&self.id);
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: u64,
    command: String,
    #[serde(default)]
    args: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelLicenseArgs {
    model_id: String,
    catalog_digest: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelLicenseAcceptArgs {
    model_id: String,
    catalog_digest: String,
    data_directory_fingerprint: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelFilesArgs {
    model_id: String,
    catalog_digest: String,
    quantization: String,
    data_directory_fingerprint: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsSaveArgs {
    update: settings::SettingsUpdate,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestArgs<T> {
    request: T,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitArgs {
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PathArgs {
    path: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalArgs {
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleSaveArgs {
    schedule: schedule::ScheduleSettings,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UrlArgs {
    url: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionArgs {
    action: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct VaultExportArgs {
    workspaces: Vec<String>,
    dry_run: bool,
    approved: bool,
    output: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallArgs {
    tool: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapInstallArgs {
    accept_plan: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelActivationArgs {
    selection: crate::model_activation::Selection,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelActivationApproval {
    selection: crate::model_activation::Selection,
    accept_plan: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeRuntimeArgs {
    #[serde(default)]
    backend: native_runtime::Backend,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeRuntimeApprovalArgs {
    #[serde(default)]
    backend: native_runtime::Backend,
    accept_plan: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentPlanArgs {
    #[serde(default)]
    backend: crate::environment::Backend,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentInstallArgs {
    #[serde(default)]
    backend: crate::environment::Backend,
    accept_plan: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentRemovalPlanArgs {
    environment: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentRemovalArgs {
    environment: String,
    accept_plan: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnabledArgs {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovedPathArgs {
    path: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceActionArgs {
    service: String,
    action: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovedActionArgs {
    action: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KindArgs {
    kind: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavePathArgs {
    kind: String,
    folder: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbeddingMigrationArgs {
    from: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceArgs {
    source: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SourceRemovalArgs {
    source: String,
    plan: bool,
    approved: bool,
    #[serde(default)]
    expected_fingerprint: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceValidationArgs {
    source: String,
    #[serde(default)]
    budget: Option<InitialSyncBudget>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovedSourceArgs {
    source: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct InitialSyncArgs {
    source: String,
    budget: InitialSyncBudget,
    operation: InitialSyncOperation,
    plan_id: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidateActionArgs {
    id: String,
    action: String,
    request: Option<Value>,
}

/// Run one command. Argument names and errors are the ones the renderer
/// expects. Runtime proxy commands and commands that run the bundled
/// `cortana` runtime run concurrently on the async runtime; file and keychain
/// commands run on its blocking pool.
pub async fn dispatch(
    context: Arc<BridgeContext>,
    command: String,
    args: Map<String, Value>,
) -> Result<Reply, String> {
    let BridgeContext {
        backend,
        cli,
        config_path,
        vault_exports,
        connector_workspace,
        installer,
        ..
    } = context.as_ref();
    let value = match command.as_str() {
        "desktop_source_remove" => {
            let SourceRemovalArgs {
                source,
                plan,
                approved,
                expected_fingerprint,
            } = parse_args(&command, args)?;
            if !plan && !approved {
                return Err("Source purge requires explicit approval".into());
            }
            if !plan && expected_fingerprint.as_ref().is_none_or(String::is_empty) {
                return Err("Source purge requires a current preview receipt".into());
            }
            if source.is_empty() || source.starts_with('-') {
                return Err("Source name is invalid".into());
            }
            let mut arguments = vec![
                "--config".into(),
                config_path.to_string_lossy().into_owned(),
                "source".into(),
                "remove".into(),
                source,
                "--purge".into(),
            ];
            if plan {
                arguments.push("--plan".into());
            }
            if let Some(fingerprint) = expected_fingerprint {
                arguments.extend(["--expected-fingerprint".into(), fingerprint]);
            }
            let output = cli
                .run(arguments, 64 * 1024, std::time::Duration::from_secs(120))
                .await?;
            if !output.success {
                return Err(String::from_utf8_lossy(&output.stderr).into_owned());
            }
            serde_json::from_slice(&output.stdout)
                .map_err(|error| format!("Invalid source removal result: {error}"))
        }
        "brain_status" => {
            let NoArgs {} = parse_args(&command, args)?;
            return backend.status().await.map(Reply::Raw);
        }
        "brain_runtime_status" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct RuntimeStatusArgs {
                after: Option<u64>,
            }
            let RuntimeStatusArgs { after } = parse_args(&command, args)?;
            return backend.runtime_status(after).await.map(Reply::Raw);
        }
        "brain_document_chunks" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct DocumentChunksArgs {
                id: String,
                after: Option<usize>,
                focus: Option<String>,
            }
            let DocumentChunksArgs { id, after, focus } = parse_args(&command, args)?;
            return backend
                .document_chunks(id, after, focus)
                .await
                .map(Reply::Raw);
        }
        "brain_managed_principals" => {
            let NoArgs {} = parse_args(&command, args)?;
            return backend.managed_principals().await.map(Reply::Raw);
        }
        "brain_edit_managed_principal" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ApprovedPrincipalEdit {
                request: Value,
                approved: bool,
            }
            let edit: ApprovedPrincipalEdit = parse_args(&command, args)?;
            if !edit.approved {
                return Err("A managed principal change requires explicit approval.".into());
            }
            return backend
                .edit_managed_principal(edit.request)
                .await
                .map(Reply::Raw);
        }
        "brain_answer" => {
            let RequestArgs { request } =
                parse_args::<RequestArgs<RetrievalRequest>>(&command, args)?;
            return backend.answer(request).await.map(Reply::Raw);
        }
        "brain_context" => {
            let RequestArgs { request } =
                parse_args::<RequestArgs<RetrievalRequest>>(&command, args)?;
            return backend.context(request).await.map(Reply::Raw);
        }
        "brain_reflect" => {
            let RequestArgs { request } = parse_args::<RequestArgs<Value>>(&command, args)?;
            return backend.reflect(request).await.map(Reply::Raw);
        }
        "brain_memory_candidates" => {
            let RequestArgs { request } =
                parse_args::<RequestArgs<MemoryListRequest>>(&command, args)?;
            return backend.memory_candidates(request).await.map(Reply::Raw);
        }
        "brain_memory_derived" => {
            let RequestArgs { request } =
                parse_args::<RequestArgs<MemoryListRequest>>(&command, args)?;
            return backend.memory_derived(request).await.map(Reply::Raw);
        }
        "brain_memory_export" => {
            let RequestArgs { request } =
                parse_args::<RequestArgs<MemoryListRequest>>(&command, args)?;
            return backend.memory_export(request).await.map(Reply::Raw);
        }
        "brain_memory_forget" => {
            let IdArgs { id } = parse_args(&command, args)?;
            return backend.memory_forget(id).await.map(Reply::Raw);
        }
        "brain_memory_candidate_action" => {
            let CandidateActionArgs {
                id,
                action,
                request,
            } = parse_args(&command, args)?;
            return backend
                .memory_candidate_action(id, action, request)
                .await
                .map(Reply::Raw);
        }
        "brain_memory_consolidation_control" => {
            let ActionArgs { action } = parse_args(&command, args)?;
            return backend
                .memory_consolidation_control(action)
                .await
                .map(Reply::Raw);
        }
        "brain_documents" => {
            let RequestArgs { request } =
                parse_args::<RequestArgs<DocumentListRequest>>(&command, args)?;
            return backend.documents(request).await.map(Reply::Raw);
        }
        "brain_graph" => {
            let RequestArgs { request } = parse_args::<RequestArgs<GraphRequest>>(&command, args)?;
            return backend.graph(request).await.map(Reply::Raw);
        }
        "brain_document" => {
            let IdArgs { id } = parse_args(&command, args)?;
            return backend.document(id).await.map(Reply::Raw);
        }
        "brain_audit" => {
            let LimitArgs { limit } = parse_args(&command, args)?;
            return backend.audit(limit).await.map(Reply::Raw);
        }
        "desktop_services_status" => {
            let NoArgs {} = parse_args(&command, args)?;
            to_value(services::status(cli, config_path).await?)
        }
        "desktop_services_install" | "desktop_services_install_sync" => {
            let ApprovalArgs { approved } = parse_args(&command, args)?;
            let recurring_sync = command == "desktop_services_install_sync";
            to_value(services::install(cli, config_path, approved, recurring_sync).await?)
        }
        "desktop_service_action" => {
            let ServiceActionArgs {
                service,
                action,
                approved,
            } = parse_args(&command, args)?;
            to_value(services::action(cli, config_path, &service, &action, approved).await?)
        }
        "desktop_services_action_all" => {
            let ApprovedActionArgs { action, approved } = parse_args(&command, args)?;
            to_value(services::action_all(cli, config_path, &action, approved).await?)
        }
        "desktop_runtime_environment_uninstall_plan" => {
            let EnvironmentRemovalPlanArgs { environment } = parse_args(&command, args)?;
            to_value(crate::environment_removal::prepare(cli, config_path, &environment).await?)
        }
        "desktop_runtime_environment_uninstall" => {
            let EnvironmentRemovalArgs {
                environment,
                accept_plan,
                approved,
            } = parse_args(&command, args)?;
            to_value(
                installer
                    .start_environment_removal(
                        cli,
                        config_path,
                        &environment,
                        &accept_plan,
                        approved,
                    )
                    .await?,
            )
        }
        "desktop_model_license_accept" => {
            let ModelLicenseAcceptArgs {
                model_id,
                catalog_digest,
                data_directory_fingerprint,
                approved,
            } = parse_args(&command, args)?;
            crate::model_license::accept(
                cli,
                config_path,
                &model_id,
                &catalog_digest,
                &data_directory_fingerprint,
                approved,
            )
            .await
        }
        "desktop_model_license_status" => {
            let ModelLicenseArgs {
                model_id,
                catalog_digest,
            } = parse_args(&command, args)?;
            crate::model_license::status(cli, config_path, &model_id, &catalog_digest).await
        }
        "desktop_model_verify" | "desktop_model_download" => {
            let ModelFilesArgs {
                model_id,
                catalog_digest,
                quantization,
                data_directory_fingerprint,
                approved,
            } = parse_args(&command, args)?;
            let selection = crate::model_verification::Selection {
                model_id,
                catalog_digest,
                quantization,
                data_directory_fingerprint,
            };
            to_value(if command == "desktop_model_download" {
                installer.start_model_download(cli, config_path, selection, approved)?
            } else {
                installer.start_model_verification(cli, config_path, selection, approved)?
            })
        }
        "desktop_model_setup_plan" => {
            let NoArgs {} = parse_args(&command, args)?;
            crate::model_setup::load(cli, config_path).await
        }
        "desktop_model_activation_plan" => {
            let ModelActivationArgs { selection } = parse_args(&command, args)?;
            crate::model_activation::preview(
                cli,
                config_path,
                connector_workspace.as_deref(),
                &selection,
            )
            .await
        }
        "desktop_model_activate" => {
            let ModelActivationApproval {
                selection,
                accept_plan,
                approved,
            } = parse_args(&command, args)?;
            crate::model_activation::apply(
                cli,
                config_path,
                connector_workspace.as_deref(),
                &selection,
                &accept_plan,
                approved,
            )
            .await
        }
        "desktop_hardware_probe" => {
            let NoArgs {} = parse_args(&command, args)?;
            to_value(crate::hardware::load(cli, config_path).await?)
        }
        "desktop_runtime_environment_list" => {
            let NoArgs {} = parse_args(&command, args)?;
            to_value(crate::environment_inventory::load(cli, config_path).await?)
        }
        "desktop_runtime_environment_plan" => {
            let EnvironmentPlanArgs { backend } = parse_args(&command, args)?;
            to_value(
                crate::environment::prepare(
                    cli,
                    config_path,
                    connector_workspace.as_deref(),
                    backend,
                )
                .await?,
            )
        }
        "desktop_runtime_environment_install" => {
            let EnvironmentInstallArgs {
                backend,
                accept_plan,
                approved,
            } = parse_args(&command, args)?;
            to_value(
                installer
                    .start_environment(
                        cli,
                        config_path,
                        connector_workspace.as_deref(),
                        backend,
                        &accept_plan,
                        approved,
                    )
                    .await?,
            )
        }
        "desktop_runtime_bootstrap_plan" => {
            let NoArgs {} = parse_args(&command, args)?;
            to_value(
                crate::bootstrap::prepare(cli, config_path, connector_workspace.as_deref()).await?,
            )
        }
        "desktop_runtime_bootstrap_install" => {
            let BootstrapInstallArgs {
                accept_plan,
                approved,
            } = parse_args(&command, args)?;
            to_value(
                installer
                    .start_bootstrap(
                        cli,
                        config_path,
                        connector_workspace.as_deref(),
                        &accept_plan,
                        approved,
                    )
                    .await?,
            )
        }
        "desktop_native_runtime_plan"
        | "desktop_native_runtime_status"
        | "desktop_native_runtime_uninstall_plan" => {
            let NativeRuntimeArgs { backend } = parse_args(&command, args)?;
            let kind = match command.as_str() {
                "desktop_native_runtime_plan" => ReportKind::Install,
                "desktop_native_runtime_status" => ReportKind::Status,
                _ => ReportKind::Uninstall,
            };
            let report = native_runtime::load(cli, config_path, backend, kind).await?;
            if matches!(kind, ReportKind::Install) {
                report.bundled_archive(connector_workspace.as_deref())?;
            }
            Ok(report.value)
        }
        "desktop_native_runtime_install" => {
            let NativeRuntimeApprovalArgs {
                backend,
                accept_plan,
                approved,
            } = parse_args(&command, args)?;
            to_value(
                installer
                    .start_native_runtime(
                        cli,
                        config_path,
                        connector_workspace.as_deref(),
                        backend,
                        &accept_plan,
                        approved,
                    )
                    .await?,
            )
        }
        "desktop_native_runtime_uninstall" => {
            let NativeRuntimeApprovalArgs {
                backend,
                accept_plan,
                approved,
            } = parse_args(&command, args)?;
            to_value(
                installer
                    .start_native_runtime_removal(cli, config_path, backend, &accept_plan, approved)
                    .await?,
            )
        }
        "desktop_installer_start" => {
            let InstallArgs { tool, approved } = parse_args(&command, args)?;
            let workspace = connector_workspace.as_deref();
            to_value(
                installer
                    .start(config_path, workspace, &tool, approved)
                    .await?,
            )
        }
        "desktop_installer_status" => {
            let IdArgs { id } = parse_args(&command, args)?;
            to_value(installer.status(&id)?)
        }
        "desktop_installer_cancel" => {
            let IdArgs { id } = parse_args(&command, args)?;
            to_value(installer.cancel(&id)?)
        }
        "desktop_readiness_scan" => {
            let NoArgs {} = parse_args(&command, args)?;
            let workspace = connector_workspace.as_deref();
            let owner_error = context.owner_error.as_deref();
            to_value(readiness::scan(cli, config_path, workspace, owner_error).await)
        }
        "desktop_embedding_generation_migrate" => {
            let EmbeddingMigrationArgs { from, approved } = parse_args(&command, args)?;
            to_value(
                readiness::migrate_embedding_generation(cli, config_path, &from, approved).await?,
            )
        }
        "desktop_provider_models" => {
            let KindArgs { kind } = parse_args(&command, args)?;
            provider_models::list(cli, config_path, &kind).await
        }
        "desktop_github_repositories"
        | "desktop_discord_channels"
        | "desktop_discord_servers"
        | "desktop_slack_workspaces"
        | "desktop_buzz_communities" => {
            let SourceArgs { source } = parse_args(&command, args)?;
            let discovery = match command.as_str() {
                "desktop_github_repositories" => Discovery::GithubRepositories,
                "desktop_discord_channels" => Discovery::DiscordChannels,
                "desktop_discord_servers" => Discovery::DiscordServers,
                "desktop_slack_workspaces" => Discovery::SlackWorkspaces,
                _ => Discovery::BuzzCommunities,
            };
            source_jobs::discover(cli, config_path, &source, discovery).await
        }
        // The host picks the vault directory with a native dialog; the
        // renderer never supplies it.
        "desktop_vault_export_start_at" => {
            let VaultExportArgs {
                workspaces,
                dry_run,
                approved,
                output,
            } = parse_args(&command, args)?;
            let picked = async { Ok(Some(output)) };
            let started = vault_exports
                .start(cli, config_path, workspaces, dry_run, approved, picked)
                .await?;
            to_value(started)
        }
        "desktop_vault_export_status" => {
            let IdArgs { id } = parse_args(&command, args)?;
            to_value(vault_exports.status(&id)?)
        }
        "desktop_vault_export_cancel" => {
            let IdArgs { id } = parse_args(&command, args)?;
            to_value(vault_exports.cancel(&id)?)
        }
        // The host picks the snapshot with a native dialog; the renderer
        // never supplies this path.
        "desktop_database_restore_file" => {
            let ApprovedPathArgs { path, approved } = parse_args(&command, args)?;
            let picked = async { Ok(Some(path)) };
            to_value(backups::restore(cli, config_path, approved, picked).await?)
        }
        // The host names the snapshot with `desktop_save_path_in` in a folder
        // the user picked; the renderer never supplies this path.
        "desktop_database_backup_file" => {
            let ApprovedPathArgs { path, approved } = parse_args(&command, args)?;
            let picked = async { Ok(Some(path)) };
            to_value(backups::backup(cli, config_path, approved, picked).await?)
        }
        // The host asks once at startup.
        "desktop_connector_reconcile" => {
            let NoArgs {} = parse_args(&command, args)?;
            let workspace = connector_workspace.as_deref();
            to_value(readiness::reconcile_connectors(cli, config_path, workspace, installer).await?)
        }
        // The host asks once at startup; the renderer cannot.
        "desktop_services_refresh" => {
            let NoArgs {} = parse_args(&command, args)?;
            to_value(services::refresh(cli, config_path).await?)
        }
        // A call that only ends when it is cancelled, for the cancellation tests.
        #[cfg(test)]
        "test_wait_forever" => {
            std::future::pending::<()>().await;
            Ok(Value::Null)
        }
        _ => {
            let context = Arc::clone(&context);
            tokio::task::spawn_blocking(move || dispatch_blocking(&context, &command, args))
                .await
                .map_err(|error| format!("desktop bridge command failed: {error}"))?
        }
    };
    value.map(Reply::Value)
}

/// Commands that touch local files, the OS credential store or other apps.
fn dispatch_blocking(
    context: &BridgeContext,
    command: &str,
    args: Map<String, Value>,
) -> Result<Value, String> {
    match command {
        "desktop_info" => {
            let NoArgs {} = parse_args(command, args)?;
            to_value(info::desktop_info(
                context.desktop_version.clone(),
                context.autostart.is_enabled(),
            ))
        }
        "desktop_autostart_set" => {
            let EnabledArgs { enabled } = parse_args(command, args)?;
            let enabled = context.autostart.set(&context.config_path, enabled)?;
            to_value(info::desktop_info(context.desktop_version.clone(), enabled))
        }
        "desktop_settings_get" => {
            let NoArgs {} = parse_args(command, args)?;
            to_value(settings::load_at(&context.config_path)?)
        }
        "desktop_settings_save" => {
            let SettingsSaveArgs { update } = parse_args(command, args)?;
            to_value(settings::save_at(&context.config_path, update)?)
        }
        "desktop_audit" => {
            let LimitArgs { limit } = parse_args(command, args)?;
            to_value(settings::desktop_audit_events_at(
                &context.config_path,
                limit,
            )?)
        }
        "desktop_secret_file_open" => {
            let NoArgs {} = parse_args(command, args)?;
            to_value(links::open_secret_file(&context.config_path)?)
        }
        "desktop_url_open" => {
            let UrlArgs { url } = parse_args(command, args)?;
            to_value(links::open_url(&context.config_path, &url)?)
        }
        "desktop_secret_storage_migrate" => {
            let ApprovalArgs { approved } = parse_args(command, args)?;
            to_value(settings::migrate_secrets_to_secure_storage(
                &context.config_path,
                approved,
            )?)
        }
        // The host picks the file with a native dialog; the renderer never
        // supplies this path.
        "desktop_settings_import_file" => {
            let PathArgs { path } = parse_args(command, args)?;
            to_value(settings::import_portable_at(&context.config_path, &path)?)
        }
        // The host passes the folder the user picked; core names the file
        // so both shells save under the same names.
        "desktop_save_path_in" => {
            let SavePathArgs { kind, folder } = parse_args(command, args)?;
            let kind = SaveKind::parse(&kind).ok_or("unsupported save kind")?;
            to_value(save_targets::save_path(&folder, kind)?)
        }
        "desktop_settings_export_file" => {
            let PathArgs { path } = parse_args(command, args)?;
            to_value(settings::export_portable_at(&context.config_path, &path)?)
        }
        "desktop_schedule_get" => {
            let NoArgs {} = parse_args(command, args)?;
            to_value(schedule::load(&context.config_path)?)
        }
        // Source jobs read the config, then watch the CLI on the async
        // runtime this blocking pool belongs to.
        "desktop_source_validation_start" => {
            let SourceValidationArgs { source, budget } = parse_args(command, args)?;
            to_value(context.source_jobs.start_validation(
                &context.cli,
                &context.config_path,
                &source,
                budget,
            )?)
        }
        "desktop_source_connection_check_start" => {
            let SourceArgs { source } = parse_args(command, args)?;
            to_value(context.source_jobs.start_connection_check(
                &context.cli,
                &context.config_path,
                &source,
            )?)
        }
        "desktop_source_authorization_start" => {
            let SourceArgs { source } = parse_args(command, args)?;
            to_value(context.source_jobs.start_authorization(
                &context.cli,
                &context.config_path,
                &source,
            )?)
        }
        "desktop_source_trial_sync_start" => {
            let ApprovedSourceArgs { source, approved } = parse_args(command, args)?;
            to_value(context.source_jobs.start_trial_sync(
                &context.cli,
                &context.config_path,
                &source,
                approved,
            )?)
        }
        "desktop_source_emptied_remove_start" => {
            let ApprovedSourceArgs { source, approved } = parse_args(command, args)?;
            to_value(context.source_jobs.start_emptied_removal(
                &context.cli,
                &context.config_path,
                &source,
                approved,
            )?)
        }
        "desktop_source_initial_sync" => {
            let InitialSyncArgs {
                source,
                budget,
                operation,
                plan_id,
                approved,
            } = parse_args(command, args)?;
            to_value(context.source_jobs.initial_sync(
                &context.cli,
                &context.config_path,
                &source,
                budget,
                operation,
                &plan_id,
                approved,
            )?)
        }
        "desktop_source_validation_status" => {
            let IdArgs { id } = parse_args(command, args)?;
            to_value(context.source_jobs.status(&id)?)
        }
        "desktop_source_jobs_status" => {
            let NoArgs {} = parse_args(command, args)?;
            to_value(context.source_jobs.snapshots()?)
        }
        "desktop_source_validation_cancel" => {
            let IdArgs { id } = parse_args(command, args)?;
            to_value(context.source_jobs.cancel(&id)?)
        }
        "desktop_source_setup_open" => {
            let SourceArgs { source } = parse_args(command, args)?;
            to_value(source_jobs::open_setup(&context.config_path, &source)?)
        }
        "desktop_schedule_save" => {
            let ScheduleSaveArgs { schedule } = parse_args(command, args)?;
            to_value(schedule::save(&context.config_path, schedule)?)
        }
        _ => Err(format!(
            "unknown desktop bridge command: {}",
            printable(command)
        )),
    }
}

fn parse_args<T: DeserializeOwned>(command: &str, args: Map<String, Value>) -> Result<T, String> {
    serde_json::from_value(Value::Object(args))
        .map_err(|error| format!("invalid arguments for {command}: {error}"))
}

fn to_value(value: impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| format!("encode desktop bridge reply: {error}"))
}

fn printable(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_COMMAND_LENGTH)
        .collect()
}

/// Parse one request line, or produce the failure reply for it.
fn parse_request(line: &[u8]) -> Result<Request, Value> {
    let request = match serde_json::from_slice::<Request>(line) {
        Ok(request) => request,
        Err(error) => {
            // Echo a well-formed id so the host can fail the right call.
            let id = serde_json::from_slice::<Value>(line)
                .ok()
                .and_then(|value| value.get("id").and_then(Value::as_u64))
                .filter(|id| *id <= MAX_REQUEST_ID);
            return Err(failure(
                id,
                format!("invalid desktop bridge request: {error}"),
            ));
        }
    };
    if request.id > MAX_REQUEST_ID {
        return Err(failure(
            None,
            "desktop bridge request id is out of range".into(),
        ));
    }
    if request.command.is_empty() || request.command.len() > MAX_COMMAND_LENGTH {
        return Err(failure(
            Some(request.id),
            "invalid desktop bridge command".into(),
        ));
    }
    Ok(request)
}

/// A command's successful result: a value built here, or a runtime response
/// passed through verbatim so a large body is not parsed into a tree and
/// re-encoded.
#[derive(Debug)]
pub enum Reply {
    Value(Value),
    Raw(Box<RawValue>),
}

impl Serialize for Reply {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Value(value) => value.serialize(serializer),
            Self::Raw(raw) => raw.serialize(serializer),
        }
    }
}

#[derive(Serialize)]
struct Success {
    id: u64,
    ok: bool,
    value: Reply,
}

async fn respond(context: Arc<BridgeContext>, request: Request) -> Result<Success, Value> {
    match dispatch(context, request.command, request.args.unwrap_or_default()).await {
        Ok(value) => Ok(Success {
            id: request.id,
            ok: true,
            value,
        }),
        Err(error) => Err(failure(Some(request.id), error)),
    }
}

fn failure(id: Option<u64>, error: String) -> Value {
    json!({ "id": id, "ok": false, "error": error })
}

/// Serve requests until `reader` reaches end of input, then finish the
/// requests still in flight. Replies are written as each command finishes,
/// so they can arrive in any order; the host matches them by id.
pub fn serve<R: BufRead, W: Write + Send + 'static>(
    context: BridgeContext,
    mut reader: R,
    writer: W,
) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let context = Arc::new(context);
    let writer = Arc::new(Mutex::new(writer));
    let write_error: Arc<Mutex<Option<io::Error>>> = Arc::default();
    let slots = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
    let in_flight = Arc::new(InFlight::default());
    loop {
        if let Some(error) = take(&write_error) {
            return Err(error);
        }
        let line = match read_frame(&mut reader, MAX_REQUEST_BYTES)? {
            Frame::Eof => break,
            Frame::Oversized => {
                write_reply(
                    &writer,
                    &failure(
                        None,
                        format!("desktop bridge request exceeded {MAX_REQUEST_BYTES} bytes"),
                    ),
                    None,
                )?;
                continue;
            }
            Frame::Line(line) => line,
        };
        let line = line.strip_suffix(b"\r").unwrap_or(&line);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if let Ok(Cancel { cancel }) = serde_json::from_slice::<Cancel>(line) {
            // Unknown or finished ids are ignored: the call already replied.
            in_flight.cancel(cancel);
            continue;
        }
        let request = match parse_request(line) {
            Ok(request) => request,
            Err(reply) => {
                write_reply(&writer, &reply, reply_id(&reply))?;
                continue;
            }
        };
        let slot = runtime
            .block_on(Arc::clone(&slots).acquire_owned())
            .map_err(io::Error::other)?;
        let (context, writer, write_error) = (
            Arc::clone(&context),
            Arc::clone(&writer),
            Arc::clone(&write_error),
        );
        let (id, generation) = (
            request.id,
            in_flight
                .generation
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let registration = Registration {
            in_flight: Arc::clone(&in_flight),
            id,
            generation,
        };
        // Hold the map while spawning, so the call cannot finish and
        // unregister before it is registered.
        let mut calls = in_flight.lock();
        let task = runtime.spawn(async move {
            // Dropped when the call ends, including when a cancel aborts it
            // (the slot is released the same way).
            let _registration = registration;
            let _slot = slot;
            let written = match respond(context, request).await {
                Ok(success) => write_reply(&writer, &success, Some(success.id)),
                Err(reply) => write_reply(&writer, &reply, reply_id(&reply)),
            };
            if let Err(error) = written {
                write_error
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get_or_insert(error);
            }
        });
        calls.insert(id, (generation, task.abort_handle()));
        drop(calls);
    }
    // Holding every slot means every spawned request has replied.
    let _drained = runtime
        .block_on(slots.acquire_many(MAX_IN_FLIGHT as u32))
        .map_err(io::Error::other)?;
    take(&write_error).map_or(Ok(()), Err)
}

fn take(slot: &Mutex<Option<io::Error>>) -> Option<io::Error> {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

fn reply_id(reply: &Value) -> Option<u64> {
    reply.get("id").and_then(Value::as_u64)
}

fn write_reply<W: Write>(
    writer: &Mutex<W>,
    reply: &impl Serialize,
    id: Option<u64>,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(reply).map_err(io::Error::other)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        bytes = serde_json::to_vec(&failure(
            id,
            format!("desktop bridge reply exceeded {MAX_RESPONSE_BYTES} bytes"),
        ))
        .map_err(io::Error::other)?;
    }
    bytes.push(b'\n');
    let mut writer = writer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    writer.write_all(&bytes)?;
    writer.flush()
}

#[derive(Debug, PartialEq, Eq)]
enum Frame {
    Line(Vec<u8>),
    Oversized,
    Eof,
}

/// Read one newline-terminated frame without buffering more than `maximum`
/// bytes; an oversized frame is consumed through its newline and discarded.
fn read_frame<R: BufRead>(reader: &mut R, maximum: usize) -> io::Result<Frame> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                Frame::Eof
            } else {
                Frame::Line(line)
            });
        }
        let (chunk, newline) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (&available[..index], true),
            None => (available, false),
        };
        let consumed = chunk.len() + usize::from(newline);
        if line.len() + chunk.len() > maximum {
            reader.consume(consumed);
            if !newline {
                discard_through_newline(reader)?;
            }
            return Ok(Frame::Oversized);
        }
        line.extend_from_slice(chunk);
        reader.consume(consumed);
        if newline {
            return Ok(Frame::Line(line));
        }
    }
}

fn discard_through_newline<R: BufRead>(reader: &mut R) -> io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                reader.consume(index + 1);
                return Ok(());
            }
            None => {
                let length = available.len();
                reader.consume(length);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Cursor};

    use super::*;

    fn context(directory: &tempfile::TempDir) -> BridgeContext {
        BridgeContext {
            desktop_version: "9.8.7".into(),
            config_path: directory.path().join("cortana/config.toml"),
            owner_error: None,
            backend: BackendClient::new(directory.path().join("cortana/config.toml"))
                .expect("runtime client"),
            cli: CortanaCli::new(directory.path().join("cortana")),
            autostart: Autostart::new(
                "cortana-desktop-bridge-test",
                &directory.path().join("launcher"),
            )
            .expect("autostart entry"),
            vault_exports: VaultExports::default(),
            connector_workspace: None,
            installer: Installer::default(),
            source_jobs: SourceJobs::default(),
        }
    }

    #[derive(Clone, Default)]
    struct Output(Arc<Mutex<Vec<u8>>>);

    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("output").write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Replies in the order the bridge wrote them.
    fn run(context: &BridgeContext, input: &[u8]) -> Vec<Value> {
        let output = Output::default();
        serve(context.clone(), Cursor::new(input.to_vec()), output.clone()).expect("serve");
        let bytes = output.0.lock().expect("output").clone();
        bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).expect("reply is JSON"))
            .collect()
    }

    #[test]
    fn a_cancelled_call_stops_without_a_reply_and_others_still_answer() {
        let directory = tempfile::tempdir().expect("tempdir");
        let started = std::time::Instant::now();
        // Without the cancel, serve would wait forever for call 1 to reply.
        let replies = run(
            &context(&directory),
            b"{\"id\":1,\"command\":\"test_wait_forever\"}\n\
              {\"cancel\":1}\n\
              {\"id\":2,\"command\":\"desktop_info\",\"args\":{}}\n",
        );
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0]["id"], 2);
        assert_eq!(replies[0]["ok"], true);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn a_cancel_for_an_unknown_call_is_ignored() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"cancel\":99}\n\
              {\"id\":3,\"command\":\"desktop_info\",\"args\":{}}\n",
        );
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0]["id"], 3);
        assert_eq!(replies[0]["ok"], true);
    }

    #[test]
    fn a_malformed_cancel_is_rejected_like_any_bad_request() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(&context(&directory), b"{\"cancel\":\"1\"}\n");
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["ok"], false);
        assert!(replies[0]["id"].is_null());
    }

    #[test]
    fn desktop_info_round_trips_with_the_host_version() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"id\":7,\"command\":\"desktop_info\",\"args\":{}}\n",
        );
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["id"], 7);
        assert_eq!(replies[0]["ok"], true);
        assert_eq!(replies[0]["value"]["desktop_version"], "9.8.7");
        assert_eq!(replies[0]["value"]["backend_origin"], info::BACKEND_ORIGIN);
        assert_eq!(replies[0]["value"]["autostart_enabled"], false);
    }

    #[test]
    fn settings_get_then_save_round_trips_through_the_config_file() {
        let directory = tempfile::tempdir().expect("tempdir");
        let context = context(&directory);
        let first = run(
            &context,
            b"{\"id\":1,\"command\":\"desktop_settings_get\"}\n",
        );
        assert_eq!(first[0]["ok"], true, "{}", first[0]);
        let snapshot = &first[0]["value"];
        assert_eq!(snapshot["needs_setup"], true);
        assert_eq!(
            snapshot["config_path"],
            context.config_path.display().to_string()
        );

        // Save the defaults back with one changed runtime value, exactly as
        // the renderer builds an update from a snapshot.
        let mut update = Map::new();
        for key in [
            "workspaces",
            "sources",
            "auth_principals",
            "embedding",
            "query",
            "memory",
            "ingestion",
            "runtime",
        ] {
            update.insert(key.into(), snapshot[key].clone());
        }
        let request = json!({
            "id": 2,
            "command": "desktop_settings_save",
            "args": { "update": update },
        });
        let mut line = serde_json::to_vec(&request).expect("encode");
        line.push(b'\n');
        let saved = run(&context, &line);
        assert_eq!(saved[0]["id"], 2);
        assert_eq!(saved[0]["ok"], true, "{}", saved[0]);
        assert!(context.config_path.is_file(), "save writes the config file");

        let reloaded = run(
            &context,
            b"{\"id\":3,\"command\":\"desktop_settings_get\"}\n",
        );
        assert_eq!(reloaded[0]["value"]["workspaces"], snapshot["workspaces"]);
        assert_eq!(
            reloaded[0]["value"]["runtime"],
            saved[0]["value"]["runtime"]
        );
    }

    #[test]
    fn settings_errors_are_returned_as_readable_failures() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"id\":4,\"command\":\"desktop_settings_save\",\"args\":{\"update\":{}}}\n",
        );
        assert_eq!(replies[0]["id"], 4);
        assert_eq!(replies[0]["ok"], false);
        let error = replies[0]["error"].as_str().expect("error string");
        assert!(
            error.starts_with("invalid arguments for desktop_settings_save"),
            "{error}"
        );
    }

    #[test]
    fn unknown_commands_and_unexpected_arguments_are_rejected_per_request() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"id\":1,\"command\":\"desktop_quit\"}\n{\"id\":2,\"command\":\"desktop_info\",\"args\":{\"extra\":1}}\n{\"id\":3,\"command\":\"desktop_info\"}\n",
        );
        assert_eq!(replies.len(), 3);
        let reply = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .unwrap_or_else(|| panic!("no reply {id}: {replies:?}"))
        };
        assert_eq!(reply(1)["ok"], false);
        assert_eq!(
            reply(1)["error"],
            "unknown desktop bridge command: desktop_quit"
        );
        assert_eq!(reply(2)["ok"], false);
        assert_eq!(reply(3)["ok"], true, "the bridge keeps serving");
    }

    #[test]
    fn malformed_requests_echo_a_valid_id_and_keep_serving() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"not json\n{\"id\":5}\n{\"id\":9007199254740992,\"command\":\"desktop_info\"}\n\n{\"id\":6,\"command\":\"desktop_info\"}",
        );
        assert_eq!(replies.len(), 4, "blank lines are skipped: {replies:?}");
        assert_eq!(replies[0]["id"], Value::Null);
        assert_eq!(replies[0]["ok"], false);
        assert_eq!(replies[1]["id"], 5);
        assert_eq!(replies[1]["ok"], false);
        assert_eq!(replies[2]["id"], Value::Null, "unsafe ids are not echoed");
        assert_eq!(
            replies[3]["id"], 6,
            "a final line without newline is served"
        );
        assert_eq!(replies[3]["ok"], true);
    }

    #[test]
    fn oversized_requests_are_discarded_through_their_newline() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut input = vec![b'x'; MAX_REQUEST_BYTES + 1];
        input.extend_from_slice(b"\n{\"id\":8,\"command\":\"desktop_info\"}\n");
        let replies = run(&context(&directory), &input);
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["id"], Value::Null);
        assert!(
            replies[0]["error"]
                .as_str()
                .is_some_and(|error| error.contains("exceeded"))
        );
        assert_eq!(replies[1]["id"], 8);
        assert_eq!(replies[1]["ok"], true);
    }

    #[test]
    fn frames_are_bounded_across_small_reader_buffers() {
        let input = b"abcd\nabcdefgh\nab\n".to_vec();
        let mut reader = BufReader::with_capacity(2, Cursor::new(input));
        assert_eq!(
            read_frame(&mut reader, 4).expect("frame"),
            Frame::Line(b"abcd".to_vec())
        );
        assert_eq!(read_frame(&mut reader, 4).expect("frame"), Frame::Oversized);
        assert_eq!(
            read_frame(&mut reader, 4).expect("frame"),
            Frame::Line(b"ab".to_vec())
        );
        assert_eq!(read_frame(&mut reader, 4).expect("frame"), Frame::Eof);
    }

    #[test]
    fn runtime_replies_pass_through_verbatim() {
        let output = Mutex::new(Vec::new());
        let raw = RawValue::from_string(r#"{"b":1,"a":[2.50,"x"]}"#.into()).expect("raw JSON");
        let success = Success {
            id: 7,
            ok: true,
            value: Reply::Raw(raw),
        };
        write_reply(&output, &success, Some(success.id)).expect("write");
        let output = String::from_utf8(output.into_inner().expect("output")).expect("UTF-8");
        assert_eq!(
            output, "{\"id\":7,\"ok\":true,\"value\":{\"b\":1,\"a\":[2.50,\"x\"]}}\n",
            "the runtime body is forwarded byte for byte, not re-encoded"
        );
    }

    #[test]
    fn oversized_replies_become_errors() {
        let output = Mutex::new(Vec::new());
        let reply = json!({ "id": 3, "ok": true, "value": "x".repeat(MAX_RESPONSE_BYTES) });
        write_reply(&output, &reply, reply_id(&reply)).expect("write");
        let output = output.into_inner().expect("output");
        let written: Value = serde_json::from_slice(&output).expect("JSON");
        assert_eq!(written["id"], 3);
        assert_eq!(written["ok"], false);
        assert!(output.ends_with(b"\n"));
    }

    #[test]
    fn every_listed_command_dispatches() {
        let directory = tempfile::tempdir().expect("tempdir");
        let context = Arc::new(context(&directory));
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        // An unexpected argument stops every command before it does any work,
        // which proves the name is routed without touching files or the network.
        let mut args = Map::new();
        args.insert("unexpected".into(), Value::Bool(true));
        for command in COMMANDS {
            let error = runtime
                .block_on(dispatch(
                    Arc::clone(&context),
                    (*command).into(),
                    args.clone(),
                ))
                .expect_err(command);
            assert!(
                error.starts_with(&format!("invalid arguments for {command}")),
                "{command}: {error}"
            );
        }
    }

    #[test]
    fn runtime_commands_validate_before_any_request() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"id\":1,\"command\":\"brain_answer\",\"args\":{\"request\":{\"query\":\"  \"}}}\n{\"id\":2,\"command\":\"brain_document\",\"args\":{\"id\":\"../store\"}}\n{\"id\":3,\"command\":\"brain_audit\",\"args\":{\"limit\":0}}\n",
        );
        let error = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .and_then(|reply| reply["error"].as_str())
                .unwrap_or_else(|| panic!("no error for {id}: {replies:?}"))
                .to_string()
        };
        assert_eq!(error(1), "query must not be empty");
        assert_eq!(error(2), "invalid document id");
        assert_eq!(error(3), "runtime audit limit must be between 1 and 500");
    }

    #[test]
    fn audit_open_and_migration_commands_fail_closed_without_side_effects() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            concat!(
                "{\"id\":1,\"command\":\"desktop_audit\",\"args\":{\"limit\":10}}\n",
                "{\"id\":2,\"command\":\"desktop_audit\",\"args\":{\"limit\":0}}\n",
                "{\"id\":3,\"command\":\"desktop_url_open\",\"args\":{\"url\":\"javascript:alert(1)\"}}\n",
                "{\"id\":4,\"command\":\"desktop_secret_file_open\"}\n",
            )
            .as_bytes(),
        );
        let reply = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .unwrap_or_else(|| panic!("no reply {id}: {replies:?}"))
                .clone()
        };
        assert_eq!(reply(1)["value"], json!([]), "no audit log yet");
        assert_eq!(
            reply(2)["error"],
            "desktop audit limit must be between 1 and 500"
        );
        assert_eq!(reply(3)["error"], "unsupported URL scheme: javascript");
        assert_eq!(reply(4)["error"], "secret file is unavailable");
        let migration = run(
            &context(&directory),
            b"{\"id\":5,\"command\":\"desktop_secret_storage_migrate\",\"args\":{\"approved\":false}}\n",
        );
        assert_eq!(
            migration[0]["error"],
            "secure-storage migration requires explicit approval"
        );
    }

    #[test]
    fn schedule_round_trips_and_rejects_aggressive_intervals() {
        let directory = tempfile::tempdir().expect("tempdir");
        let context = context(&directory);
        let defaults = run(
            &context,
            b"{\"id\":1,\"command\":\"desktop_schedule_get\"}\n",
        );
        assert_eq!(
            defaults[0]["value"],
            json!({ "sync_interval_seconds": 900, "backup_interval_seconds": 86400 })
        );
        let saved = run(
            &context,
            b"{\"id\":2,\"command\":\"desktop_schedule_save\",\"args\":{\"schedule\":{\"sync_interval_seconds\":600,\"backup_interval_seconds\":3600}}}\n",
        );
        assert_eq!(saved[0]["ok"], true, "{}", saved[0]);
        let reloaded = run(
            &context,
            b"{\"id\":3,\"command\":\"desktop_schedule_get\"}\n",
        );
        assert_eq!(reloaded[0]["value"]["sync_interval_seconds"], 600);
        let rejected = run(
            &context,
            b"{\"id\":4,\"command\":\"desktop_schedule_save\",\"args\":{\"schedule\":{\"sync_interval_seconds\":1,\"backup_interval_seconds\":3600}}}\n",
        );
        assert!(
            rejected[0]["error"]
                .as_str()
                .is_some_and(|error| error.starts_with("recurring sync interval must be between")),
            "{}",
            rejected[0]
        );
    }

    #[test]
    fn settings_import_reads_only_absolute_json_files() {
        let directory = tempfile::tempdir().expect("tempdir");
        let context = context(&directory);
        let text = directory.path().join("cortana-settings.txt");
        let missing = directory.path().join("missing.json");
        let invalid = directory.path().join("invalid.json");
        std::fs::write(&text, "{}").expect("text file");
        std::fs::write(&invalid, "not json").expect("invalid file");
        let mut input = Vec::new();
        for (id, path) in [
            (1, PathBuf::from("relative.json")),
            (2, text),
            (3, missing),
            (4, invalid),
        ] {
            let request = json!({
                "id": id,
                "command": "desktop_settings_import_file",
                "args": { "path": path },
            });
            input.extend(serde_json::to_vec(&request).expect("encode"));
            input.push(b'\n');
        }
        let replies = run(&context, &input);
        let error = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .and_then(|reply| reply["error"].as_str())
                .unwrap_or_else(|| panic!("no error for {id}: {replies:?}"))
                .to_string()
        };
        assert_eq!(
            error(1),
            "portable settings require an absolute non-root path"
        );
        assert_eq!(error(2), "portable settings must use a .json file");
        assert_eq!(error(3), "portable settings file does not exist");
        assert!(
            error(4).starts_with("parse portable settings"),
            "{}",
            error(4)
        );
    }

    #[test]
    fn source_purge_requires_explicit_approval_before_running_the_cli() {
        let directory = tempfile::tempdir().unwrap();
        let replies = run(&context(&directory), b"{\"id\":1,\"command\":\"desktop_source_remove\",\"args\":{\"source\":\"notes\",\"plan\":false,\"approved\":false}}\n");
        assert_eq!(replies[0]["ok"], false);
        assert_eq!(
            replies[0]["error"],
            "Source purge requires explicit approval"
        );
    }

    #[test]
    fn service_commands_require_approval_and_known_names() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            concat!(
                "{\"id\":1,\"command\":\"desktop_services_install\",\"args\":{\"approved\":false}}\n",
                "{\"id\":2,\"command\":\"desktop_services_install_sync\",\"args\":{\"approved\":false}}\n",
                "{\"id\":3,\"command\":\"desktop_service_action\",\"args\":{\"service\":\"shell\",\"action\":\"start\",\"approved\":true}}\n",
                "{\"id\":4,\"command\":\"desktop_services_action_all\",\"args\":{\"action\":\"stop\",\"approved\":false}}\n",
                "{\"id\":5,\"command\":\"desktop_services_status\"}\n",
            )
            .as_bytes(),
        );
        let error = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .and_then(|reply| reply["error"].as_str())
                .unwrap_or_else(|| panic!("no error for {id}: {replies:?}"))
                .to_string()
        };
        assert_eq!(error(1), "service installation requires explicit approval");
        assert_eq!(
            error(2),
            "recurring sync installation requires explicit approval"
        );
        assert_eq!(error(3), "unsupported Cortana service");
        assert_eq!(
            error(4),
            "whole-app service action requires explicit approval"
        );
        assert!(
            error(5).starts_with("run bundled Cortana runtime: "),
            "the bridge runs the runtime the host named: {}",
            error(5)
        );
    }

    #[test]
    fn restore_reads_only_an_approved_existing_snapshot() {
        let directory = tempfile::tempdir_in(
            std::env::temp_dir()
                .canonicalize()
                .expect("canonical tempdir"),
        )
        .expect("tempdir");
        let missing = directory.path().join("missing.sqlite3");
        let mut input = Vec::new();
        for (id, path, approved) in [
            (1, missing.display().to_string(), false),
            (2, missing.display().to_string(), true),
            (3, "relative.sqlite3".to_string(), true),
        ] {
            let request = json!({
                "id": id,
                "command": "desktop_database_restore_file",
                "args": { "path": path, "approved": approved },
            });
            input.extend(serde_json::to_vec(&request).expect("encode"));
            input.push(b'\n');
        }
        let replies = run(&context(&directory), &input);
        let error = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .and_then(|reply| reply["error"].as_str())
                .unwrap_or_else(|| panic!("no error for {id}: {replies:?}"))
                .to_string()
        };
        assert_eq!(error(1), "database restore requires explicit approval");
        assert_eq!(error(2), "selected backup snapshot does not exist");
        assert_eq!(error(3), "backup paths require an absolute non-root path");
    }

    #[test]
    fn saves_are_named_in_the_picked_folder_and_written_there() {
        let directory = tempfile::tempdir().expect("tempdir");
        let context = context(&directory);
        std::fs::create_dir_all(context.config_path.parent().expect("config dir"))
            .expect("config dir");
        std::fs::write(&context.config_path, "").expect("config");
        let folder = directory.path().join("exports");
        std::fs::create_dir(&folder).expect("folder");
        std::fs::write(folder.join("cortana-slack-token.json"), "{}").expect("taken");
        let request = |id: u64, command: &str, args: Value| {
            let mut line =
                serde_json::to_vec(&json!({ "id": id, "command": command, "args": args }))
                    .expect("encode");
            line.push(b'\n');
            line
        };
        let replies = run(
            &context,
            &[
                request(
                    1,
                    "desktop_save_path_in",
                    json!({ "kind": "slack-token", "folder": folder }),
                ),
                request(
                    2,
                    "desktop_save_path_in",
                    json!({ "kind": "settings-export", "folder": folder }),
                ),
                request(
                    3,
                    "desktop_save_path_in",
                    json!({ "kind": "directory", "folder": folder }),
                ),
            ]
            .concat(),
        );
        let reply = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .expect("reply")
        };
        assert_eq!(
            reply(1)["value"],
            json!(folder.join("cortana-slack-token-2.json"))
        );
        let export = PathBuf::from(reply(2)["value"].as_str().expect("export path"));
        assert_eq!(export.parent(), Some(folder.as_path()));
        assert!(
            export
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(
                    |name| name.starts_with("cortana-settings-") && name.ends_with(".json")
                ),
            "{}",
            export.display()
        );
        assert_eq!(reply(3)["error"], "unsupported save kind");

        let written = run(
            &context,
            &request(4, "desktop_settings_export_file", json!({ "path": export })),
        );
        assert_eq!(written[0]["ok"], true, "{}", written[0]);
        assert_eq!(
            written[0]["value"]["path"],
            json!(export.display().to_string())
        );
        assert!(export.is_file());
    }

    #[test]
    fn backup_writes_only_an_approved_new_snapshot() {
        let directory = tempfile::tempdir_in(
            std::env::temp_dir()
                .canonicalize()
                .expect("canonical tempdir"),
        )
        .expect("tempdir");
        let existing = directory.path().join("cortana-backup.sqlite3");
        std::fs::write(&existing, "").expect("existing snapshot");
        let mut input = Vec::new();
        for (id, path, approved) in [
            (1, directory.path().join("new.sqlite3"), false),
            (2, existing, true),
        ] {
            let request = json!({
                "id": id,
                "command": "desktop_database_backup_file",
                "args": { "path": path, "approved": approved },
            });
            input.extend(serde_json::to_vec(&request).expect("encode"));
            input.push(b'\n');
        }
        let replies = run(&context(&directory), &input);
        let error = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .and_then(|reply| reply["error"].as_str())
                .unwrap_or_else(|| panic!("no error for {id}: {replies:?}"))
                .to_string()
        };
        assert_eq!(error(1), "database backup requires explicit approval");
        assert_eq!(
            error(2),
            "backup destination already exists; choose a new snapshot path"
        );
    }

    #[test]
    fn connector_reconcile_leaves_an_unconfigured_environment_alone() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"id\":1,\"command\":\"desktop_connector_reconcile\"}\n",
        );
        assert_eq!(replies[0]["ok"], true, "{}", replies[0]);
        assert_eq!(replies[0]["value"], Value::Null);
    }

    #[test]
    fn vault_exports_validate_ids_and_approval() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            concat!(
                "{\"id\":1,\"command\":\"desktop_vault_export_start_at\",\"args\":{\"workspaces\":[\"work\"],\"dryRun\":false,\"approved\":false,\"output\":\"/tmp/vault\"}}\n",
                "{\"id\":2,\"command\":\"desktop_vault_export_status\",\"args\":{\"id\":\"../vault\"}}\n",
                "{\"id\":3,\"command\":\"desktop_vault_export_cancel\",\"args\":{\"id\":\"vault-1-1\"}}\n",
            )
            .as_bytes(),
        );
        let error = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .and_then(|reply| reply["error"].as_str())
                .unwrap_or_else(|| panic!("no error for {id}: {replies:?}"))
                .to_string()
        };
        assert_eq!(error(1), "vault export requires explicit approval");
        assert_eq!(error(2), "invalid vault export job id");
        assert_eq!(error(3), "vault export job was not found");
    }

    #[test]
    fn model_download_requires_approval_before_native_work() {
        let directory = tempfile::tempdir().unwrap();
        let request = json!({"id":1,"command":"desktop_model_download","args":{
            "model_id":"Synthetic/Embed","quantization":"fp32","catalog_digest":"a".repeat(64),
            "data_directory_fingerprint":"b".repeat(64),"approved":false
        }})
        .to_string()
            + "\n";
        let replies = run(&context(&directory), request.as_bytes());
        assert_eq!(
            replies[0]["error"],
            "Model download requires explicit approval."
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn model_verification_requires_approval_before_native_work() {
        let directory = tempfile::tempdir().unwrap();
        let request = json!({"id":1,"command":"desktop_model_verify","args":{
            "model_id":"Synthetic/Embed","quantization":"fp32","catalog_digest":"a".repeat(64),
            "data_directory_fingerprint":"b".repeat(64),"approved":false
        }})
        .to_string()
            + "\n";
        let replies = run(&context(&directory), request.as_bytes());
        assert_eq!(
            replies[0]["error"],
            "Model verification requires explicit approval."
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn model_file_jobs_reject_renderer_paths() {
        let directory = tempfile::tempdir().unwrap();
        for command in ["desktop_model_verify", "desktop_model_download"] {
            let request = json!({"id":1,"command":command,"args":{
                "model_id":"Synthetic/Embed","quantization":"fp32","catalog_digest":"a".repeat(64),
                "data_directory_fingerprint":"b".repeat(64),"approved":true,"data_dir":"/arbitrary"
            }})
            .to_string()
                + "\n";
            let replies = run(&context(&directory), request.as_bytes());
            assert!(replies[0]["error"].as_str().unwrap().contains("data_dir"));
        }
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn model_license_acceptance_requires_explicit_approval_before_native_work() {
        let directory = tempfile::tempdir().unwrap();
        let request = json!({"id":1,"command":"desktop_model_license_accept","args":{
            "model_id":"Synthetic/Embed","catalog_digest":"a".repeat(64),
            "data_directory_fingerprint":"b".repeat(64),"approved":false
        }})
        .to_string()
            + "\n";
        let replies = run(&context(&directory), request.as_bytes());
        assert_eq!(
            replies[0]["error"],
            "Model licence acceptance requires explicit approval."
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn model_license_commands_reject_renderer_paths_and_invalid_snapshots() {
        let directory = tempfile::tempdir().unwrap();
        let input=[
            json!({"id":1,"command":"desktop_model_license_accept","args":{"model_id":"Synthetic/Embed","catalog_digest":"a".repeat(64),"data_directory_fingerprint":"b".repeat(64),"approved":true,"data_dir":"/arbitrary"}}),
            json!({"id":2,"command":"desktop_model_license_status","args":{"model_id":"Synthetic/Embed","catalog_digest":"a".repeat(64),"data_dir":"/arbitrary"}}),
            json!({"id":3,"command":"desktop_model_license_status","args":{"model_id":"Synthetic/Embed","catalog_digest":"stale"}}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n")+"\n";
        let replies = run(&context(&directory), input.as_bytes());
        for id in [1, 2] {
            assert!(
                replies.iter().find(|r| r["id"] == id).unwrap()["error"]
                    .as_str()
                    .unwrap()
                    .contains("data_dir")
            );
        }
        assert_eq!(
            replies.iter().find(|r| r["id"] == 3).unwrap()["error"],
            "Invalid model catalog digest."
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn diagnostic_commands_reject_renderer_paths_before_any_native_request() {
        for command in [
            "desktop_runtime_environment_list",
            "desktop_hardware_probe",
            "desktop_model_setup_plan",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let request = json!({"id":1,"command":command,"args":{"data_dir":"/arbitrary"}})
                .to_string()
                + "\n";
            let replies = run(&context(&directory), request.as_bytes());
            assert!(replies[0]["error"].as_str().unwrap().contains("data_dir"));
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn removal_commands_reject_unapproved_requests_and_renderer_paths() {
        let directory = tempfile::tempdir().unwrap();
        let input = [
            json!({"id":1,"command":"desktop_runtime_environment_uninstall","args":{"approved":false,"accept_plan":"unapproved","environment":"a".repeat(64)}}),
            json!({"id":2,"command":"desktop_runtime_environment_uninstall","args":{"approved":true,"accept_plan":"unapproved","environment":"a".repeat(64),"data_dir":"/arbitrary"}}),
            json!({"id":3,"command":"desktop_runtime_environment_uninstall_plan","args":{"environment":"../outside"}}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";
        let replies = run(&context(&directory), input.as_bytes());
        let error = |id: u64| {
            replies.iter().find(|reply| reply["id"] == id).unwrap()["error"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(error(1), "runtime removal requires explicit approval");
        assert!(error(2).contains("data_dir"));
        assert_eq!(error(3), "invalid model environment identifier");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn environment_commands_keep_paths_native_and_require_explicit_approval() {
        let directory = tempfile::tempdir().unwrap();
        let input = [
            json!({"id":1,"command":"desktop_runtime_environment_install","args":{"approved":false,"accept_plan":"unapproved","backend":"cpu"}}),
            json!({"id":2,"command":"desktop_runtime_environment_install","args":{"approved":true,"accept_plan":"unapproved","backend":"cpu","data_dir":"/arbitrary"}}),
            json!({"id":3,"command":"desktop_runtime_environment_plan","args":{"backend":"cpu","resources":"/arbitrary"}}),
            json!({"id":4,"command":"desktop_runtime_environment_plan","args":{"backend":"vulkan"}}),
            json!({"id":5,"command":"desktop_runtime_environment_plan","args":{"backend":"cpu"}}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";
        let replies = run(&context(&directory), input.as_bytes());
        let error = |id: u64| {
            replies.iter().find(|reply| reply["id"] == id).unwrap()["error"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(error(1), "installation requires explicit approval");
        assert!(error(2).contains("data_dir"));
        assert!(error(3).contains("resources"));
        assert!(error(4).contains("vulkan"));
        assert_eq!(error(5), "bundled runtime resources are unavailable");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn bootstrap_commands_bind_paths_to_the_host_and_require_current_approval() {
        let directory = tempfile::tempdir().unwrap();
        let replies = run(&context(&directory), concat!(
            "{\"id\":1,\"command\":\"desktop_runtime_bootstrap_install\",\"args\":{\"approved\":false,\"accept_plan\":\"unapproved\"}}\n",
            "{\"id\":2,\"command\":\"desktop_runtime_bootstrap_install\",\"args\":{\"approved\":true,\"accept_plan\":\"unapproved\",\"archive\":\"/arbitrary\"}}\n",
            "{\"id\":3,\"command\":\"desktop_runtime_bootstrap_plan\",\"args\":{\"data_dir\":\"/arbitrary\"}}\n",
            "{\"id\":4,\"command\":\"desktop_runtime_bootstrap_plan\",\"args\":{}}\n",
        ).as_bytes());
        let error = |id: u64| {
            replies.iter().find(|r| r["id"] == id).unwrap()["error"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(error(1), "installation requires explicit approval");
        assert!(error(2).contains("archive"));
        assert!(error(3).contains("data_dir"));
        assert_eq!(error(4), "bundled runtime resources are unavailable");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn installer_commands_require_approval_and_the_bundled_workspace() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            concat!(
                "{\"id\":1,\"command\":\"desktop_installer_start\",\"args\":{\"tool\":\"uv\",\"approved\":false}}\n",
                "{\"id\":2,\"command\":\"desktop_installer_start\",\"args\":{\"tool\":\"connectors\",\"approved\":true}}\n",
                "{\"id\":3,\"command\":\"desktop_installer_status\",\"args\":{\"id\":\"install-1-1\"}}\n",
                "{\"id\":4,\"command\":\"desktop_installer_cancel\",\"args\":{\"id\":\"../x\"}}\n",
            )
            .as_bytes(),
        );
        let error = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .and_then(|reply| reply["error"].as_str())
                .unwrap_or_else(|| panic!("no error for {id}: {replies:?}"))
                .to_string()
        };
        assert_eq!(error(1), "installation requires explicit approval");
        assert_eq!(
            error(2),
            "connector installation requires the Desktop resource bundle"
        );
        assert_eq!(error(3), "installation job was not found");
        assert_eq!(error(4), "invalid installation job id");
    }

    #[test]
    fn source_commands_check_kinds_approval_and_ids_before_running() {
        let directory = tempfile::tempdir().expect("tempdir");
        let context = context(&directory);
        std::fs::create_dir_all(context.config_path.parent().expect("parent")).expect("dir");
        std::fs::write(
            &context.config_path,
            "[[sources]]\nname = \"work-notes\"\nkind = \"filesystem\"\nenabled = true\nproject = \"work\"\nroot = \"/tmp\"\n",
        )
        .expect("config");
        let replies = run(
            &context,
            concat!(
                "{\"id\":1,\"command\":\"desktop_source_jobs_status\",\"args\":{}}\n",
                "{\"id\":2,\"command\":\"desktop_github_repositories\",\"args\":{\"source\":\"work-notes\"}}\n",
                "{\"id\":3,\"command\":\"desktop_source_initial_sync\",\"args\":{\"source\":\"work-notes\",\"budget\":\"small\",\"operation\":\"execute\",\"planId\":\"plan-1-1\",\"approved\":false}}\n",
                "{\"id\":4,\"command\":\"desktop_source_trial_sync_start\",\"args\":{\"source\":\"work-notes\",\"approved\":false}}\n",
                "{\"id\":5,\"command\":\"desktop_source_validation_status\",\"args\":{\"id\":\"../x\"}}\n",
                "{\"id\":6,\"command\":\"desktop_source_validation_cancel\",\"args\":{\"id\":\"source-1-1\"}}\n",
                "{\"id\":7,\"command\":\"desktop_source_setup_open\",\"args\":{\"source\":\"work-notes\"}}\n",
                "{\"id\":8,\"command\":\"desktop_source_authorization_start\",\"args\":{\"source\":\"work-notes\"}}\n",
                "{\"id\":9,\"command\":\"desktop_source_validation_start\",\"args\":{\"source\":\"work-notes\",\"budget\":\"huge\"}}\n",
                "{\"id\":10,\"command\":\"desktop_buzz_communities\",\"args\":{\"source\":\"missing\"}}\n",
                "{\"id\":11,\"command\":\"desktop_source_emptied_remove_start\",\"args\":{\"source\":\"work-notes\",\"approved\":false}}\n",
            )
            .as_bytes(),
        );
        let reply = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .unwrap_or_else(|| panic!("no reply for {id}: {replies:?}"))
                .clone()
        };
        let error = |id: u64| reply(id)["error"].as_str().unwrap_or_default().to_string();
        assert_eq!(reply(1)["value"], json!([]));
        assert_eq!(
            error(2),
            "repository discovery is available only for GitHub sources"
        );
        assert_eq!(error(3), "initial sync requires explicit plan confirmation");
        assert_eq!(error(4), "trial sync requires explicit approval");
        assert_eq!(error(5), "source validation job id is invalid");
        assert_eq!(error(6), "source job was not found");
        assert_eq!(error(7), "this source does not have a setup handoff");
        assert!(error(8).starts_with("browser authorization is available only"));
        assert!(error(9).starts_with("invalid arguments for desktop_source_validation_start"));
        assert_eq!(error(10), "configured source `missing` was not found");
        assert_eq!(
            error(11),
            "removing a source's documents requires explicit approval"
        );
    }

    #[test]
    fn readiness_and_provider_commands_validate_before_running() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            concat!(
                "{\"id\":1,\"command\":\"desktop_embedding_generation_migrate\",\"args\":{\"from\":\"local:model\",\"approved\":false}}\n",
                "{\"id\":2,\"command\":\"desktop_embedding_generation_migrate\",\"args\":{\"from\":\"\",\"approved\":true}}\n",
                "{\"id\":3,\"command\":\"desktop_provider_models\",\"args\":{\"kind\":\"chat\"}}\n",
                "{\"id\":4,\"command\":\"desktop_readiness_scan\",\"args\":{}}\n",
            )
            .as_bytes(),
        );
        let reply = |id: u64| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .unwrap_or_else(|| panic!("no reply for {id}: {replies:?}"))
                .clone()
        };
        assert_eq!(
            reply(1)["error"],
            "embedding generation migration requires explicit approval"
        );
        assert_eq!(
            reply(2)["error"],
            "embedding fingerprint must contain 1 to 512 bytes"
        );
        assert_eq!(
            reply(3)["error"],
            "provider model discovery supports only embedding and query providers"
        );
        // Without a runtime the scan still answers, reporting it unavailable.
        let scan = &reply(4)["value"];
        assert_eq!(scan["tools"][0]["id"], "cortana");
        assert_eq!(scan["tools"][0]["available"], false);
        assert_eq!(scan["tools_ready"], false);
        assert!(
            scan["core_error"]
                .as_str()
                .unwrap_or_default()
                .contains("reinstall")
        );
    }
}
