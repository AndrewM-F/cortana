use std::collections::BTreeSet;
#[cfg(unix)]
use std::io::Read;
#[cfg(windows)]
use std::io::Read;
use std::io::{BufRead, Write};
#[cfg(unix)]
use std::os::fd::FromRawFd;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use cortana::chunking::{ChunkSpec, chunk_document};
use cortana::config::{Config, SourceConfig, default_config_path};
use cortana::connectors;
use cortana::context::{self, ContextBundle};
use cortana::embed::{CachedEmbedder, DeterministicEmbedder, Embedder, OpenAiEmbedder};
use cortana::memory::MemoryInput;
use cortana::model::Document;
use cortana::observation::ObservationCandidateInput;
use cortana::retrieval;
use cortana::store::{Store, SyncRunStatus};
use cortana::{
    api, buzz_communities, discord_rpc, github_oauth, google_oauth, mcp, migration,
    provider_models, service, slack_oauth, source_status, source_validation, supervisor,
};
use fs2::FileExt;
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::Deserialize;
#[cfg(all(any(unix, windows), not(test)))]
use tokio::io::AsyncWriteExt;
use tokio::process::Command as ProcessCommand;

// Leave half of the default local TEI permits available for interactive agents.
const EMBEDDING_REQUEST_SIZE: usize = 8;
// The CLI context command mirrors the HTTP/MCP context contract defaults.
const DEFAULT_CONTEXT_LIMIT: usize = 10;
// A plain `validate-source` call must remain a read-only preflight. Callers
// that need coverage for a larger initial or recurring sync must opt into the
// matching explicit limits instead of inheriting the source's write budget.
const VALIDATION_MAX_DOCUMENTS: usize = 25;
const VALIDATION_MAX_BYTES: u64 = 5 * 1024 * 1024;
const VALIDATION_MAX_SECONDS: u64 = 60;
const DIRECT_INGEST_MAX_DOCUMENTS: usize = 2_000;
const DIRECT_INGEST_MAX_BYTES: u64 = 128 * 1024 * 1024;
const DIRECT_INGEST_MAX_SECONDS: u64 = 15 * 60;
const MAX_JSONL_LINE_BYTES: usize = 8 * 1024 * 1024;
const QUARANTINE_ACL_LABEL: &str = "__quarantine__";
#[cfg(unix)]
const CONNECTOR_SUPERVISOR_ARG: &str = "--cortana-internal-connector-supervisor";
#[cfg(unix)]
const CONNECTOR_GROUPS_ENV: &str = "CORTANA_CONNECTOR_GROUPS_DIR";
#[cfg(unix)]
const PARENT_LIVENESS_FD_ENV: &str = "CORTANA_DESKTOP_PARENT_LIVENESS_FD";
#[cfg(windows)]
const CONNECTOR_SUPERVISOR_ARG: &str = "--cortana-internal-connector-supervisor";
#[cfg(windows)]
const DESKTOP_STARTUP_GATE_ENV: &str = "CORTANA_DESKTOP_STARTUP_GATE";

mod cli;

use cli::*;

fn configured_mcp(
    config: &Config,
    store: Store,
    embedder: std::sync::Arc<dyn Embedder>,
    reranker: Option<std::sync::Arc<dyn cortana::rerank::Reranker>>,
) -> mcp::BrainServer {
    let (code_sources, message_sources) = mcp_source_groups(config);
    let mut configured_sources = config
        .sources
        .iter()
        .map(|source| source_status::configured_source_status(config, source))
        .collect::<Vec<_>>();
    let validation_fingerprints = source_status::validation_fingerprints(config);
    if let Err(message) = source_status::refresh_source_validations(
        &mut configured_sources,
        &config.data_dir,
        config.ingestion.validation_max_age_hours,
        &validation_fingerprints,
    ) {
        tracing::warn!(%message, "failed to load source validation state for MCP status");
    }
    mcp::BrainServer::new(store, embedder)
        .with_audit_limit(config.auth.audit_max_events)
        .with_memory_defaults(
            config.memory.default_confidence,
            config.memory.default_importance,
        )
        .with_retrieval_tuning(config.query.retrieval_tuning())
        .with_context_tokens(config.query.context_tokens)
        .with_reranker(reranker)
        .with_source_groups(code_sources, message_sources)
        .with_configured_sources(configured_sources)
        .with_validation_state(
            config.data_dir.clone(),
            config.ingestion.validation_max_age_hours,
            validation_fingerprints,
        )
}

fn main() -> Result<std::process::ExitCode> {
    cli::output::ending_with_its_reader(launch)
}

fn launch() -> Result<()> {
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(CONNECTOR_SUPERVISOR_ARG))
    {
        return run_windows_connector_supervisor();
    }
    #[cfg(windows)]
    if std::env::var_os(DESKTOP_STARTUP_GATE_ENV).as_deref() == Some(std::ffi::OsStr::new("1")) {
        let mut gate = [0_u8; 1];
        std::io::stdin()
            .read_exact(&mut gate)
            .context("wait for desktop process job assignment")?;
        anyhow::ensure!(gate == [1], "desktop startup gate was not released");
    }
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(CONNECTOR_SUPERVISOR_ARG))
    {
        return run_connector_supervisor();
    }
    configure_desktop_process_group()?;
    init_tracing();
    let cli = Cli::parse();
    if let Some(Command::Mcp {
        reference_json: true,
        ..
    }) = cli.command.as_ref()
    {
        println!("{}", serde_json::to_string_pretty(&mcp::tool_reference())?);
        return Ok(());
    }
    // A bare `cortana` only reports the version: no configuration, store or
    // embedding provider is needed, and a broken one must not fail it.
    if cli.command.is_none() {
        println!("cortana {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Status/start/stop/restart/uninstall only talk to the service manager:
    // run them before loading the configuration so a broken config can still
    // stop services and status polls stay cheap. They need no async runtime
    // either, so a polled status never starts its worker threads.
    if let Some(Command::Service { action }) = cli.command.as_ref()
        && !matches!(
            action,
            ServiceAction::Install { .. } | ServiceAction::Refresh { .. }
        )
    {
        return manage_installed_service(action, cli.config.as_deref());
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("start the async runtime")?
        .block_on(run(cli))
}

async fn run(cli: Cli) -> Result<()> {
    if let Some(Command::Doctor { json: true }) = cli.command.as_ref() {
        let path = cli.config.clone().unwrap_or_else(default_config_path);
        let report = cortana::doctor::inspect(&path).await;
        println!("{}", serde_json::to_string_pretty(&report)?);
        anyhow::ensure!(report.passed, "doctor_checks_failed");
        return Ok(());
    }
    if let Some(Command::Models { catalog, action }) = cli.command.as_ref() {
        return manage_models(catalog, action).await;
    }
    if let Some(Command::Hardware { json, data_dir }) = cli.command.as_ref() {
        let directory = data_dir
            .clone()
            .or_else(dirs::data_local_dir)
            .unwrap_or_else(std::env::temp_dir);
        let report = cortana::hardware::probe(&directory).await;
        if *json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            println!(
                "{} {}: {} logical CPU cores",
                report.os, report.arch, report.cpu.logical_cores
            );
            let capacity = |bytes: Option<u64>| {
                bytes.map_or_else(
                    || "unknown".to_owned(),
                    |bytes| format!("{:.1} GiB", bytes as f64 / 1_073_741_824.0),
                )
            };
            println!(
                "RAM: {} total, {} available",
                capacity(report.memory.total_bytes),
                capacity(report.memory.available_bytes)
            );
            println!("Disk: {} available", capacity(report.disk_available_bytes));
            for gpu in &report.gpus {
                println!(
                    "GPU: {} ({}, {} available)",
                    gpu.model,
                    gpu.vendor,
                    capacity(gpu.available_memory_bytes)
                );
            }
            for backend in &report.backends {
                let availability = match backend.availability {
                    cortana::hardware::Availability::Available => "available",
                    cortana::hardware::Availability::Unknown => "unknown",
                };
                println!("{}: {}", backend.name, availability);
            }
        }
        return Ok(());
    }
    if let Some(Command::Runtime { action }) = cli.command.as_ref() {
        return manage_runtime(action).await;
    }
    if let Some(Command::Principal { address, action }) = cli.command.as_ref() {
        return cli::principals::manage(cli.config.as_deref(), *address, action).await;
    }
    if let Some(Command::HttpReference) = cli.command.as_ref() {
        println!("{}", serde_json::to_string_pretty(&api::http_reference())?);
        return Ok(());
    }
    if let Some(Command::Connect(args)) = cli.command.as_ref() {
        return cli::connect::configure(cli.config.as_deref(), args).await;
    }
    if let Some(Command::Init {
        connector_command,
        data_dir,
    }) = cli.command.as_ref()
    {
        return init(
            cli.config,
            connector_command.as_deref(),
            data_dir.as_deref(),
            cli.offline,
        );
    }
    if let Some(Command::MigrateHermes {
        hermes_home,
        developer_root,
        data_dir,
        connector_command,
        google_accounts,
        slack_channels,
        force,
    }) = cli.command.as_ref()
    {
        let home = dirs::home_dir().context("cannot resolve the home directory")?;
        let config_path = cli.config.clone().unwrap_or_else(default_config_path);
        let report = migration::migrate_hermes(&migration::HermesMigrationOptions {
            config_path,
            hermes_home: hermes_home.clone().unwrap_or_else(|| home.join(".hermes")),
            developer_root: developer_root
                .clone()
                .unwrap_or_else(|| home.join("Developer")),
            data_dir: data_dir.clone(),
            connector_command: connector_command.clone(),
            google_accounts: google_accounts.clone(),
            slack_channels: slack_channels.clone(),
            force: *force,
        })
        .map_err(migration::redacted_migration_error)?;
        println!("migrated Hermes configuration");
        for directory in report.recovery_directories {
            eprintln!("migration recovery directory: {}", directory.display());
        }
        return Ok(());
    }
    if let Some(Command::Eval {
        fixture,
        knowledge,
        model,
        memory,
        memory_private_evidence,
    }) = cli.command.as_ref()
    {
        if *knowledge {
            let report = cortana::knowledge_evaluation::run_default().await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            anyhow::ensure!(report.passed, "knowledge evaluation thresholds failed");
            return Ok(());
        }
        if let Some(path) = memory_private_evidence {
            let report = cortana::memory_evaluation::verify_private_evidence(path)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(());
        }
        if *memory {
            let report = match fixture {
                Some(path) => cortana::memory_evaluation::run(path).await?,
                None => cortana::memory_evaluation::run_default().await?,
            };
            println!("{}", serde_json::to_string_pretty(&report)?);
            anyhow::ensure!(
                report.passed,
                "memory-intelligence evaluation thresholds failed"
            );
            return Ok(());
        }
        if !*model {
            let report = match fixture {
                Some(path) => cortana::evaluation::run(path).await?,
                None => cortana::evaluation::run_default().await?,
            };
            println!("{}", serde_json::to_string_pretty(&report)?);
            anyhow::ensure!(report.passed, "deterministic evaluation thresholds failed");
            return Ok(());
        }

        let config_path = cli.config.clone().unwrap_or_else(default_config_path);
        let mut config = Config::load(Some(&config_path))?;
        config.load_environment()?;
        let query_api_key = config
            .query
            .api_key_env
            .as_deref()
            .map(|name| {
                cortana::auth::provider_secret(&config, name)?
                    .with_context(|| format!("query credential reference {name} is not configured"))
            })
            .transpose()?;
        // `eval --model` is itself the opt-in quality gate for the real
        // planner+synthesis path, so a production config that keeps the safe
        // runtime default (`synthesis_enabled = false`) must not block it.
        // Validate the configured provider (API key above; base URL and model
        // here) before enabling synthesis only on this in-memory copy; the
        // on-disk config and the runtime default are left untouched.
        cortana::answer::validate_query_provider(&config.query)?;
        config.query.synthesis_enabled = true;
        let report = match fixture {
            Some(path) => {
                cortana::evaluation::run_with_config(path, &config.query, query_api_key).await?
            }
            None => {
                cortana::evaluation::run_with_model_default(&config.query, query_api_key).await?
            }
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        anyhow::ensure!(report.passed, "model-backed evaluation thresholds failed");
        return Ok(());
    }
    let config_path = cli.config.clone().unwrap_or_else(default_config_path);
    let mut config = Config::load(Some(&config_path))?;
    config.load_environment()?;
    if let Some(Command::Sync {
        source,
        plan: true,
        max_documents,
        max_bytes,
        max_seconds,
        ..
    }) = cli.command.as_ref()
    {
        return plan_configured_sources(
            &config,
            source.as_deref(),
            SyncOverrides {
                max_documents: *max_documents,
                max_bytes: *max_bytes,
                max_seconds: *max_seconds,
            },
        );
    }
    if let Some(Command::SyncFiles {
        root,
        source,
        project,
        plan: true,
        max_documents,
        max_bytes,
        max_seconds,
        exclude,
    }) = cli.command.as_ref()
    {
        let source =
            ad_hoc_filesystem_source(root.clone(), source.clone(), project.clone(), exclude);
        let limits = SourceLimits::resolve(
            &config,
            &source,
            SyncOverrides {
                max_documents: *max_documents,
                max_bytes: *max_bytes,
                max_seconds: *max_seconds,
            },
        )?;
        let scope = connectors::filesystem_plan(
            root,
            exclude,
            limits.max_documents,
            limits.max_bytes,
            Duration::from_secs(limits.max_seconds),
            false,
        )?;
        println!(
            "{}",
            serde_json::json!({
                "source": source.name,
                "kind": "filesystem",
                "project": source.project,
                "limits": limits,
                "scope": scope,
            })
        );
        return Ok(());
    }
    if let Some(Command::ValidateSource {
        source,
        max_documents,
        max_bytes,
        max_seconds,
        sample,
    }) = cli.command.as_ref()
    {
        // Validation launches connector helpers and cleans their temporary
        // spools. Serialize it with ingestion/sync so a read-only preflight
        // cannot remove an active connector's output.
        let _lock = SyncLock::acquire(&config.data_dir.join("sync.lock"))?;
        let cancellation = Cancellation::install();
        let result = validate_configured_source(
            &config,
            source,
            validation_overrides(*max_documents, *max_bytes, *max_seconds),
            *sample,
            &cancellation,
        )
        .await;
        cancellation.stop();
        return result;
    }
    if let Some(Command::CheckSource { source }) = cli.command.as_ref() {
        let _lock = SyncLock::acquire(&config.data_dir.join("sync.lock"))?;
        let cancellation = Cancellation::install();
        let result = check_configured_source(&config, source, &cancellation).await;
        cancellation.stop();
        return result;
    }
    if let Some(Command::AuthorizeGoogle { source }) = cli.command.as_ref() {
        let outcome = google_oauth::authorize(&config, source).await?;
        println!("{}", serde_json::to_string(&outcome)?);
        return Ok(());
    }
    if let Some(Command::AuthorizeGithub { source }) = cli.command.as_ref() {
        let outcome = github_oauth::authorize(&config, source).await?;
        println!("{}", serde_json::to_string(&outcome)?);
        return Ok(());
    }
    if let Some(Command::AuthorizeDiscord { source }) = cli.command.as_ref() {
        let outcome = discord_rpc::authorize(&config, source).await?;
        println!("{}", serde_json::to_string(&outcome)?);
        return Ok(());
    }
    if let Some(Command::AuthorizeSlack { source }) = cli.command.as_ref() {
        let outcome = slack_oauth::authorize(&config, source).await?;
        println!("{}", serde_json::to_string(&outcome)?);
        return Ok(());
    }
    if let Some(Command::GithubRepositories { source }) = cli.command.as_ref() {
        let repositories = github_oauth::list_repositories(&config, source).await?;
        println!("{}", serde_json::to_string(&repositories)?);
        return Ok(());
    }
    if let Some(Command::DiscordChannels { source }) = cli.command.as_ref() {
        let channels = cortana::discord_rpc::list_channels(&config, source).await?;
        println!("{}", serde_json::to_string(&channels)?);
        return Ok(());
    }
    if let Some(Command::ProviderModels { kind }) = cli.command.as_ref() {
        let kind = match kind {
            ProviderModelsKind::Embedding => provider_models::ModelKind::Embedding,
            ProviderModelsKind::Query => provider_models::ModelKind::Query,
        };
        let models = provider_models::list_provider_models(&config, kind).await?;
        println!("{}", serde_json::to_string(&models)?);
        return Ok(());
    }
    if let Some(Command::DiscordServers { source }) = cli.command.as_ref() {
        let servers = discord_rpc::list_servers(&config, source).await?;
        println!("{}", serde_json::to_string(&servers)?);
        return Ok(());
    }
    if let Some(Command::SlackWorkspaces { source }) = cli.command.as_ref() {
        let workspaces = slack_oauth::list_workspaces(&config, source).await?;
        println!("{}", serde_json::to_string(&workspaces)?);
        return Ok(());
    }
    if let Some(Command::BuzzCommunities { source }) = cli.command.as_ref() {
        let communities = buzz_communities::list_communities(&config, source)?;
        println!("{}", serde_json::to_string(&communities)?);
        return Ok(());
    }
    if let Some(Command::Sync {
        source,
        plan: false,
        no_reconcile,
        max_documents,
        max_bytes,
        max_seconds,
        require_validation: true,
        ..
    }) = cli.command.as_ref()
    {
        require_sync_validation(
            &config,
            source.as_deref(),
            SyncOverrides {
                max_documents: *max_documents,
                max_bytes: *max_bytes,
                max_seconds: *max_seconds,
            },
            !*no_reconcile,
        )?;
    }
    match &cli.command {
        Some(Command::Backup { output, keep }) => {
            return backup_database(&config, output.as_deref(), *keep);
        }
        Some(Command::Verify { input: Some(input) }) => return verify_database(input),
        Some(Command::Verify { input: None }) => {
            return verify_database(&config.database_path());
        }
        Some(Command::Restore { input, force }) => {
            return restore_database(&config, input, *force);
        }
        Some(Command::EmbeddingService) => return supervisor::run_embedding(&config).await,
        Some(Command::Service { action }) => {
            return manage_service(&config, &config_path, action);
        }
        _ => {}
    }
    // The relay and the tenant/team control planes keep their own state and
    // never touch the local store: dispatch them before opening it (and so
    // before its migrations and locks).
    if let Some(Command::Relay {
        bind,
        data_dir,
        token_env,
    }) = cli.command.as_ref()
    {
        let token = std::env::var(token_env)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let host = bind.rsplit_once(':').map(|(host, _)| host).unwrap_or("");
        anyhow::ensure!(
            host == "127.0.0.1"
                || host == "localhost"
                || host == "[::1]"
                || host == "::1"
                || token.is_some(),
            "a relay bound beyond loopback requires a bearer token; set {token_env}"
        );
        let token_required = token.is_some();
        let relay = cortana::relay::RelayServer::open(data_dir, token)?;
        let listener = tokio::net::TcpListener::bind(bind)
            .await
            .with_context(|| format!("failed to bind relay on {bind}"))?;
        println!(
            "{}",
            serde_json::json!({
                "contract_version": "cortana.relay.v1",
                "bind": bind,
                "token_required": token_required,
            })
        );
        return relay.serve(listener).await;
    }
    if let Some(Command::Tenant { action }) = cli.command.as_ref() {
        return manage_tenant(action);
    }
    if let Some(Command::Team { action }) = cli.command.as_ref() {
        return manage_team(action);
    }
    if let Some(Command::Source { action }) = cli.command.as_ref() {
        return remove_source(&config_path, action);
    }
    // Store::open may run schema/backfill migrations and ensure_fingerprint
    // below may write metadata. Acquire the same process-wide lock before
    // opening the store for commands that mutate the index so startup work
    // cannot overlap another sync, backup, or restore.
    let startup_lock = if command_requires_sync_lock(cli.command.as_ref()) {
        Some(SyncLock::acquire(&config.data_dir.join("sync.lock"))?)
    } else {
        None
    };
    let store = Store::open(&config.database_path())?;
    store.configure_audit_limit(config.auth.audit_max_events);
    store.configure_memory_limit(config.memory.max_active)?;
    store.configure_vector_cache(
        config.query.vector_cache,
        std::time::Duration::from_secs(config.query.vector_cache_idle_seconds),
    )?;
    store.configure_vector_ann(config.query.vector_ann);
    if let Some(Command::PushVectors) = cli.command.as_ref() {
        let backend = config
            .query
            .vector_backend
            .as_ref()
            .context("configure query.vector_backend before pushing vectors")?;
        let backend = cortana::vector_backends::connect(&config, backend).await?;
        let report = cortana::vector_backends::push_vectors(&store, backend.as_ref()).await?;
        println!("{}", serde_json::to_string(&report)?);
        return Ok(());
    }
    if let Some(backend) = &config.query.vector_backend {
        cortana::vector_backends::configure_store(&store, &config, backend).await?;
    }
    if let Some(Command::Memory { action }) = cli.command.as_ref() {
        return manage_memory(&config, &store, action);
    }
    if let Some(Command::Acl { action }) = cli.command.as_ref() {
        let _lock = startup_lock.as_ref();
        if matches!(action, AclAction::Apply { .. }) {
            anyhow::ensure!(_lock.is_some(), "missing startup sync lock for ACL apply");
        }
        return manage_acl(&config, &store, action);
    }
    if let Some(Command::Audit { action }) = cli.command.as_ref() {
        return manage_audit(&config, &store, action);
    }
    if let Some(Command::Identity { action }) = cli.command.as_ref() {
        return manage_identity(&config, &store, action);
    }
    if let Some(Command::SyncBundle { action }) = cli.command.as_ref() {
        return manage_sync(&config, &store, action).await;
    }
    if let Some(Command::Fleet { action }) = cli.command.as_ref() {
        return manage_fleet(&config, &store, action);
    }
    if let Some(Command::Migrations { action }) = cli.command.as_ref() {
        return manage_migrations(&store, action);
    }
    if let Some(Command::ExportVault {
        output,
        workspaces,
        dry_run,
    }) = cli.command.as_ref()
    {
        let cancellation = Cancellation::install();
        let options = cortana::vault_export::VaultExportOptions {
            output: output.clone(),
            workspaces: workspaces.iter().cloned().collect::<BTreeSet<_>>(),
            principal_acl: vec!["*".into()],
            dry_run: *dry_run,
            cancel: Arc::clone(&cancellation.requested),
            progress: Some(Arc::new(|progress| {
                eprintln!(
                    "{}",
                    serde_json::to_string(&progress).unwrap_or_else(|_| {
                        "{\"phase\":\"progress-serialization-failed\"}".into()
                    })
                );
            })),
        };
        let result = cortana::vault_export::export_vault(&store, &options);
        cancellation.stop();
        println!("{}", serde_json::to_string_pretty(&result?)?);
        return Ok(());
    }
    let cache_max_entries = config.embedding.cache_max_entries;
    let base_embedder: Arc<dyn Embedder> = if cli.offline {
        Arc::new(DeterministicEmbedder::new(256))
    } else {
        let api_key = config
            .embedding
            .api_key_env
            .as_deref()
            .map(|name| {
                cortana::auth::provider_secret(&config, name)?.with_context(|| {
                    format!("embedding credential reference {name} is not configured")
                })
            })
            .transpose()?;
        Arc::new(OpenAiEmbedder::new(config.embedding.clone(), api_key)?)
    };
    if let Some(Command::Readiness {
        api_url,
        max_backup_age_hours,
        storage_timeout_seconds,
        allow_sync_service,
    }) = cli.command.as_ref()
    {
        let report = cortana::readiness::run(
            &config,
            &store,
            base_embedder.as_ref(),
            api_url,
            *max_backup_age_hours,
            *storage_timeout_seconds,
            *allow_sync_service,
        )
        .await;
        println!("{}", serde_json::to_string_pretty(&report)?);
        anyhow::ensure!(report.passed, "production readiness checks failed");
        return Ok(());
    }
    if let Some(Command::MigrateEmbedding { from, force }) = cli.command.as_ref() {
        return migrate_embedding_generation(&config, &store, base_embedder.as_ref(), from, *force);
    }
    if let Some(Command::RebuildEmbeddings { from, force }) = cli.command.as_ref() {
        let rebuild_embedder: Arc<dyn Embedder> = Arc::new(CachedEmbedder::with_limit(
            store.clone(),
            base_embedder.clone(),
            cache_max_entries,
        ));
        return rebuild_embedding_generation(
            &config,
            &store,
            rebuild_embedder.as_ref(),
            from,
            *force,
        )
        .await;
    }
    let fingerprint = base_embedder.fingerprint();
    if config.embedding.service.managed.is_some() {
        store.ensure_managed_fingerprint(&fingerprint)?;
    } else {
        store.ensure_fingerprint(&fingerprint)?;
    }
    let embedder: Arc<dyn Embedder> = Arc::new(CachedEmbedder::with_limit(
        store.clone(),
        base_embedder,
        cache_max_entries,
    ));

    match cli.command {
        Some(Command::Doctor { .. }) => doctor(&store, embedder.as_ref()).await,
        Some(
            Command::Hardware { .. }
            | Command::Models { .. }
            | Command::Backup { .. }
            | Command::Verify { .. }
            | Command::Restore { .. }
            | Command::EmbeddingService
            | Command::Service { .. }
            | Command::Readiness { .. }
            | Command::Acl { .. }
            | Command::Audit { .. }
            | Command::Identity { .. }
            | Command::SyncBundle { .. }
            | Command::Fleet { .. }
            | Command::Tenant { .. }
            | Command::Team { .. }
            | Command::Source { .. }
            | Command::Migrations { .. }
            | Command::PushVectors
            | Command::Relay { .. }
            | Command::ProviderModels { .. },
        ) => {
            unreachable!()
        }
        Some(Command::Ingest { input }) => {
            // JSONL ingestion mutates the same index and operational metadata as
            // configured syncs. Serialize it with sync, backup, restore, and
            // embedding operations so a direct CLI ingest cannot race a
            // snapshot or leave partially updated sync state behind.
            let _lock = startup_lock
                .as_ref()
                .context("missing startup sync lock for ingest")?;
            ingest(&store, embedder.as_ref(), &input).await
        }
        Some(Command::ImportEmbeddings {
            input,
            no_reconcile,
        }) => {
            let _lock = startup_lock
                .as_ref()
                .context("missing startup sync lock for embedded import")?;
            import_embeddings(
                &store,
                embedder.as_ref(),
                &input,
                config.embedding.dimension,
                config.embedding.cache_max_entries,
                !no_reconcile,
            )
        }
        Some(Command::SyncFiles {
            root,
            source,
            project,
            plan: false,
            max_documents,
            max_bytes,
            max_seconds,
            exclude,
        }) => {
            let _lock = startup_lock
                .as_ref()
                .context("missing startup sync lock for filesystem sync")?;
            let recovered = store.recover_interrupted_syncs()?;
            if recovered > 0 {
                tracing::info!(
                    recovered,
                    "cancelled sync runs orphaned by an interrupted process"
                );
            }
            let source = ad_hoc_filesystem_source(root, source, project, &exclude);
            let limits = SourceLimits::resolve(
                &config,
                &source,
                SyncOverrides {
                    max_documents,
                    max_bytes,
                    max_seconds,
                },
            )?;
            let cancellation = Cancellation::install();
            let canonical_source = canonical_source(&source);
            let run_id = store.begin_sync(
                &canonical_source,
                &source.project,
                limits.max_documents,
                limits.max_bytes,
                limits.max_seconds,
            )?;
            let control = SourceControl {
                limits,
                started: Instant::now(),
                cancellation: &cancellation,
                progress: Some(SyncProgress {
                    store: store.clone(),
                    run_id: run_id.clone(),
                }),
            };
            let result =
                sync_source_documents(&config, &store, embedder.as_ref(), &source, &control, false)
                    .await;
            let result = match result {
                Ok(scope) => {
                    store.finish_sync(
                        &run_id,
                        SyncRunStatus::Succeeded,
                        Some(scope.documents),
                        Some(scope.bytes),
                        Some(0),
                    )?;
                    Ok(())
                }
                Err(error) => {
                    store.finish_sync(&run_id, failure_status(&error), None, None, None)?;
                    Err(error)
                }
            };
            cancellation.stop();
            result
        }
        Some(Command::Sync {
            source,
            no_reconcile,
            remove_emptied,
            plan: false,
            max_documents,
            max_bytes,
            max_seconds,
            require_validation: _,
        }) => {
            let _lock = startup_lock
                .as_ref()
                .context("missing startup sync lock for configured sync")?;
            let recovered = store.recover_interrupted_syncs()?;
            if recovered > 0 {
                tracing::info!(
                    recovered,
                    "cancelled sync runs orphaned by an interrupted process"
                );
            }
            let cancellation = Cancellation::install();
            let result = sync_configured_sources(
                &config,
                &store,
                embedder.as_ref(),
                source.as_deref(),
                match (no_reconcile, remove_emptied) {
                    (true, _) => Reconcile::Off,
                    (false, false) => Reconcile::KeepEmptied,
                    (false, true) => Reconcile::RemoveEmptied,
                },
                SyncOverrides {
                    max_documents,
                    max_bytes,
                    max_seconds,
                },
                &cancellation,
            )
            .await;
            cancellation.stop();
            result
        }
        Some(Command::Search {
            query,
            project,
            source,
            limit,
        }) => {
            let reranker = cortana::rerank::configured_reranker_from_config(&config)?;
            search(
                &store,
                &embedder,
                &query,
                project.as_deref(),
                source.as_deref(),
                limit,
                config.query.retrieval_tuning(),
                reranker.as_deref(),
            )
            .await
        }
        Some(Command::Context {
            query,
            project,
            source,
            limit,
            max_tokens,
        }) => {
            let reranker = cortana::rerank::configured_reranker_from_config(&config)?;
            let started = Instant::now();
            let project = project.as_deref();
            let source = source.as_deref();
            let result = context_bundle(
                &store,
                &embedder,
                &query,
                project,
                source,
                limit,
                max_tokens.unwrap_or(config.query.context_tokens),
                config.query.retrieval_tuning(),
                reranker.as_deref(),
            )
            .await;
            match result {
                Ok(bundle) => {
                    record_cli_context_audit(
                        &store,
                        config.auth.audit_max_events,
                        project,
                        source,
                        if bundle.degradation.is_some() {
                            "degraded"
                        } else {
                            "succeeded"
                        },
                        Some(bundle.evidence.len().saturating_add(bundle.memories.len())),
                        started,
                    );
                    let mut stdout = std::io::BufWriter::new(std::io::stdout());
                    serde_json::to_writer_pretty(&mut stdout, &bundle)?;
                    writeln!(stdout)?;
                    Ok(())
                }
                Err(error) => {
                    record_cli_context_audit(
                        &store,
                        config.auth.audit_max_events,
                        project,
                        source,
                        "failed",
                        None,
                        started,
                    );
                    Err(error)
                }
            }
        }
        Some(Command::Serve {
            address,
            web_dir,
            no_web,
            allow_remote,
            allow_plaintext_remote,
            addon_root,
        }) => {
            if cortana::auth::ensure_default_owner_auth(&config_path, &config)? {
                config = Config::load(Some(&config_path))?;
                config.load_environment()?;
                tracing::info!(
                    "configured the per-install owner bearer token in private auth storage"
                );
            }
            if let Some(root) = addon_root.as_deref() {
                let host = cortana::addon::AddonHost::new(root);
                anyhow::ensure!(
                    !allow_remote,
                    "the App Library add-on serves loopback only; drop --allow-remote"
                );
                anyhow::ensure!(
                    config.data_dir.starts_with(host.addon_root()),
                    "add-on data_dir must live under {} so removal leaves no residue",
                    host.addon_root().display()
                );
                // Refuse to serve a release whose signed manifest, binary and
                // install record do not all agree (the host checks the same
                // before it launches us; this covers any other launcher).
                // Debug builds are never release-signed, so they only warn.
                let executable = std::env::current_exe()?;
                if let Err(error) = host
                    .verify_installed_release(&cortana::addon::release_trusted_keys(), &executable)
                {
                    anyhow::ensure!(
                        cfg!(debug_assertions),
                        "the installed add-on release failed verification ({error}); \
                         reinstall it from the App Library"
                    );
                    tracing::warn!(%error, "debug build: serving an unverified add-on release");
                }
                #[cfg(unix)]
                if let Some(parent) =
                    addon_parent_pid(std::env::var("CORTANA_ADDON_PARENT_PID").ok().as_deref())
                {
                    spawn_addon_parent_guard(parent);
                }
            }
            store.validate_gitlab_sources(&config)?;
            let auth = cortana::auth::AuthPolicy::from_config_file_preferred(&config)?;
            anyhow::ensure!(
                !allow_remote || auth.requires_token(),
                "--allow-remote requires configured [[auth.tokens]]"
            );
            let web_dir = (!no_web)
                .then(|| workspace_directory(web_dir.as_deref()))
                .transpose()?;
            let query_api_key = config
                .query
                .api_key_env
                .as_deref()
                .map(|name| {
                    cortana::auth::provider_secret(&config, name)?.with_context(|| {
                        format!("query credential reference {name} is not configured")
                    })
                })
                .transpose()?;
            let query_model = cortana::answer::configured_model(&config.query, query_api_key)?;
            let reranker = cortana::rerank::configured_reranker_from_config(&config)?;
            let answer = cortana::answer::AnswerEngine::new(
                store.clone(),
                embedder.clone(),
                query_model,
                config.query.clone(),
            );
            let brain = configured_mcp(&config, store.clone(), embedder.clone(), reranker.clone());
            let mode = if allow_plaintext_remote {
                api::ServeMode::PlaintextRemote
            } else if allow_remote {
                api::ServeMode::LoopbackProxy
            } else {
                api::ServeMode::Local
            };
            api::serve(
                api::AppState::new(store, embedder)
                    .with_mcp(brain)
                    .with_config(&config, service::sync_job_installed())
                    .with_answer_engine(answer)
                    .with_reranker(reranker)
                    .with_auth_policy(auth)
                    .with_auth_config_path(config_path.clone())
                    .with_addon_root_option(addon_root),
                &address,
                web_dir.as_deref(),
                mode,
            )
            .await
        }
        Some(Command::Mcp { token_env, .. }) => {
            store.validate_gitlab_sources(&config)?;
            let reloadable_token_env = token_env.clone();
            let principal = if let Some(name) = token_env {
                let token = config
                    .environment
                    .get(&name)
                    .cloned()
                    .or_else(|| std::env::var(&name).ok())
                    .with_context(|| format!("MCP token environment variable {name} is not set"))?;
                let auth = cortana::auth::AuthPolicy::from_config_file_preferred(&config)?;
                auth.authenticate(&token)
                    .context("MCP token does not match a configured [[auth.tokens]] principal")?
            } else {
                cortana::auth::Principal::local("local-mcp")
            };
            let reranker = cortana::rerank::configured_reranker_from_config(&config)?;
            let server = configured_mcp(&config, store, embedder, reranker)
                .with_principal(principal)
                .with_rate_limit(config.auth.rate_limit.clone())?;
            let server = if let Some(token_env) = reloadable_token_env {
                server.with_reloadable_principal(config_path.clone(), token_env)
            } else {
                server
            };
            mcp::serve(server).await
        }
        Some(
            Command::Init { .. }
            | Command::MigrateHermes { .. }
            | Command::MigrateEmbedding { .. }
            | Command::RebuildEmbeddings { .. }
            | Command::Eval { .. }
            | Command::AuthorizeGoogle { .. }
            | Command::AuthorizeGithub { .. }
            | Command::AuthorizeDiscord { .. }
            | Command::AuthorizeSlack { .. }
            | Command::GithubRepositories { .. }
            | Command::DiscordChannels { .. }
            | Command::DiscordServers { .. }
            | Command::SlackWorkspaces { .. }
            | Command::BuzzCommunities { .. }
            | Command::ValidateSource { .. }
            | Command::CheckSource { .. }
            | Command::Memory { .. }
            | Command::ExportVault { .. }
            | Command::Sync { plan: true, .. }
            | Command::SyncFiles { plan: true, .. }
            | Command::Runtime { .. }
            | Command::Principal { .. }
            | Command::HttpReference
            | Command::Connect(_),
        )
        | None => unreachable!(),
    }
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("cortana=info,tower_http=info"));
    // Colour codes are noise in the logs of services and of Desktop's jobs.
    let color = std::io::IsTerminal::is_terminal(&std::io::stderr())
        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(color)
        .with_writer(std::io::stderr)
        .try_init();
}

fn command_requires_sync_lock(command: Option<&Command>) -> bool {
    matches!(
        command,
        Some(
            Command::Ingest { .. }
                | Command::ImportEmbeddings { .. }
                | Command::SyncFiles { plan: false, .. }
                | Command::Sync { plan: false, .. }
                | Command::Acl {
                    action: AclAction::Apply { .. },
                }
                | Command::Memory {
                    action: MemoryAction::Remember { .. }
                        | MemoryAction::Forget { .. }
                        | MemoryAction::Candidate { .. },
                }
                // Identity, fleet, and bundle operations can change or emit
                // sync-capable state. Lock them before opening the Store so a
                // restore cannot pass preflight while one is being committed.
                | Command::Identity { .. }
                | Command::SyncBundle { .. }
                | Command::Fleet { .. }
        )
    )
}
