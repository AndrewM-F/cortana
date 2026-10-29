use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use serde_json::Value;
use tauri::{
    AppHandle, Manager, State, Wry,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_autostart::ManagerExt;

use cortana_desktop_core::{
    info::DesktopInfo,
    links,
    runtime::{
        BackendClient, DocumentListRequest, GraphRequest, MemoryListRequest, RetrievalRequest,
    },
    schedule, settings,
};

mod backups;
mod installer;
mod job_support;
mod paths;
mod provider_models;
mod readiness;
mod scheduled_services;
mod services;
mod source_jobs;
mod updater;
mod vault_exports;

const MAIN_WINDOW: &str = "main";
static QUITTING: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
struct TrayStatus {
    health: MenuItem<Wry>,
    corpus: MenuItem<Wry>,
    ingestion: MenuItem<Wry>,
    source_jobs: MenuItem<Wry>,
}

#[tauri::command]
async fn brain_status(backend: State<'_, BackendClient>) -> Result<Value, String> {
    backend.status().await
}

#[tauri::command]
async fn brain_answer(
    backend: State<'_, BackendClient>,
    request: RetrievalRequest,
) -> Result<Value, String> {
    backend.answer(request).await
}

#[tauri::command]
async fn brain_context(
    backend: State<'_, BackendClient>,
    request: RetrievalRequest,
) -> Result<Value, String> {
    backend.context(request).await
}

#[tauri::command]
async fn brain_reflect(backend: State<'_, BackendClient>, request: Value) -> Result<Value, String> {
    backend.reflect(request).await
}

#[tauri::command]
async fn brain_memory_candidates(
    backend: State<'_, BackendClient>,
    request: MemoryListRequest,
) -> Result<Value, String> {
    backend.memory_candidates(request).await
}

#[tauri::command]
async fn brain_memory_derived(
    backend: State<'_, BackendClient>,
    request: MemoryListRequest,
) -> Result<Value, String> {
    backend.memory_derived(request).await
}

#[tauri::command]
async fn brain_memory_export(
    backend: State<'_, BackendClient>,
    request: MemoryListRequest,
) -> Result<Value, String> {
    backend.memory_export(request).await
}

#[tauri::command]
async fn brain_memory_candidate_action(
    backend: State<'_, BackendClient>,
    id: String,
    action: String,
    request: Option<Value>,
) -> Result<Value, String> {
    backend.memory_candidate_action(id, action, request).await
}

#[tauri::command]
async fn brain_memory_consolidation_control(
    backend: State<'_, BackendClient>,
    action: String,
) -> Result<Value, String> {
    backend.memory_consolidation_control(action).await
}

#[tauri::command]
async fn brain_documents(
    backend: State<'_, BackendClient>,
    request: DocumentListRequest,
) -> Result<Value, String> {
    backend.documents(request).await
}

#[tauri::command]
async fn brain_graph(
    backend: State<'_, BackendClient>,
    request: GraphRequest,
) -> Result<Value, String> {
    backend.graph(request).await
}

#[tauri::command]
async fn brain_document(backend: State<'_, BackendClient>, id: String) -> Result<Value, String> {
    backend.document(id).await
}

#[tauri::command]
async fn brain_audit(backend: State<'_, BackendClient>, limit: usize) -> Result<Value, String> {
    backend.audit(limit).await
}

#[tauri::command]
fn desktop_audit(limit: usize) -> Result<Vec<Value>, String> {
    settings::desktop_audit_events(limit)
}

#[tauri::command]
fn desktop_project_open() -> Result<(), String> {
    links::open_project()
}

#[tauri::command]
fn desktop_secret_file_open() -> Result<(), String> {
    links::open_secret_file(&settings::default_config_path())
}

#[tauri::command]
fn desktop_url_open(url: String) -> Result<(), String> {
    links::open_url(&settings::default_config_path(), &url)
}

#[tauri::command]
fn desktop_info<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> DesktopInfo {
    cortana_desktop_core::info::desktop_info(
        env!("CARGO_PKG_VERSION"),
        app.autolaunch().is_enabled().unwrap_or(false),
    )
}

#[tauri::command]
fn desktop_autostart_set(app: AppHandle, enabled: bool) -> Result<DesktopInfo, String> {
    if enabled {
        app.autolaunch()
            .enable()
            .map_err(|error| format!("enable Desktop at login: {error}"))?;
    } else {
        app.autolaunch()
            .disable()
            .map_err(|error| format!("disable Desktop at login: {error}"))?;
    }
    let event = serde_json::json!({
        "at_unix_seconds": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        "event": "desktop.autostart.changed",
        "enabled": enabled,
        "secret_values_recorded": false,
    });
    let _ = settings::append_audit_event(&settings::default_config_path(), &event);
    Ok(desktop_info(app))
}

#[tauri::command]
async fn desktop_services_status<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<services::ServiceReport, String> {
    services::status(&app).await
}

#[tauri::command]
async fn desktop_services_install<R: tauri::Runtime>(
    app: AppHandle<R>,
    approved: bool,
) -> Result<services::ServiceReport, String> {
    scheduled_services::install_core(&app, approved).await
}

#[tauri::command]
async fn desktop_services_install_sync<R: tauri::Runtime>(
    app: AppHandle<R>,
    approved: bool,
) -> Result<services::ServiceReport, String> {
    scheduled_services::install_sync(&app, approved).await
}

#[tauri::command]
fn desktop_schedule_get() -> Result<schedule::ScheduleSettings, String> {
    schedule::load(&settings::default_config_path())
}

#[tauri::command]
fn desktop_schedule_save(
    schedule: schedule::ScheduleSettings,
) -> Result<schedule::ScheduleSettings, String> {
    schedule::save(&settings::default_config_path(), schedule)
}

#[tauri::command]
async fn desktop_service_action<R: tauri::Runtime>(
    app: AppHandle<R>,
    service: String,
    action: String,
    approved: bool,
) -> Result<services::ServiceReport, String> {
    services::action(&app, &service, &action, approved).await
}

#[tauri::command]
async fn desktop_services_action_all<R: tauri::Runtime>(
    app: AppHandle<R>,
    action: String,
    approved: bool,
) -> Result<services::ServiceReport, String> {
    services::action_all(&app, &action, approved).await
}

#[tauri::command]
async fn desktop_database_backup<R: tauri::Runtime>(
    app: AppHandle<R>,
    approved: bool,
) -> Result<Option<backups::DatabaseActionResult>, String> {
    backups::backup(&app, approved).await
}

#[tauri::command]
async fn desktop_database_restore<R: tauri::Runtime>(
    app: AppHandle<R>,
    approved: bool,
) -> Result<Option<backups::DatabaseActionResult>, String> {
    backups::restore(&app, approved).await
}

#[tauri::command]
fn desktop_update_status(updater: State<'_, updater::UpdaterState>) -> updater::UpdateSnapshot {
    updater.status()
}

#[tauri::command]
fn desktop_update_channel<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<String, String> {
    Ok(updater::read_channel(&app).as_str().to_string())
}

#[tauri::command]
fn desktop_update_channel_save<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    channel: String,
) -> Result<String, String> {
    let parsed = updater::UpdateChannel::parse(&channel)
        .ok_or_else(|| "unknown update channel".to_string())?;
    updater::save_channel(&app, parsed)?;
    Ok(parsed.as_str().to_string())
}

#[tauri::command]
async fn desktop_update_check<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    updater: State<'_, updater::UpdaterState>,
) -> Result<updater::UpdateSnapshot, String> {
    updater.check(&app).await
}

#[tauri::command]
async fn desktop_update_install<R: tauri::Runtime>(
    app: AppHandle<R>,
    updater: State<'_, updater::UpdaterState>,
    expected_version: String,
    approved: bool,
    restart: bool,
) -> Result<updater::UpdateSnapshot, String> {
    updater
        .install(&app, &expected_version, approved, restart)
        .await
}

#[tauri::command]
async fn desktop_update_cancel(
    updater: State<'_, updater::UpdaterState>,
) -> Result<updater::UpdateSnapshot, String> {
    updater.cancel().await
}

#[tauri::command]
fn desktop_settings_get() -> Result<settings::SettingsSnapshot, String> {
    settings::load()
}

#[tauri::command]
fn desktop_settings_save(
    update: settings::SettingsUpdate,
) -> Result<settings::SettingsSnapshot, String> {
    settings::save(update)
}

#[tauri::command]
fn desktop_secret_storage_migrate(
    approved: bool,
) -> Result<settings::SecretStorageMigration, String> {
    settings::migrate_secrets_to_secure_storage(&settings::default_config_path(), approved)
}

#[tauri::command]
async fn desktop_settings_export(
    app: AppHandle,
) -> Result<Option<settings::PortableExport>, String> {
    let Some(path) = paths::pick(app, "settings-export").await? else {
        return Ok(None);
    };
    settings::export_portable(std::path::Path::new(&path)).map(Some)
}

#[tauri::command]
async fn desktop_settings_import(
    app: AppHandle,
) -> Result<Option<settings::PortableImport>, String> {
    let Some(path) = paths::pick(app, "settings-import").await? else {
        return Ok(None);
    };
    settings::import_portable(std::path::Path::new(&path)).map(Some)
}

#[tauri::command]
async fn desktop_vault_export_start(
    app: AppHandle,
    exports: State<'_, vault_exports::VaultExportState>,
    workspaces: Vec<String>,
    dry_run: bool,
    approved: bool,
) -> Result<Option<vault_exports::VaultExportSnapshot>, String> {
    exports.start(&app, workspaces, dry_run, approved).await
}

#[tauri::command]
fn desktop_vault_export_status(
    exports: State<'_, vault_exports::VaultExportState>,
    id: String,
) -> Result<vault_exports::VaultExportSnapshot, String> {
    exports.status(&id)
}

#[tauri::command]
fn desktop_vault_export_cancel(
    exports: State<'_, vault_exports::VaultExportState>,
    id: String,
) -> Result<vault_exports::VaultExportSnapshot, String> {
    exports.cancel(&id)
}

#[tauri::command]
fn desktop_installer_start(
    app: AppHandle,
    installer: State<'_, installer::InstallerState>,
    tool: String,
    approved: bool,
) -> Result<installer::InstallJobSnapshot, String> {
    installer.start_with_app(Some(&app), &tool, approved)
}

#[tauri::command]
fn desktop_installer_status(
    installer: State<'_, installer::InstallerState>,
    id: String,
) -> Result<installer::InstallJobSnapshot, String> {
    installer.status(&id)
}

#[tauri::command]
fn desktop_installer_cancel(
    installer: State<'_, installer::InstallerState>,
    id: String,
) -> Result<installer::InstallJobSnapshot, String> {
    installer.cancel(&id)
}

#[tauri::command]
fn desktop_source_validation_start<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    jobs: State<'_, source_jobs::SourceJobState>,
    source: String,
    budget: Option<source_jobs::InitialSyncBudget>,
) -> Result<source_jobs::SourceJobSnapshot, String> {
    jobs.start_validation(&app, &source, budget)
}

#[tauri::command]
fn desktop_source_connection_check_start<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    jobs: State<'_, source_jobs::SourceJobState>,
    source: String,
) -> Result<source_jobs::SourceJobSnapshot, String> {
    jobs.start_connection_check(&app, &source)
}

#[tauri::command]
fn desktop_source_authorization_start<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    jobs: State<'_, source_jobs::SourceJobState>,
    source: String,
) -> Result<source_jobs::SourceJobSnapshot, String> {
    jobs.start_authorization(&app, &source)
}

#[tauri::command]
fn desktop_source_trial_sync_start(
    app: AppHandle,
    jobs: State<'_, source_jobs::SourceJobState>,
    source: String,
    approved: bool,
) -> Result<source_jobs::SourceJobSnapshot, String> {
    jobs.start_trial_sync(&app, &source, approved)
}

#[tauri::command]
fn desktop_source_setup_open(source: String) -> Result<source_jobs::SetupOpenOutcome, String> {
    source_jobs::open_setup(&source)
}

#[tauri::command]
async fn desktop_github_repositories<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    source: String,
) -> Result<Value, String> {
    source_jobs::list_github_repositories(&app, &source).await
}

#[tauri::command]
async fn desktop_discord_channels<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    source: String,
) -> Result<Value, String> {
    source_jobs::list_discord_channels(&app, &source).await
}

#[tauri::command]
async fn desktop_discord_servers<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    source: String,
) -> Result<Value, String> {
    source_jobs::list_discord_servers(&app, &source).await
}

#[tauri::command]
async fn desktop_slack_workspaces<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    source: String,
) -> Result<Value, String> {
    source_jobs::list_slack_workspaces(&app, &source).await
}

#[tauri::command]
async fn desktop_buzz_communities<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    source: String,
) -> Result<Value, String> {
    source_jobs::list_buzz_communities(&app, &source).await
}

#[tauri::command]
fn desktop_source_initial_sync<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    jobs: State<'_, source_jobs::SourceJobState>,
    source: String,
    budget: source_jobs::InitialSyncBudget,
    operation: source_jobs::InitialSyncOperation,
    plan_id: String,
    approved: bool,
) -> Result<source_jobs::InitialSyncOutcome, String> {
    match operation {
        source_jobs::InitialSyncOperation::Plan => jobs
            .plan_initial_sync(&source, budget)
            .map(source_jobs::InitialSyncOutcome::Plan),
        source_jobs::InitialSyncOperation::Execute => jobs
            .execute_initial_sync(&app, &source, budget, &plan_id, approved)
            .map(source_jobs::InitialSyncOutcome::Job),
    }
}

#[tauri::command]
fn desktop_source_validation_status(
    jobs: State<'_, source_jobs::SourceJobState>,
    id: String,
) -> Result<source_jobs::SourceJobSnapshot, String> {
    jobs.status(&id)
}

#[tauri::command]
fn desktop_source_jobs_status(
    jobs: State<'_, source_jobs::SourceJobState>,
) -> Result<Vec<source_jobs::SourceJobSnapshot>, String> {
    jobs.snapshots()
}

#[tauri::command]
fn desktop_source_validation_cancel(
    jobs: State<'_, source_jobs::SourceJobState>,
    id: String,
) -> Result<source_jobs::SourceJobSnapshot, String> {
    jobs.cancel(&id)
}

#[tauri::command]
async fn desktop_provider_models<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    kind: String,
) -> Result<Value, String> {
    provider_models::list_provider_models(&app, &kind).await
}

#[tauri::command]
async fn desktop_readiness_scan(app: AppHandle) -> readiness::ReadinessSnapshot {
    readiness::scan(&app).await
}

#[tauri::command]
async fn desktop_embedding_generation_migrate<R: tauri::Runtime>(
    app: AppHandle<R>,
    from: String,
    approved: bool,
) -> Result<String, String> {
    if !approved {
        return Err("embedding generation migration requires explicit approval".into());
    }
    readiness::migrate_embedding_generation(&app, &from).await
}

#[tauri::command]
async fn desktop_path_pick<R: tauri::Runtime>(
    app: AppHandle<R>,
    kind: String,
) -> Result<Option<String>, String> {
    paths::pick(app, &kind).await
}

fn show_main_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let window = app.get_webview_window(MAIN_WINDOW).or_else(|| {
        let config = app
            .config()
            .app
            .windows
            .iter()
            .find(|window| window.label == MAIN_WINDOW)?;
        match tauri::WebviewWindowBuilder::from_config(app, config)
            .and_then(|builder| builder.build())
        {
            Ok(window) => Some(window),
            Err(error) => {
                eprintln!("create configured Cortana window: {error}");
                None
            }
        }
    });
    if let Some(window) = window {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Tray menu dispatch. Extracted from the tray builder so the "show"
/// wiring and the explicit-quit flag handoff are testable over the mock
/// runtime. The "quit" arm needs a real event loop (`app.exit`), so it is
/// exercised only by manual acceptance on a real desktop session.
fn on_tray_menu_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, event_id: &str) {
    match event_id {
        "show" => show_main_window(app),
        "quit" => {
            QUITTING.store(true, Ordering::SeqCst);
            app.exit(0);
        }
        _ => {}
    }
}

/// Close policy for the tray-resident app: while the tray is running, closing
/// the main window hides it instead of quitting; an explicit tray quit clears
/// the flag so a later close request is allowed through and the app exits.
fn should_hide_main_window_on_close(window_label: &str, quitting: bool) -> bool {
    window_label == MAIN_WINDOW && !quitting
}

fn install_tray(app: &mut tauri::App) -> tauri::Result<TrayStatus> {
    let health = MenuItem::with_id(app, "health", "Runtime: checking", false, None::<&str>)?;
    let corpus = MenuItem::with_id(app, "corpus", "Corpus: checking", false, None::<&str>)?;
    let ingestion =
        MenuItem::with_id(app, "ingestion", "Ingestion: checking", false, None::<&str>)?;
    let source_jobs = MenuItem::with_id(
        app,
        "source-jobs",
        "Source jobs: checking",
        false,
        None::<&str>,
    )?;
    let show = MenuItem::with_id(app, "show", "Show Cortana", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Cortana Desktop", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&health, &corpus, &ingestion, &source_jobs, &show, &quit],
    )?;

    let mut builder = TrayIconBuilder::with_id("cortana")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip("Cortana second brain")
        .on_menu_event(|app, event| on_tray_menu_event(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    builder.build(app)?;

    Ok(TrayStatus {
        health,
        corpus,
        ingestion,
        source_jobs,
    })
}

fn ingestion_label(status: &Value) -> String {
    let runs = status
        .get("sync_runs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let running = runs
        .iter()
        .filter(|run| run.get("status").and_then(Value::as_str) == Some("running"))
        .count();
    if running > 0 {
        return format!("Ingestion: {running} running");
    }
    let attention = runs
        .iter()
        .filter(|run| {
            matches!(
                run.get("status").and_then(Value::as_str),
                Some("failed" | "cancelled" | "budget_exceeded")
            )
        })
        .count();
    if attention > 0 {
        return format!("Ingestion: {attention} need attention");
    }
    if status
        .get("ingestion")
        .and_then(|value| value.get("scheduled"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        "Ingestion: scheduled".into()
    } else {
        "Ingestion: manual".into()
    }
}

async fn refresh_tray(
    backend: &BackendClient,
    jobs: &source_jobs::SourceJobState,
    tray: &TrayStatus,
) {
    let source_label = jobs
        .snapshots()
        .map(|snapshots| source_jobs_label(&snapshots))
        .unwrap_or_else(|_| "Source jobs: unavailable".to_string());
    let _ = tray.source_jobs.set_text(source_label);
    match backend.status().await {
        Ok(status) => {
            let documents = status
                .get("documents")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            let chunks = status
                .get("chunks")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            let _ = tray.health.set_text("Runtime: online");
            let _ = tray
                .corpus
                .set_text(format!("Corpus: {documents} docs · {chunks} chunks"));
            let _ = tray.ingestion.set_text(ingestion_label(&status));
        }
        Err(_) => {
            let _ = tray.health.set_text("Runtime: offline");
            let _ = tray.corpus.set_text("Corpus: unavailable");
            let _ = tray.ingestion.set_text("Ingestion: unavailable");
        }
    }
}

fn source_jobs_label(snapshots: &[source_jobs::SourceJobSnapshot]) -> String {
    let active = snapshots
        .iter()
        .filter(|job| matches!(job.status, "running" | "cancelling"))
        .count();
    if active > 0 {
        return format!("Source jobs: {active} active");
    }

    // Snapshots are newest first. Count only the latest terminal result for
    // each source so an old failure does not keep the tray in an attention
    // state after a later successful run.
    let mut seen_sources = BTreeSet::new();
    let attention = snapshots
        .iter()
        .filter(|job| seen_sources.insert((job.project.as_str(), job.source.as_str())))
        .filter(|job| matches!(job.status, "failed" | "cancelled" | "budget_exceeded"))
        .count();
    if attention > 0 {
        format!("Source jobs: {attention} need attention")
    } else {
        "Source jobs: idle".to_string()
    }
}

fn app_context() -> tauri::Context<Wry> {
    tauri::generate_context!()
}

pub fn run() {
    let backend = BackendClient::new().expect("build loopback Cortana client");
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(backend.clone())
        .manage(installer::InstallerState::default())
        .manage(source_jobs::SourceJobState::default())
        .manage(updater::UpdaterState::default())
        .manage(vault_exports::VaultExportState::default())
        .invoke_handler(tauri::generate_handler![
            brain_status,
            brain_answer,
            brain_context,
            brain_reflect,
            brain_memory_candidates,
            brain_memory_candidate_action,
            brain_memory_consolidation_control,
            brain_memory_derived,
            brain_memory_export,
            brain_documents,
            brain_document,
            brain_graph,
            brain_audit,
            desktop_audit,
            desktop_project_open,
            desktop_secret_file_open,
            desktop_url_open,
            desktop_info,
            desktop_autostart_set,
            desktop_services_status,
            desktop_services_install,
            desktop_services_install_sync,
            desktop_schedule_get,
            desktop_schedule_save,
            desktop_service_action,
            desktop_services_action_all,
            desktop_database_backup,
            desktop_database_restore,
            desktop_update_status,
            desktop_update_channel,
            desktop_update_channel_save,
            desktop_update_check,
            desktop_update_install,
            desktop_update_cancel,
            desktop_settings_get,
            desktop_settings_save,
            desktop_secret_storage_migrate,
            desktop_settings_export,
            desktop_settings_import,
            desktop_vault_export_start,
            desktop_vault_export_status,
            desktop_vault_export_cancel,
            desktop_path_pick,
            desktop_readiness_scan,
            desktop_embedding_generation_migrate,
            desktop_installer_start,
            desktop_installer_status,
            desktop_installer_cancel,
            desktop_source_validation_start,
            desktop_source_connection_check_start,
            desktop_source_authorization_start,
            desktop_source_trial_sync_start,
            desktop_source_setup_open,
            desktop_github_repositories,
            desktop_discord_channels,
            desktop_provider_models,
            desktop_discord_servers,
            desktop_slack_workspaces,
            desktop_buzz_communities,
            desktop_source_initial_sync,
            desktop_source_validation_status,
            desktop_source_jobs_status,
            desktop_source_validation_cancel
        ])
        .setup(move |app| {
            let tray = install_tray(app)?;
            // Keep the configured primary window visible when the app is
            // launched directly by an installer, LaunchServices, or the
            // native acceptance harness. The tray remains available for
            // reopening it after the user closes it.
            show_main_window(app.handle());
            let backend = backend.clone();
            let jobs = app.state::<source_jobs::SourceJobState>().inner().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    refresh_tray(&backend, &jobs, &tray).await;
                    tokio::time::sleep(Duration::from_secs(15)).await;
                }
            });
            let app_handle = app.handle().clone();
            let installer = app.state::<installer::InstallerState>().inner().clone();
            tauri::async_runtime::spawn(async move {
                // Only a previously configured connector environment may be
                // repaired without asking: a true first run must wait for
                // explicit approval from System readiness.
                if readiness::connector_needs_reconcile(&app_handle).await
                    && settings::connector_command_configured()
                    && let Err(error) =
                        installer.start_with_app(Some(&app_handle), "connectors", true)
                {
                    eprintln!(
                        "automatic connector environment reconciliation could not start: {error}"
                    );
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if should_hide_main_window_on_close(window.label(), QUITTING.load(Ordering::SeqCst))
                && let tauri::WindowEvent::CloseRequested { api, .. } = event
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(app_context())
        .expect("run Cortana desktop");
}

#[cfg(test)]
mod tests {
    use super::*;

    // Native acceptance suite.
    //
    // These tests drive the production Tauri command handlers through
    // `tauri::test::MockRuntime` IPC dispatch — the same typed command surface
    // the webview uses — with all state confined to temporary config, secret,
    // and data directories (`CORTANA_CONFIG` override). Sidecar-backed tests
    // spawn the real bundled `cortana` CLI and skip with a note when the
    // sidecar has not been prepared (`bun run desktop:test:native` prepares
    // it). No test performs network requests or touches host configuration.
    //
    // Platform-only boundaries that the headless harness deliberately does
    // not fake (they need a real desktop session / OS): native file dialogs
    // (settings import/export, path picking), window/tray GUI creation and
    // close-request events, autostart enable/disable writes, OAuth browser
    // flows, OS service installation, and signed update download/install.

    fn ipc_request(command: &str) -> tauri::webview::InvokeRequest {
        ipc_request_with(command, tauri::ipc::InvokeBody::default())
    }

    fn ipc_request_with(
        command: &str,
        body: tauri::ipc::InvokeBody,
    ) -> tauri::webview::InvokeRequest {
        tauri::webview::InvokeRequest {
            cmd: command.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: if cfg!(any(windows, target_os = "android")) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .expect("mock Tauri URL"),
            body,
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        }
    }

    use serde_json::json;
    use std::{
        env,
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
        sync::Mutex,
    };

    /// Process-wide environment mutation is a global side effect in Rust tests.
    ///
    /// The production code resolves the settings root through `settings::default_config_path`,
    /// which reads `CORTANA_CONFIG` when set. That makes path injection feasible only via
    /// this variable in tests. We therefore serialize env reads/writes in-process so the
    /// override stays scoped to this test and can be deterministic for tests running in the
    /// same process; this cannot protect against cross-process test invocation with a shared
    /// process environment.
    static CORTANA_CONFIG_LOCK: Mutex<()> = Mutex::new(());

    struct CortanaConfigScope {
        previous: Option<OsString>,
    }

    impl CortanaConfigScope {
        fn with(path: &Path) -> Self {
            let previous = env::var_os("CORTANA_CONFIG");
            // SAFETY: environment mutation is process-global; guarded by `CORTANA_CONFIG_LOCK`
            // and restored on scope drop.
            unsafe { env::set_var("CORTANA_CONFIG", path) };
            Self { previous }
        }
    }

    impl Drop for CortanaConfigScope {
        fn drop(&mut self) {
            // SAFETY: environment mutation is process-global; guarded by `CORTANA_CONFIG_LOCK`
            // and restored here for this scope.
            match self.previous.clone() {
                Some(previous) => unsafe { env::set_var("CORTANA_CONFIG", previous) },
                None => unsafe { env::remove_var("CORTANA_CONFIG") },
            }
        }
    }

    fn with_cortana_config_override<T, F>(path: &Path, operation: F) -> T
    where
        F: FnOnce() -> T,
    {
        let _lock = CORTANA_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _scope = CortanaConfigScope::with(path);
        operation()
    }

    /// Mock app used by the native acceptance suite.
    ///
    /// Registers the same plugins the production `run()` builder uses where
    /// they are safe headlessly: the shell plugin (so sidecar commands can
    /// spawn the real bundled CLI) and the updater plugin (configured with
    /// empty endpoints so checks fail closed deterministically instead of
    /// hitting the network).
    fn ipc_test_app() -> tauri::App<tauri::test::MockRuntime> {
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().plugins.0.insert(
            "updater".into(),
            serde_json::json!({ "endpoints": [], "pubkey": "" }),
        );
        tauri::test::mock_builder()
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                None,
            ))
            .plugin(tauri_plugin_shell::init())
            .plugin(tauri_plugin_updater::Builder::new().build())
            .manage(updater::UpdaterState::default())
            .manage(source_jobs::SourceJobState::default())
            .invoke_handler(tauri::generate_handler![
                desktop_schedule_get,
                desktop_schedule_save,
                desktop_services_status,
                desktop_info,
                desktop_settings_get,
                desktop_settings_save,
                desktop_secret_storage_migrate,
                desktop_source_authorization_start,
                desktop_source_initial_sync,
                desktop_source_setup_open,
                desktop_github_repositories,
                desktop_discord_channels,
                desktop_provider_models,
                desktop_discord_servers,
                desktop_slack_workspaces,
                desktop_buzz_communities,
                desktop_source_jobs_status,
                desktop_source_validation_cancel,
                desktop_source_validation_start,
                desktop_source_connection_check_start,
                desktop_source_validation_status,
                desktop_services_install,
                desktop_services_install_sync,
                desktop_service_action,
                desktop_services_action_all,
                desktop_database_backup,
                desktop_database_restore,
                desktop_embedding_generation_migrate,
                desktop_update_check,
                desktop_update_channel,
                desktop_update_channel_save,
                desktop_update_install,
                desktop_update_cancel,
                desktop_update_status,
                brain_memory_candidates,
                brain_memory_candidate_action,
                brain_memory_consolidation_control,
                brain_memory_derived,
                brain_memory_export
            ])
            .build(context)
            .expect("build mock desktop app")
    }

    fn invoke_json<W>(webview: &W, command: &str) -> Result<Value, Value>
    where
        W: AsRef<tauri::Webview<tauri::test::MockRuntime>>,
    {
        tauri::test::get_ipc_response(webview, ipc_request(command)).map(|body| {
            body.deserialize::<Value>()
                .expect("deserialize IPC response")
        })
    }

    fn invoke_json_with<W>(webview: &W, command: &str, payload: Value) -> Result<Value, Value>
    where
        W: AsRef<tauri::Webview<tauri::test::MockRuntime>>,
    {
        tauri::test::get_ipc_response(webview, ipc_request_with(command, payload.into())).map(
            |body| {
                body.deserialize::<Value>()
                    .expect("deserialize IPC response")
            },
        )
    }

    /// Mirrors the shell plugin's sidecar resolution: next to the test
    /// executable (up one level when cargo placed the test binary in `deps`).
    /// `prepare:sidecar` stores the host binary in the root target directory,
    /// while this standalone Tauri crate may use its own target directory.
    /// Copy it into the path the shell plugin resolves so the acceptance test
    /// exercises the real CLI rather than silently skipping it.
    fn bundled_sidecar_available() -> bool {
        let exe = std::env::current_exe().expect("current test executable");
        let directory = exe.parent().expect("test executable parent");
        let base = if directory.ends_with("deps") {
            directory.parent().unwrap_or(directory)
        } else {
            directory
        };
        let sidecar = if cfg!(windows) {
            base.join("cortana.exe")
        } else {
            base.join("cortana")
        };
        if sidecar.is_file() {
            return true;
        }
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let binaries = manifest.join("binaries");
        let candidate = fs::read_dir(&binaries)
            .ok()
            .into_iter()
            .flat_map(|entries| entries.flatten())
            .map(|entry| entry.path())
            .find(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("cortana-"))
            });
        let Some(candidate) = candidate else {
            return false;
        };
        if let Some(parent) = sidecar.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::copy(candidate, &sidecar).is_ok() && sidecar.is_file()
    }

    /// Bounded polling helper for source job status over IPC. The production
    /// watcher drives the real sidecar on the global async runtime, so the
    /// test thread only observes the typed command surface.
    fn wait_for_terminal_job<W>(webview: &W, id: &str, timeout: std::time::Duration) -> Value
    where
        W: AsRef<tauri::Webview<tauri::test::MockRuntime>>,
    {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let response = invoke_json_with(
                webview,
                "desktop_source_validation_status",
                json!({ "id": id }),
            )
            .expect("source job status IPC");
            let status = response["status"].as_str().expect("job status string");
            if !matches!(status, "running" | "cancelling") {
                return response;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "source job `{id}` did not finish within {timeout:?}: {response}"
            );
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    /// Temp config + data dir + filesystem source root for acceptance tests.
    /// All side effects stay inside the temp directory; the CLI sidecar reads
    /// the same file through the inherited `CORTANA_CONFIG` override.
    struct NativeFixture {
        _temp: tempfile::TempDir,
        config: PathBuf,
        data_dir: PathBuf,
        root: PathBuf,
    }

    fn toml_string(value: &str) -> String {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }

    fn filesystem_fixture(source_name: &str, enabled: bool) -> NativeFixture {
        let temp = tempfile::tempdir().expect("temporary fixture directory");
        let config_dir = temp.path().join("cortana");
        fs::create_dir_all(&config_dir).expect("fixture config directory");
        let config = config_dir.join("config.toml");
        let data_dir = config_dir.join("data");
        let root = config_dir.join("notes");
        fs::create_dir_all(&root).expect("fixture source root");
        fs::write(
            &config,
            format!(
                "data_dir = {}\n\n[query]\napi_key_env = \"CORTANA_TEST_QUERY_API_KEY\"\n\n[[sources]]\nname = {}\nkind = \"filesystem\"\nenabled = {}\nproject = \"work\"\nroot = {}\n",
                toml_string(&data_dir.display().to_string()),
                toml_string(source_name),
                enabled,
                toml_string(&root.display().to_string()),
            ),
        )
        .expect("fixture config");
        NativeFixture {
            _temp: temp,
            config,
            data_dir,
            root,
        }
    }

    #[test]
    fn native_ipc_dispatches_source_job_status() {
        let app = ipc_test_app();
        let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
            .build()
            .expect("build mock desktop window");

        let response = invoke_json(&window, "desktop_source_jobs_status").expect("IPC response");
        assert_eq!(response, Value::Array(Vec::new()));
    }

    #[test]
    fn native_ipc_dispatches_default_schedule_when_missing() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");

        with_cortana_config_override(&config_path, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let response = invoke_json(&window, "desktop_schedule_get").expect("IPC response");
            assert_eq!(response["sync_interval_seconds"], 900);
            assert_eq!(response["backup_interval_seconds"], 86400);
        });
    }

    #[test]
    fn native_ipc_dispatches_idle_update_status_without_restart() {
        let app = ipc_test_app();
        let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
            .build()
            .expect("build mock desktop window");

        let response = invoke_json(&window, "desktop_update_status").expect("IPC response");
        assert_eq!(response["phase"], "idle");
        assert_eq!(response["restart_required"], false);
    }

    #[test]
    fn native_destructive_commands_require_explicit_approval_over_ipc() {
        let app = ipc_test_app();
        let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
            .build()
            .expect("build mock desktop window");

        let cases = [
            (
                "desktop_services_install",
                json!({ "approved": false }),
                "service installation requires explicit approval",
            ),
            (
                "desktop_services_install_sync",
                json!({ "approved": false }),
                "recurring sync installation requires explicit approval",
            ),
            (
                "desktop_service_action",
                json!({ "service": "server", "action": "stop", "approved": false }),
                "service action requires explicit approval",
            ),
            (
                "desktop_services_action_all",
                json!({ "action": "stop", "approved": false }),
                "whole-app service action requires explicit approval",
            ),
            (
                "desktop_database_backup",
                json!({ "approved": false }),
                "database backup requires explicit approval",
            ),
            (
                "desktop_database_restore",
                json!({ "approved": false }),
                "database restore requires explicit approval",
            ),
            (
                "desktop_update_install",
                json!({ "expectedVersion": "0.56.3", "approved": false, "restart": false }),
                "update installation requires explicit approval",
            ),
            (
                "desktop_secret_storage_migrate",
                json!({ "approved": false }),
                "secure-storage migration requires explicit approval",
            ),
            (
                "desktop_embedding_generation_migrate",
                json!({ "from": "generation-1", "approved": false }),
                "embedding generation migration requires explicit approval",
            ),
        ];

        for (command, payload, expected) in cases {
            let error = invoke_json_with(&window, command, payload)
                .expect_err("destructive command must reject missing approval");
            assert_eq!(
                error.as_str(),
                Some(expected),
                "unexpected error for {command}"
            );
        }
    }

    #[test]
    fn native_desktop_info_reports_autostart_without_mutating_host_state() {
        let app = ipc_test_app();
        let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
            .build()
            .expect("build mock desktop window");

        let info = invoke_json(&window, "desktop_info").expect("desktop info IPC");
        assert_eq!(info["platform"], std::env::consts::OS);
        assert!(
            info["desktop_version"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );
        assert!(info["autostart_enabled"].is_boolean());
    }

    #[test]
    fn native_google_authorization_and_setup_fail_closed_before_browser_launch() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::create_dir_all(temp.path().join("cortana/notes")).expect("notes directory");
        fs::write(
            &config_path,
            format!(
                "data_dir = {}\n\n[[sources]]\nname = \"work-drive\"\nkind = \"google-drive\"\nenabled = true\nproject = \"work\"\n\n[[sources]]\nname = \"work-notes\"\nkind = \"filesystem\"\nenabled = true\nproject = \"work\"\nroot = {}\n",
                toml_string(&temp.path().join("cortana/data").display().to_string()),
                toml_string(&temp.path().join("cortana/notes").display().to_string()),
            ),
        )
        .expect("test config");

        with_cortana_config_override(&config_path, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let authorization = invoke_json_with(
                &window,
                "desktop_source_authorization_start",
                json!({ "source": "work-drive" }),
            )
            .expect_err("OAuth must reject incomplete setup without opening a browser");
            assert!(
                authorization
                    .as_str()
                    .unwrap_or_default()
                    .contains("save a Google token destination")
            );

            let setup = invoke_json_with(
                &window,
                "desktop_source_setup_open",
                json!({ "source": "work-notes" }),
            )
            .expect_err("filesystem setup must fail closed without opening a browser");
            assert!(
                setup
                    .as_str()
                    .unwrap_or_default()
                    .contains("does not have a setup handoff")
            );
        });
    }

    #[test]
    fn native_discord_channel_discovery_fails_closed_for_other_kinds() {
        let fixture = filesystem_fixture("work-notes", true);
        with_cortana_config_override(&fixture.config, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let error = invoke_json_with(
                &window,
                "desktop_discord_channels",
                json!({ "source": "work-notes" }),
            )
            .expect_err("non-Discord sources must fail closed before spawning the sidecar");
            assert!(
                error
                    .as_str()
                    .unwrap_or_default()
                    .contains("only for Discord sources")
            );
        });
    }

    #[test]
    fn native_discord_channel_discovery_fails_closed_without_rpc_credentials() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            format!(
                "data_dir = {}\n\n[[sources]]\nname = \"community\"\nkind = \"discord\"\nenabled = true\nproject = \"work\"\ntoken = {:?}\noauth_client = {:?}\n",
                toml_string(&temp.path().join("cortana/data").display().to_string()),
                temp.path().join("cortana/discord-token.json"),
                temp.path().join("cortana/discord-client.json"),
            ),
        )
        .expect("test config");

        with_cortana_config_override(&config_path, || {
            if !bundled_sidecar_available() {
                eprintln!(
                    "SKIP: bundled `cortana` sidecar is missing next to the test executable; \
                     run `bun run desktop:test:native` to prepare it"
                );
                return;
            }
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            // Discovery must fail before any network request when Discord
            // Desktop RPC credentials are not available.
            let error = invoke_json_with(
                &window,
                "desktop_discord_channels",
                json!({ "source": "community" }),
            )
            .expect_err("missing RPC credentials must fail closed without network access");
            let message = error.as_str().unwrap_or_default();
            assert!(
                message.contains("Discord"),
                "unexpected discovery error: {message}"
            );
            assert!(!message.contains("DISCORD_TOKEN_ENV_SHOULD_FAIL"));
        });
    }

    #[test]
    fn native_discord_server_discovery_fails_closed_for_other_kinds() {
        let fixture = filesystem_fixture("work-notes", true);
        with_cortana_config_override(&fixture.config, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let error = invoke_json_with(
                &window,
                "desktop_discord_servers",
                json!({ "source": "work-notes" }),
            )
            .expect_err("non-Discord sources must fail closed before spawning the sidecar");
            assert!(
                error
                    .as_str()
                    .unwrap_or_default()
                    .contains("only for Discord sources")
            );
        });
    }

    #[test]
    fn native_discord_server_discovery_fails_closed_without_authorization() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            format!(
                "data_dir = {}\n\n[[sources]]\nname = \"community\"\nkind = \"discord\"\nenabled = true\nproject = \"work\"\ntoken = \"/tmp/cortana-test/missing-discord-token.json\"\noauth_client = \"/tmp/cortana-test/missing-oauth-client.json\"\n",
                toml_string(&temp.path().join("cortana/data").display().to_string()),
            ),
        )
        .expect("test config");

        with_cortana_config_override(&config_path, || {
            if !bundled_sidecar_available() {
                eprintln!(
                    "SKIP: bundled `cortana` sidecar is missing next to the test executable; \
                     run `bun run desktop:test:native` to prepare it"
                );
                return;
            }
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            // Discovery must fail before any network request when no user
            // token has been stored, and the error must point at browser
            // authorization without ever containing a credential value.
            let error = invoke_json_with(
                &window,
                "desktop_discord_servers",
                json!({ "source": "community" }),
            )
            .expect_err("missing user token must fail closed without network access");
            let message = error.as_str().unwrap_or_default();
            assert!(
                message.contains("Discord Desktop RPC") || message.contains("Discord OAuth"),
                "unexpected server discovery error: {message}"
            );
        });
    }

    #[test]
    fn native_discord_authorization_fails_closed_without_oauth_paths() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            format!(
                "data_dir = {}\n\n[[sources]]\nname = \"community\"\nkind = \"discord\"\nenabled = true\nproject = \"work\"\n",
                toml_string(&temp.path().join("cortana/data").display().to_string()),
            ),
        )
        .expect("test config");

        with_cortana_config_override(&config_path, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let error = invoke_json_with(
                &window,
                "desktop_source_authorization_start",
                json!({ "source": "community" }),
            )
            .expect_err("Discord RPC must reject incomplete setup before starting");
            assert!(
                error.as_str().unwrap_or_default().contains("Discord"),
                "unexpected Discord authorization error: {}",
                error.as_str().unwrap_or_default()
            );
        });
    }

    #[test]
    fn native_slack_workspace_discovery_fails_closed_for_other_kinds() {
        let fixture = filesystem_fixture("work-notes", true);
        with_cortana_config_override(&fixture.config, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let error = invoke_json_with(
                &window,
                "desktop_slack_workspaces",
                json!({ "source": "work-notes" }),
            )
            .expect_err("non-Slack sources must fail closed before spawning the sidecar");
            assert!(
                error
                    .as_str()
                    .unwrap_or_default()
                    .contains("only for Slack sources")
            );
        });
    }

    #[test]
    fn native_buzz_community_discovery_fails_closed_for_other_kinds() {
        let fixture = filesystem_fixture("work-notes", true);
        with_cortana_config_override(&fixture.config, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let error = invoke_json_with(
                &window,
                "desktop_buzz_communities",
                json!({ "source": "work-notes" }),
            )
            .expect_err("non-Buzz sources must fail closed before spawning the sidecar");
            assert!(
                error
                    .as_str()
                    .unwrap_or_default()
                    .contains("only for Buzz sources")
            );
        });
    }

    #[test]
    fn native_buzz_community_discovery_reads_the_real_identity_file() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");
        let root = temp.path().join("buzz-root");
        fs::create_dir_all(root.join("agents")).expect("agents directory");
        fs::write(
            root.join("agents/teams.json"),
            r#"[{"id": "builtin-team:welcome", "name": "Welcome Team"}]"#,
        )
        .expect("write identity file");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            format!(
                "data_dir = {}\n\n[[sources]]\nname = \"agent-buzz\"\nkind = \"buzz\"\nenabled = true\nproject = \"agents\"\nroot = {}\n",
                toml_string(&temp.path().join("cortana/data").display().to_string()),
                toml_string(&root.display().to_string()),
            ),
        )
        .expect("test config");

        with_cortana_config_override(&config_path, || {
            if !bundled_sidecar_available() {
                eprintln!(
                    "SKIP: bundled `cortana` sidecar is missing next to the test executable; \
                     run `bun run desktop:test:native` to prepare it"
                );
                return;
            }
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let response = invoke_json_with(
                &window,
                "desktop_buzz_communities",
                json!({ "source": "agent-buzz" }),
            )
            .expect("discover communities");
            assert_eq!(
                response["communities"][0]["id"],
                serde_json::json!("builtin-team:welcome")
            );
            assert_eq!(response["truncated"], serde_json::json!(false));
        });
    }

    #[test]
    fn native_slack_workspace_discovery_fails_closed_without_authorization() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            format!(
                "data_dir = {}\n\n[[sources]]\nname = \"team-slack\"\nkind = \"slack\"\nenabled = true\nproject = \"work\"\nchannels = [\"C0123456789\"]\ntoken_env = \"CORTANA_TEST_SLACK_BOT_TOKEN\"\ntoken = \"/tmp/cortana-test/missing-slack-token.json\"\noauth_client = \"/tmp/cortana-test/missing-oauth-client.json\"\n",
                toml_string(&temp.path().join("cortana/data").display().to_string()),
            ),
        )
        .expect("test config");

        with_cortana_config_override(&config_path, || {
            if !bundled_sidecar_available() {
                eprintln!(
                    "SKIP: bundled `cortana` sidecar is missing next to the test executable; \
                     run `bun run desktop:test:native` to prepare it"
                );
                return;
            }
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            // Discovery must fail before any network request when no user
            // token has been stored, and the error must point at browser
            // authorization without ever containing a credential value or
            // treating the bot token environment variable as a path.
            let error = invoke_json_with(
                &window,
                "desktop_slack_workspaces",
                json!({ "source": "team-slack" }),
            )
            .expect_err("missing user token must fail closed without network access");
            let message = error.as_str().unwrap_or_default();
            assert!(
                message.contains("check browser authorization")
                    || message.contains("requires browser authorization"),
                "unexpected workspace discovery error: {message}"
            );
            assert!(!message.contains("CORTANA_TEST_SLACK_BOT_TOKEN"));
        });
    }

    #[test]
    fn native_slack_authorization_fails_closed_without_oauth_paths() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            format!(
                "data_dir = {}\n\n[[sources]]\nname = \"team-slack\"\nkind = \"slack\"\nenabled = true\nproject = \"work\"\nchannels = [\"C0123456789\"]\ntoken_env = \"CORTANA_TEST_SLACK_BOT_TOKEN\"\n",
                toml_string(&temp.path().join("cortana/data").display().to_string()),
            ),
        )
        .expect("test config");

        with_cortana_config_override(&config_path, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let error = invoke_json_with(
                &window,
                "desktop_source_authorization_start",
                json!({ "source": "team-slack" }),
            )
            .expect_err("Slack OAuth must reject incomplete setup without a browser");
            assert!(
                error
                    .as_str()
                    .unwrap_or_default()
                    .contains("save a Slack user token destination file")
            );
        });
    }

    #[test]
    fn native_ipc_dispatches_redacted_settings_snapshot() {
        let temp = tempfile::tempdir().expect("temporary config directory");
        let config_path = temp.path().join("cortana/config.toml");
        let secret_file_path = temp.path().join("cortana/secrets.env");
        fs::create_dir_all(config_path.parent().expect("config parent")).expect("config directory");
        fs::write(
            &config_path,
            r##"
            [query]
            api_key_env = "CORTANA_TEST_QUERY_API_KEY"

            [[sources]]
            name = "notes"
            kind = "filesystem"
            enabled = true
            project = "work"
            root = "/tmp/cortana-test-notes"
            token_env = "CORTANA_TEST_SOURCE_TOKEN"
            "##,
        )
        .expect("test config");
        let raw_query_secret = "raw-query-api-key-7f3a9c1e";
        let raw_source_secret = "raw-source-token-4b8d2f6a";
        fs::write(
            &secret_file_path,
            format!(
                "CORTANA_TEST_QUERY_API_KEY={raw_query_secret}\n\
                 CORTANA_TEST_SOURCE_TOKEN={raw_source_secret}\n"
            ),
        )
        .expect("test secrets");

        with_cortana_config_override(&config_path, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let response = invoke_json(&window, "desktop_settings_get").expect("IPC response");
            let object = response.as_object().expect("settings snapshot object");
            for key in [
                "config_path",
                "secret_file_path",
                "secret_file_managed",
                "needs_setup",
                "restart_required",
                "workspaces",
                "sources",
                "auth_principals",
                "embedding",
                "query",
                "ingestion",
                "runtime",
                "secrets",
            ] {
                assert!(object.contains_key(key), "snapshot must contain `{key}`");
            }

            assert_eq!(
                response["config_path"].as_str(),
                Some(config_path.display().to_string().as_str())
            );
            assert_eq!(
                response["secret_file_path"].as_str(),
                Some(secret_file_path.display().to_string().as_str())
            );
            assert_eq!(response["secret_file_managed"], Value::Bool(true));
            assert_eq!(response["needs_setup"], Value::Bool(false));

            let secrets = response["secrets"].as_array().expect("secrets array");
            let names = secrets
                .iter()
                .map(|secret| secret["name"].as_str().expect("secret name"))
                .collect::<Vec<_>>();
            assert_eq!(
                names,
                vec!["CORTANA_TEST_QUERY_API_KEY", "CORTANA_TEST_SOURCE_TOKEN"]
            );
            for secret in secrets {
                let metadata = secret.as_object().expect("secret metadata object");
                let mut keys = metadata.keys().cloned().collect::<Vec<_>>();
                keys.sort();
                assert_eq!(keys, vec!["configured", "name", "source"]);
                assert_eq!(secret["configured"], Value::Bool(true));
                assert_eq!(secret["source"], Value::String("secret-file".into()));
            }

            let serialized = serde_json::to_string(&response).expect("serialize snapshot");
            for raw in [raw_query_secret, raw_source_secret] {
                assert!(
                    !serialized.contains(raw),
                    "raw secret values must never cross the IPC boundary"
                );
            }
        });
    }

    #[test]
    fn tray_ingestion_label_reports_bounded_operational_state() {
        let running = serde_json::json!({
            "sync_runs": [{"status": "running"}],
            "ingestion": {"scheduled": false}
        });
        assert_eq!(ingestion_label(&running), "Ingestion: 1 running");

        let attention = serde_json::json!({
            "sync_runs": [{"status": "budget_exceeded"}, {"status": "failed"}],
            "ingestion": {"scheduled": true}
        });
        assert_eq!(ingestion_label(&attention), "Ingestion: 2 need attention");

        assert_eq!(
            ingestion_label(
                &serde_json::json!({"sync_runs": [], "ingestion": {"scheduled": true}})
            ),
            "Ingestion: scheduled"
        );
        assert_eq!(ingestion_label(&serde_json::json!({})), "Ingestion: manual");
    }

    #[test]
    fn native_settings_save_redacts_secrets_and_persists_workspace_sources() {
        let fixture = filesystem_fixture("work-notes", true);
        let raw_query_secret = "raw-query-api-key-acceptance-91d2";

        with_cortana_config_override(&fixture.config, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let response = invoke_json(&window, "desktop_settings_get").expect("settings get IPC");
            let mut update = response.as_object().expect("snapshot object").clone();
            for key in [
                "config_path",
                "secret_file_path",
                "secret_file_managed",
                "embedding_service_program",
                "needs_setup",
                "restart_required",
                "secrets",
            ] {
                update.remove(key);
            }
            update.insert(
                "workspaces".into(),
                json!([{"id": "work", "name": "Engineering", "account_label": null, "color": null}]),
            );
            update.insert(
                "sources".into(),
                json!([{
                    "name": "work-notes",
                    "kind": "filesystem",
                    "enabled": true,
                    "project": "work",
                    "root": fixture.root.display().to_string(),
                    "source": null,
                    "channels": [],
                    "token_env": "CORTANA_TEST_SOURCE_TOKEN",
                    "token_path": null,
                    "oauth_client_path": null,
                    "query": null,
                    "labels": [],
                    "max_content_chars": null,
                    "max_documents": null,
                    "max_bytes": null,
                    "max_duration_seconds": null,
                    "exclude": [],
                    "acl": ["work"],
                    "editable": true
                }]),
            );
            update.insert(
                "secrets".into(),
                json!([{"name": "CORTANA_TEST_QUERY_API_KEY", "value": raw_query_secret, "clear": false}]),
            );

            let saved = invoke_json_with(
                &window,
                "desktop_settings_save",
                json!({ "update": update }),
            )
            .expect("settings save IPC");
            assert_eq!(saved["restart_required"], Value::Bool(true));
            assert_eq!(saved["needs_setup"], Value::Bool(false));
            assert_eq!(saved["workspaces"][0]["name"], "Engineering");
            assert!(
                saved["sources"]
                    .as_array()
                    .expect("sources array")
                    .iter()
                    .any(|source| source["name"] == "work-notes")
            );
            let secrets = saved["secrets"].as_array().expect("secrets array");
            assert!(secrets.iter().any(|secret| {
                secret["name"] == "CORTANA_TEST_QUERY_API_KEY"
                    && secret["configured"] == Value::Bool(true)
            }));
            let serialized = serde_json::to_string(&saved).expect("serialize save response");
            assert!(
                !serialized.contains(raw_query_secret),
                "raw secret values must never cross the IPC boundary"
            );

            // The same typed command surface returns the persisted values, and the
            // write-only secret landed in the managed secret file next to the config.
            let reloaded = invoke_json(&window, "desktop_settings_get").expect("settings get IPC");
            assert_eq!(reloaded["workspaces"][0]["name"], "Engineering");
            assert!(
                reloaded["sources"]
                    .as_array()
                    .expect("sources array")
                    .iter()
                    .any(|source| source["name"] == "work-notes"
                        && source["enabled"] == Value::Bool(true))
            );
            let reloaded_serialized = serde_json::to_string(&reloaded).expect("serialize reload");
            assert!(!reloaded_serialized.contains(raw_query_secret));
            let secrets_file = fixture
                .config
                .parent()
                .expect("config parent")
                .join("secrets.env");
            let persisted = fs::read_to_string(&secrets_file).expect("read managed secrets");
            assert!(persisted.contains(raw_query_secret));
            let config_body = fs::read_to_string(&fixture.config).expect("read saved config");
            assert!(config_body.contains("Engineering"));
            assert!(config_body.contains("work-notes"));
        });
    }

    #[test]
    fn native_schedule_roundtrip_persists_and_rejects_bad_intervals() {
        let fixture = filesystem_fixture("work-notes", true);
        with_cortana_config_override(&fixture.config, || {
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let saved = invoke_json_with(
                &window,
                "desktop_schedule_save",
                json!({ "schedule": { "sync_interval_seconds": 1800, "backup_interval_seconds": 172800 } }),
            )
            .expect("schedule save IPC");
            assert_eq!(saved["sync_interval_seconds"], 1800);
            assert_eq!(saved["backup_interval_seconds"], 172800);
            assert!(
                fixture
                    .config
                    .parent()
                    .expect("config parent")
                    .join("service-schedule.toml")
                    .is_file()
            );

            let loaded = invoke_json(&window, "desktop_schedule_get").expect("schedule get IPC");
            assert_eq!(loaded["sync_interval_seconds"], 1800);
            assert_eq!(loaded["backup_interval_seconds"], 172800);

            let error = invoke_json_with(
                &window,
                "desktop_schedule_save",
                json!({ "schedule": { "sync_interval_seconds": 30, "backup_interval_seconds": 172800 } }),
            )
            .expect_err("too-aggressive interval must be rejected");
            assert!(
                error
                    .as_str()
                    .unwrap_or_default()
                    .contains("between 60 and")
            );

            let unchanged = invoke_json(&window, "desktop_schedule_get").expect("schedule get IPC");
            assert_eq!(unchanged["sync_interval_seconds"], 1800);
        });
    }

    #[test]
    fn native_updater_check_fails_closed_without_network_endpoints() {
        let app = ipc_test_app();
        let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
            .build()
            .expect("build mock desktop window");

        let error = invoke_json(&window, "desktop_update_check")
            .expect_err("update check must fail closed");
        assert!(
            error
                .as_str()
                .unwrap_or_default()
                .contains("does not have any endpoints"),
            "unexpected update check error: {error:?}"
        );
        let status = invoke_json(&window, "desktop_update_status").expect("update status IPC");
        assert_eq!(status["phase"], "failed");
        assert!(
            status["error"]
                .as_str()
                .unwrap_or_default()
                .contains("does not have any endpoints"),
            "unexpected update status error: {status}"
        );

        let cancelled = invoke_json(&window, "desktop_update_cancel")
            .expect("idle update cancellation must return status");
        assert_eq!(cancelled["phase"], "failed");
    }

    #[test]
    fn native_services_status_reports_real_platform_state() {
        let fixture = filesystem_fixture("work-notes", true);
        with_cortana_config_override(&fixture.config, || {
            if !bundled_sidecar_available() {
                eprintln!(
                    "SKIP: bundled `cortana` sidecar is missing next to the test executable; \
                     run `bun run desktop:test:native` to prepare it"
                );
                return;
            }
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let report =
                invoke_json(&window, "desktop_services_status").expect("service status IPC");
            assert_eq!(report["platform"], std::env::consts::OS);
            assert!(report["supported"].is_boolean());
            let services = report["services"].as_array().expect("services array");
            let names = services
                .iter()
                .map(|service| service["name"].as_str().expect("service name"))
                .collect::<Vec<_>>();
            assert_eq!(
                names,
                vec!["embedding", "server", "sync", "backup", "vault"]
            );
            for service in services {
                for key in [
                    "label",
                    "installed",
                    "loaded",
                    "state",
                    "pid",
                    "last_exit_status",
                ] {
                    assert!(
                        service.get(key).is_some(),
                        "service report must carry `{key}`"
                    );
                }
            }
        });
    }

    #[test]
    fn native_source_validation_lifecycle_runs_the_real_sidecar() {
        let fixture = filesystem_fixture("work-notes", true);
        fs::write(
            fixture.root.join("note-1.md"),
            "bounded acceptance note one",
        )
        .expect("fixture note");
        fs::write(
            fixture.root.join("note-2.md"),
            "bounded acceptance note two",
        )
        .expect("fixture note");

        with_cortana_config_override(&fixture.config, || {
            if !bundled_sidecar_available() {
                eprintln!(
                    "SKIP: bundled `cortana` sidecar is missing next to the test executable; \
                     run `bun run desktop:test:native` to prepare it"
                );
                return;
            }
            let app = ipc_test_app();
            let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
                .build()
                .expect("build mock desktop window");

            let started = invoke_json_with(
                &window,
                "desktop_source_validation_start",
                json!({ "source": "work-notes", "budget": "small" }),
            )
            .expect("start validation IPC");
            assert_eq!(started["operation"], "validation");
            assert_eq!(started["status"], "running");
            assert_eq!(started["writes_indexed_data"], Value::Bool(false));
            let id = started["id"].as_str().expect("job id").to_string();

            let terminal = wait_for_terminal_job(&window, &id, std::time::Duration::from_secs(120));
            assert_eq!(
                terminal["status"], "succeeded",
                "job log: {}",
                terminal["log"]
            );
            assert_eq!(terminal["exit_code"], 0);
            assert!(!terminal["completed_at_unix_seconds"].is_null());

            let state_path = fixture.data_dir.join("source-validations.json");
            let state: Value = serde_json::from_str(
                &fs::read_to_string(&state_path).expect("read validation state"),
            )
            .expect("parse validation state");
            let record = &state["sources"]["work-notes"];
            assert_eq!(record["status"], "succeeded");
            assert_eq!(record["complete"], Value::Bool(true));
            assert!(record["max_documents"].as_u64().expect("max documents") >= 100);

            let cancelled = invoke_json_with(
                &window,
                "desktop_source_validation_cancel",
                json!({ "id": id }),
            )
            .expect("cancel finished job IPC");
            assert_eq!(cancelled["status"], "succeeded");

            let missing = invoke_json_with(
                &window,
                "desktop_source_validation_cancel",
                json!({ "id": "source-0-0" }),
            )
            .expect_err("cancel of an unknown job must fail");
            assert!(missing.as_str().unwrap_or_default().contains("not found"));

            let jobs = invoke_json(&window, "desktop_source_jobs_status").expect("jobs IPC");
            assert_eq!(jobs[0]["id"], id.as_str());

            let plan = invoke_json_with(
                &window,
                "desktop_source_initial_sync",
                json!({ "source": "work-notes", "budget": "small", "operation": "plan", "planId": "", "approved": false }),
            )
            .expect("initial sync plan IPC");
            assert_eq!(plan["outcome"], "plan");
            assert_eq!(plan["budget"], "small");
            assert_eq!(plan["requires_validation"], Value::Bool(true));
            assert_eq!(plan["validation_covers_budget"], Value::Bool(true));
            assert_eq!(plan["validation_complete"], Value::Bool(true));
            let plan_id = plan["plan_id"].as_str().expect("plan id").to_string();

            let unapproved = invoke_json_with(
                &window,
                "desktop_source_initial_sync",
                json!({ "source": "work-notes", "budget": "small", "operation": "execute", "planId": plan_id, "approved": false }),
            )
            .expect_err("unapproved execution must fail");
            assert!(
                unapproved
                    .as_str()
                    .unwrap_or_default()
                    .contains("explicit plan confirmation")
            );

            let uncovered = invoke_json_with(
                &window,
                "desktop_source_initial_sync",
                json!({ "source": "work-notes", "budget": "medium", "operation": "execute", "planId": plan_id, "approved": true }),
            )
            .expect_err("execution beyond validated limits must fail");
            assert!(
                uncovered
                    .as_str()
                    .unwrap_or_default()
                    .contains("equal or larger limits")
            );
        });
    }

    #[test]
    fn native_close_policy_hides_the_main_window_unless_quitting() {
        QUITTING.store(false, Ordering::SeqCst);
        assert!(should_hide_main_window_on_close(MAIN_WINDOW, false));
        assert!(!should_hide_main_window_on_close(MAIN_WINDOW, true));
        assert!(!should_hide_main_window_on_close("settings", false));
        QUITTING.store(true, Ordering::SeqCst);
        assert!(!should_hide_main_window_on_close(
            MAIN_WINDOW,
            QUITTING.load(Ordering::SeqCst)
        ));
        QUITTING.store(false, Ordering::SeqCst);
    }

    #[test]
    fn native_tray_show_wiring_uses_the_real_window_dispatcher() {
        let app = ipc_test_app();
        let window = tauri::WebviewWindowBuilder::new(&app, MAIN_WINDOW, Default::default())
            .build()
            .expect("build mock desktop window");

        on_tray_menu_event(app.handle(), "show");
        assert!(app.get_webview_window(MAIN_WINDOW).is_some());
        assert!(window.is_visible().unwrap_or(false));

        on_tray_menu_event(app.handle(), "unknown-menu-item");
        assert!(app.get_webview_window(MAIN_WINDOW).is_some());
    }

    #[test]
    fn bundled_context_declares_a_visible_main_window() {
        let context = app_context();
        let window = context
            .config()
            .app
            .windows
            .iter()
            .find(|window| window.label == MAIN_WINDOW)
            .expect("bundled Tauri context must declare the main window");
        assert!(window.create, "the main window must be created at startup");
        assert!(window.visible, "the main window must start visible");
    }

    #[test]
    fn tray_source_job_label_uses_latest_terminal_result_per_source() {
        let snapshot =
            |source: &str, project: &str, status: &'static str| source_jobs::SourceJobSnapshot {
                id: format!("source-1-{}", source.len()),
                operation: "validation",
                source: source.into(),
                kind: "filesystem".into(),
                project: project.into(),
                acl: Vec::new(),
                status,
                summary: String::new(),
                log: String::new(),
                started_at_unix_seconds: 1,
                completed_at_unix_seconds: Some(2),
                exit_code: Some(0),
                retryable: false,
                writes_indexed_data: false,
                budget: None,
            };

        let history = vec![
            snapshot("work-code", "work", "succeeded"),
            snapshot("personal-mail", "work", "succeeded"),
            snapshot("personal-mail", "work", "failed"),
        ];
        assert_eq!(source_jobs_label(&history), "Source jobs: idle");

        let mut failed_latest = history;
        failed_latest[1].status = "failed";
        assert_eq!(
            source_jobs_label(&failed_latest),
            "Source jobs: 1 need attention"
        );

        failed_latest[0].status = "running";
        assert_eq!(source_jobs_label(&failed_latest), "Source jobs: 1 active");

        let duplicate_names = vec![
            snapshot("notes", "work", "failed"),
            snapshot("notes", "personal", "failed"),
            snapshot("notes", "work", "succeeded"),
        ];
        assert_eq!(
            source_jobs_label(&duplicate_names),
            "Source jobs: 2 need attention"
        );
    }
}
