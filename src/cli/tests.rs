use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use clap::Parser;

use super::{
    AclAction, Cancellation, Cli, Command, DEFAULT_CONTEXT_LIMIT, FleetAction, IdentityAction,
    MemoryAction, Reconcile, ServiceAction, SourceControl, SourceLimits, SyncBundleAction,
    SyncLock, SyncOverrides, SyncProgress, SyncRunStatus, cleanup_connector_spools,
    command_requires_sync_lock, configured_connector_command, connector_ran_out, context_bundle,
    ensure_recurring_sync_validated, failure_status, flush_ingest_batch, import_embeddings, ingest,
    ingest_documents, ingest_documents_controlled, manage_memory, normalize_documents,
    publish_private_file, require_sync_validation, sync_configured_sources, sync_source_documents,
    validate_configured_source, validate_connector_spool, validation_overrides,
    write_bounded_candidate_json,
};
#[cfg(unix)]
use super::{private_file, run_connector_to_spool};
use cortana::chunking::chunk_document;
use cortana::config::{Config, SourceConfig};
use cortana::embed::{DeterministicEmbedder, Embedder};
use cortana::memory::MemoryInput;
use cortana::model::Document;
use cortana::source_validation::{SourceValidationStatus, configuration_fingerprint, record};
use cortana::store::Store;

#[test]
fn candidate_json_writer_enforces_the_final_cli_byte_bound() {
    let mut compact = Vec::new();
    write_bounded_candidate_json(&mut compact, &vec!["line one\nline two"])
        .expect("bounded compact output");
    assert_eq!(compact, b"[\"line one\\nline two\"]\n");

    let mut oversized = Vec::new();
    let error = write_bounded_candidate_json(
        &mut oversized,
        &vec!["x".repeat(cortana::observation::MAX_CANDIDATE_RESPONSE_BYTES)],
    )
    .expect_err("oversized final output must fail closed");
    assert!(
        error
            .to_string()
            .contains("exceeded the response byte limit")
    );
    assert!(oversized.is_empty());
}

#[test]
fn acl_plan_can_include_unmapped_public_projects_in_quarantine() {
    let cli = Cli::try_parse_from([
        "cortana",
        "acl",
        "plan",
        "--project",
        "work=work",
        "--quarantine-unmapped",
    ])
    .expect("ACL plan command");
    match cli.command {
        Some(Command::Acl {
            action:
                AclAction::Plan {
                    projects,
                    quarantine_unmapped,
                },
        }) => {
            assert_eq!(projects, vec!["work=work"]);
            assert!(quarantine_unmapped);
        }
        _ => panic!("expected the ACL plan subcommand"),
    }
}

#[test]
fn validate_source_defaults_to_safe_read_only_bounds() {
    let defaults = validation_overrides(None, None, None);
    assert_eq!(defaults.max_documents, Some(25));
    assert_eq!(defaults.max_bytes, Some(5 * 1024 * 1024));
    assert_eq!(defaults.max_seconds, Some(60));

    let explicit = validation_overrides(Some(100), Some(64 * 1024 * 1024), Some(900));
    assert_eq!(explicit.max_documents, Some(100));
    assert_eq!(explicit.max_bytes, Some(64 * 1024 * 1024));
    assert_eq!(explicit.max_seconds, Some(900));
}

#[test]
fn failure_status_categorizes_sync_errors_by_retry_profile() {
    use anyhow::{Context, anyhow};
    use cortana::connectors::SourceStop;

    let cancelled = anyhow!(SourceStop::Cancelled("operation stopped".into()));
    assert_eq!(failure_status(&cancelled).as_str(), "cancelled");

    let ran_out = Err::<(), _>(anyhow!(SourceStop::BudgetExceeded("took too long".into())))
        .context("source work-doc was not synced")
        .unwrap_err();
    assert_eq!(failure_status(&ran_out).as_str(), "budget_exceeded");
    assert_eq!(
        format!("{ran_out:#}"),
        "source work-doc was not synced: took too long"
    );

    let failed = anyhow!("unexpected ingestion pipeline failure");
    assert_eq!(failure_status(&failed).as_str(), "failed");
}

#[test]
fn a_source_name_never_decides_the_failure_status() {
    use anyhow::anyhow;

    for name in ["cancelled-orders", "budget-2027", "safety bounds"] {
        let error = anyhow!("connector {name} failed: connection reset");
        assert_eq!(failure_status(&error).as_str(), "failed", "{name}");
    }
}

#[test]
fn a_connector_that_reached_its_own_limit_is_recognized_by_its_last_line() {
    for message in [
        "RuntimeError: GitLab activity page budget exceeded",
        "Traceback (most recent call last):\nRuntimeError: GitLab API retry budget exhausted",
        "CrawlIncomplete: crawl exceeds its byte budget of 100",
        "request timed out after 120 seconds",
    ] {
        assert!(connector_ran_out(message), "{message}");
    }
    for message in [
        "",
        "HTTP 404: project team/budget was not found",
        "page budget exceeded, continuing\nRuntimeError: HTTP 401",
    ] {
        assert!(!connector_ran_out(message), "{message}");
    }
}

#[test]
fn a_failed_export_keeps_the_file_it_would_have_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("export.json");
    let entries = || std::fs::read_dir(directory.path()).unwrap().count();
    let half = |writer: &mut dyn Write| -> anyhow::Result<()> {
        writer.write_all(b"half")?;
        writer.flush()?;
        anyhow::bail!("no space left on device")
    };

    assert!(publish_private_file(&path, false, "export", half).is_err());
    assert_eq!(entries(), 0, "an unfinished new export is removed");

    std::fs::write(&path, "old").unwrap();
    assert!(publish_private_file(&path, true, "export", half).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    assert_eq!(entries(), 1);

    let whole = |writer: &mut dyn Write| Ok(writer.write_all(b"new")?);
    assert!(publish_private_file(&path, false, "export", whole).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    publish_private_file(&path, true, "export", whole).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    assert_eq!(entries(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn batch_capacity_is_bounded_by_the_document_budget() {
    // An arbitrarily large configured batch size must never become an
    // oversized preallocation on a run with a small document budget.
    let tiny_budget = SourceLimits {
        max_documents: 1,
        max_bytes: 1024,
        max_seconds: 60,
        document_batch_size: usize::MAX,
        request_concurrency: 1,
    };
    assert_eq!(tiny_budget.batch_capacity(), 1);

    // max_documents=10 with a batch size larger than the cap: the batch
    // preallocates for the cap, never beyond it.
    let bounded = SourceLimits {
        max_documents: 10,
        max_bytes: 1024,
        max_seconds: 60,
        document_batch_size: 16,
        request_concurrency: 1,
    };
    assert_eq!(bounded.batch_capacity(), 10);

    // Capacity is only an allocation hint: when the budget permits, the
    // full configured batch size is still used for preallocation.
    let unbounded = SourceLimits {
        max_documents: usize::MAX,
        max_bytes: u64::MAX,
        max_seconds: 3600,
        document_batch_size: 16,
        request_concurrency: 1,
    };
    assert_eq!(unbounded.batch_capacity(), 16);
}

#[tokio::test]
async fn connector_spool_validation_rejects_snapshots_over_the_document_budget() {
    // Reconciliation runs validate the full uncapped spool and must keep
    // failing closed when a source exceeds its document budget instead of
    // silently truncating and deleting the remainder of the index.
    let directory = tempfile::tempdir().expect("temporary directory");
    let spool = directory.path().join("connector.jsonl");
    let mut lines = String::new();
    for index in 0..11 {
        let document = Document {
            source: "connector".into(),
            source_id: format!("doc-{index}"),
            title: "Document".into(),
            content: "body".into(),
            uri: None,
            updated_at: Utc::now(),
            project: "work".into(),
            acl: Vec::new(),
            metadata: serde_json::json!({}),
        };
        lines.push_str(&serde_json::to_string(&document).expect("serialize"));
        lines.push('\n');
    }
    std::fs::write(&spool, lines).expect("spool");

    let source = SourceConfig {
        name: "over-budget".into(),
        kind: "external".into(),
        project: "work".into(),
        ..SourceConfig::default()
    };
    let cancellation = Cancellation::inert();
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 10,
            max_bytes: 1024 * 1024,
            max_seconds: 60,
            document_batch_size: 16,
            request_concurrency: 1,
        },
        started: std::time::Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };

    let error = validate_connector_spool(&spool, &source, &control)
        .err()
        .expect("over-budget spool must be rejected");
    assert!(
        format!("{error:#}").contains("document budget"),
        "unexpected error: {error:#}"
    );
    cancellation.stop();
}

#[test]
fn bounded_validation_caps_builtin_drive_without_mutating_cache() {
    let config = Config::default();
    let source = SourceConfig {
        name: "work-drive".into(),
        kind: "google-drive".into(),
        project: "work".into(),
        token: Some("/tmp/google-token.json".into()),
        ..SourceConfig::default()
    };

    let command = configured_connector_command(&config, &source, Some(25), true)
        .expect("bounded connector command");
    let no_cache = command
        .iter()
        .position(|argument| argument == "--no-cache")
        .expect("validation must disable persistent caches");
    let subcommand = command
        .iter()
        .position(|argument| argument == "google-drive")
        .expect("Drive connector subcommand");
    assert!(no_cache < subcommand);
    assert_eq!(
        command
            .windows(2)
            .find(|window| window[0] == "--max-documents")
            .map(|window| window[1].as_str()),
        Some("25")
    );
}

#[test]
fn website_sources_pass_urls_allowlist_and_page_budget() {
    let config = Config::default();
    let mut source = filesystem_source("docs-site");
    source.kind = "website".into();
    source.root = None;
    source.max_documents = Some(40);
    source.urls = vec!["https://docs.example.test/sitemap.xml".into()];
    source.allowed_domains = vec![".example.test".into()];
    let command = configured_connector_command(&config, &source, None, false)
        .expect("website connector command");
    let subcommand = command
        .iter()
        .position(|argument| argument == "website")
        .expect("website subcommand");
    assert_eq!(
        command[subcommand + 1..].to_vec(),
        [
            "--url",
            "https://docs.example.test/sitemap.xml",
            "--allow-domain",
            ".example.test",
            "--max-pages",
            "40"
        ]
        .map(String::from)
        .to_vec()
    );
    source.urls.clear();
    assert!(configured_connector_command(&config, &source, None, false).is_err());
}

#[test]
fn drive_permission_acl_reaches_the_connector_and_fails_closed() {
    let config = Config::default();
    let mut source = filesystem_source("work-drive");
    source.kind = "google-drive".into();
    source.root = None;
    source.token = Some("/tmp/google-token.json".into());
    source.permission_acl = true;
    let command = configured_connector_command(&config, &source, None, false)
        .expect("Drive connector command");
    let subcommand = command
        .iter()
        .position(|argument| argument == "google-drive")
        .expect("Drive connector subcommand");
    assert!(command[subcommand + 1..].contains(&"--permission-acl".to_string()));

    let mut mapped = Document {
        source: "google-drive".into(),
        source_id: "shared".into(),
        title: "Shared".into(),
        content: "body".into(),
        uri: None,
        updated_at: Utc::now(),
        project: "work".into(),
        acl: vec!["google-drive:user:alice@example.test".into()],
        metadata: serde_json::json!({}),
    };
    let mut unmapped = mapped.clone();
    unmapped.source_id = "unmapped".into();
    unmapped.acl = Vec::new();
    let mut documents = [mapped.clone(), unmapped];
    normalize_documents(&mut documents, &source);
    assert_eq!(documents[0].acl, mapped.acl);
    assert_eq!(
        documents[1].acl,
        vec!["google-drive:restricted".to_string()]
    );
    // Only the restricted file is hidden from Alice; Bob sees neither.
    let alice = ["google-drive:user:alice@example.test".to_string()];
    let bob = ["google-drive:user:bob@example.test".to_string()];
    assert!(cortana::auth::acl_allows(&documents[0].acl, &alice));
    assert!(!cortana::auth::acl_allows(&documents[1].acl, &alice));
    assert!(!cortana::auth::acl_allows(&documents[0].acl, &bob));

    mapped.acl.clear();
    source.permission_acl = false;
    let mut documents = [mapped];
    normalize_documents(&mut documents, &source);
    assert_eq!(
        documents[0].acl,
        vec!["work".to_string()],
        "off keeps the source ACL"
    );

    source.kind = "gmail".into();
    source.permission_acl = true;
    assert!(configured_connector_command(&config, &source, None, false).is_err());
}

#[test]
fn bounded_sync_caps_builtin_drive_without_no_cache() {
    let config = Config::default();
    let source = SourceConfig {
        name: "work-drive".into(),
        kind: "google-drive".into(),
        project: "work".into(),
        token: Some("/tmp/google-token.json".into()),
        ..SourceConfig::default()
    };

    let command = configured_connector_command(&config, &source, Some(1), false)
        .expect("bounded sync connector command");
    assert!(
        command.iter().all(|argument| argument != "--no-cache"),
        "a bounded sync must not disable persistent caches"
    );
    assert_eq!(
        command
            .windows(2)
            .filter(|window| window[0] == "--max-documents")
            .map(|window| window[1].as_str())
            .collect::<Vec<_>>(),
        vec!["1", "1"],
        "the cap must be passed both at root level and to the Drive subcommand"
    );
    let subcommand = command
        .iter()
        .position(|argument| argument == "google-drive")
        .expect("Drive connector subcommand");
    assert!(
        command[subcommand + 1..]
            .windows(2)
            .any(|window| window[0] == "--max-documents" && window[1] == "1"),
        "the Drive subcommand cap must follow the subcommand"
    );
}

#[test]
fn github_connector_commands_include_only_explicit_repositories() {
    let config = Config::default();
    let source = SourceConfig {
        name: "work-github".into(),
        kind: "github".into(),
        project: "work".into(),
        repositories: vec!["acme/one".into(), "acme/two".into()],
        token_env: Some("GITHUB_TOKEN".into()),
        ..SourceConfig::default()
    };
    let command = configured_connector_command(&config, &source, Some(25), true)
        .expect("GitHub connector command");
    assert!(
        command
            .windows(2)
            .any(|pair| pair[0] == "--repo" && pair[1] == "acme/one")
    );
    assert!(
        command
            .windows(2)
            .any(|pair| pair[0] == "--repo" && pair[1] == "acme/two")
    );
    assert!(
        command
            .windows(2)
            .any(|pair| pair[0] == "--token-env" && pair[1] == "GITHUB_TOKEN")
    );
    assert!(command.iter().any(|argument| argument == "github"));
}

#[test]
fn external_connector_commands_never_receive_budget_flags() {
    let config = Config::default();
    let source = SourceConfig {
        name: "external-demo".into(),
        kind: "external".into(),
        project: "work".into(),
        command: vec![
            "/usr/bin/upstream-sync".into(),
            "--profile".into(),
            "prod".into(),
        ],
        ..SourceConfig::default()
    };

    let command = configured_connector_command(&config, &source, Some(25), true)
        .expect("external connector command");
    assert_eq!(
        command, source.command,
        "external commands must keep their exact invocation"
    );
}

#[test]
fn recurring_sync_requires_current_validation_for_each_enabled_source() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    config.sources.push(SourceConfig {
        name: "work-code".into(),
        kind: "filesystem".into(),
        project: "work".into(),
        root: Some(directory.path().join("code")),
        source: Some("work-code".into()),
        ..SourceConfig::default()
    });

    let error = ensure_recurring_sync_validated(&config)
        .expect_err("missing source validation must block recurring sync");
    assert!(error.to_string().contains("work-code"));
    assert!(error.to_string().contains("current successful validation"));
}

#[test]
fn recurring_sync_rejects_unbounded_validation_freshness() {
    let mut config = Config::default();
    config.ingestion.validation_max_age_hours = 0;

    let error = ensure_recurring_sync_validated(&config)
        .expect_err("recurring sync must reject an unbounded validation age");
    assert!(
        error
            .to_string()
            .contains("requires a positive ingestion.validation_max_age_hours")
    );
}

#[test]
fn selected_reconciling_sync_rejects_unbounded_validation_freshness() {
    let mut config = Config::default();
    config.sources.push(filesystem_source("work-code"));
    config.ingestion.validation_max_age_hours = 0;

    let error = require_sync_validation(&config, Some("work-code"), SyncOverrides::default(), true)
        .expect_err("single-source reconciling sync must reject an unbounded validation age");
    assert!(
        error
            .to_string()
            .contains("requires a positive ingestion.validation_max_age_hours")
    );
}

#[test]
fn recurring_sync_requires_a_fresh_validation_not_just_a_successful_one() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    let source = SourceConfig {
        name: "work-code".into(),
        kind: "filesystem".into(),
        project: "work".into(),
        root: Some(directory.path().join("code")),
        source: Some("work-code".into()),
        ..SourceConfig::default()
    };
    config.sources.push(source.clone());
    let limits = SourceLimits::resolve(&config, &source, SyncOverrides::default())
        .expect("resolved budgets");
    let mut status = cortana::source_validation::SourceValidationStatus {
        source: source.name.clone(),
        project: source.project.clone(),
        kind: source.kind.clone(),
        status: "succeeded".into(),
        validated_at: chrono::Utc::now() - chrono::Duration::days(30),
        documents: Some(1),
        bytes: Some(8),
        secret_paths_skipped: None,
        max_documents: limits.max_documents,
        max_bytes: limits.max_bytes,
        max_seconds: limits.max_seconds,
        configuration_fingerprint: Some(
            cortana::source_validation::configuration_fingerprint(&source).unwrap(),
        ),
        complete: Some(true),
        error: None,
    };
    cortana::source_validation::record(directory.path(), status.clone())
        .expect("lapsed validation");

    let error = ensure_recurring_sync_validated(&config)
        .expect_err("a 30-day-old validation must not bless recurring sync");
    let message = format!("{error:#}");
    assert!(message.contains("30 days old"));
    assert!(message.contains("re-run validate-source"));

    status.validated_at = chrono::Utc::now();
    cortana::source_validation::record(directory.path(), status).expect("fresh validation");
    ensure_recurring_sync_validated(&config).expect("a fresh validation must bless recurring sync");
}

fn filesystem_source(name: &str) -> SourceConfig {
    SourceConfig {
        name: name.into(),
        kind: "filesystem".into(),
        project: "work".into(),
        root: Some(std::env::temp_dir()),
        source: Some(name.into()),
        max_documents: Some(25),
        max_bytes: Some(1024),
        max_duration_seconds: Some(60),
        ..SourceConfig::default()
    }
}

fn record_success(
    data_dir: &std::path::Path,
    source: &SourceConfig,
    max_documents: usize,
    max_bytes: u64,
    max_seconds: u64,
) {
    record(
        data_dir,
        SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "succeeded".into(),
            validated_at: Utc::now(),
            documents: Some(1),
            bytes: Some(64),
            secret_paths_skipped: None,
            max_documents,
            max_bytes,
            max_seconds,
            configuration_fingerprint: Some(configuration_fingerprint(source).unwrap()),
            complete: Some(true),
            error: None,
        },
    )
    .expect("record validation");
}

#[test]
fn guarded_sync_without_source_rejects_missing_or_stale_validations() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    let current = filesystem_source("work-code");
    let stale = filesystem_source("notes");
    config.sources.push(current.clone());
    config.sources.push(stale.clone());

    // The scheduled guard must fail as soon as any enabled source lacks a
    // current successful validation.
    let error = require_sync_validation(&config, None, SyncOverrides::default(), true)
        .expect_err("guarded run must reject a missing validation");
    assert!(format!("{error:#}").contains("work-code"));
    assert!(format!("{error:#}").contains("has not been validated"));

    record_success(directory.path(), &current, 25, 1024, 60);
    // The second source was validated at budgets below its configured limits.
    record_success(directory.path(), &stale, 10, 512, 30);
    let error = require_sync_validation(&config, None, SyncOverrides::default(), true)
        .expect_err("guarded run must reject a stale validation budget");
    assert!(format!("{error:#}").contains("notes"));
    assert!(format!("{error:#}").contains("smaller"));
}

#[test]
fn guarded_sync_without_source_passes_when_validations_cover_resolved_limits() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    let first = filesystem_source("work-code");
    let second = filesystem_source("notes");
    config.sources.push(first.clone());
    config.sources.push(second.clone());
    record_success(directory.path(), &first, 25, 1024, 60);
    record_success(directory.path(), &second, 25, 1024, 60);
    require_sync_validation(&config, None, SyncOverrides::default(), true)
        .expect("every enabled source is current at its configured budgets");

    // Run-level budget overrides raise the required validation coverage for
    // every source, exactly like the sync run they guard.
    let overrides = SyncOverrides {
        max_documents: Some(100),
        max_bytes: Some(2048),
        max_seconds: Some(300),
    };
    let error = require_sync_validation(&config, None, overrides, true)
        .expect_err("run-level overrides must be covered by validation");
    assert!(format!("{error:#}").contains("work-code"));
    assert!(format!("{error:#}").contains("smaller"));

    record_success(directory.path(), &first, 100, 2048, 300);
    record_success(directory.path(), &second, 100, 2048, 300);
    require_sync_validation(&config, None, overrides, true)
        .expect("re-validated sources cover the run-level limits");
}

#[test]
fn sampled_validation_blesses_only_equally_bounded_non_reconciling_syncs() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    let source = filesystem_source("work-code");
    config.sources.push(source.clone());
    record(
        directory.path(),
        SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "succeeded".into(),
            validated_at: Utc::now(),
            documents: Some(1),
            bytes: Some(64),
            secret_paths_skipped: None,
            max_documents: 25,
            max_bytes: 1024,
            max_seconds: 60,
            configuration_fingerprint: Some(configuration_fingerprint(&source).unwrap()),
            complete: Some(false),
            error: None,
        },
    )
    .expect("record sampled validation");

    require_sync_validation(&config, Some("work-code"), SyncOverrides::default(), false)
        .expect("an equally bounded non-reconciling trial sync accepts a sample");

    let error = require_sync_validation(&config, Some("work-code"), SyncOverrides::default(), true)
        .expect_err("a reconciling sync must reject a sampled validation");
    assert!(format!("{error:#}").contains("bounded sample"));
    assert!(format!("{error:#}").contains("--sample"));

    let error = require_sync_validation(&config, None, SyncOverrides::default(), true)
        .expect_err("the all-sources gate must reject a sampled validation");
    assert!(format!("{error:#}").contains("work-code"));
}

#[test]
fn validate_source_command_parses_the_sample_flag() {
    let cli = Cli::try_parse_from(["cortana", "validate-source", "work-code", "--sample"])
        .expect("validate-source with --sample");
    match cli.command.expect("command") {
        Command::ValidateSource { sample, .. } => assert!(sample),
        other => panic!("unexpected command: {other:?}"),
    }

    let cli = Cli::try_parse_from(["cortana", "validate-source", "work-code"])
        .expect("plain validate-source");
    match cli.command.expect("command") {
        Command::ValidateSource { sample, .. } => assert!(!sample),
        other => panic!("unexpected command: {other:?}"),
    }
}

#[test]
fn check_source_command_parses_without_validation_options() {
    let cli = Cli::try_parse_from(["cortana", "check-source", "work-code"])
        .expect("check-source command");
    match cli.command.expect("command") {
        Command::CheckSource { source } => assert_eq!(source, "work-code"),
        other => panic!("unexpected command: {other:?}"),
    }
}

#[test]
fn export_vault_requires_explicit_workspaces_and_supports_dry_run() {
    let cli = Cli::try_parse_from([
        "cortana",
        "export-vault",
        "/tmp/cortana-vault",
        "--workspace",
        "work",
        "--workspace",
        "personal",
        "--dry-run",
    ])
    .expect("vault export command");
    match cli.command.expect("command") {
        Command::ExportVault {
            output,
            workspaces,
            dry_run,
        } => {
            assert_eq!(output, std::path::PathBuf::from("/tmp/cortana-vault"));
            assert_eq!(workspaces, ["work", "personal"]);
            assert!(dry_run);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    let error = Cli::try_parse_from(["cortana", "export-vault", "/tmp/cortana-vault"])
        .expect_err("workspace selection is required");
    assert!(error.to_string().contains("--workspace"));
}

#[test]
fn recurring_vault_service_requires_explicit_scope_and_destination() {
    Cli::try_parse_from(["cortana", "service", "install"])
        .expect("safe service install remains available without a vault schedule");
    let cli = Cli::try_parse_from([
        "cortana",
        "service",
        "install",
        "--enable-vault-service",
        "--vault-output",
        "/tmp/cortana-vault",
        "--vault-workspace",
        "work",
        "--vault-seconds",
        "3600",
    ])
    .expect("approved vault schedule");
    match cli.command.expect("command") {
        Command::Service {
            action:
                ServiceAction::Install {
                    enable_vault_service,
                    vault_output,
                    vault_workspaces,
                    vault_seconds,
                    ..
                },
        } => {
            assert!(enable_vault_service);
            assert_eq!(
                vault_output,
                Some(std::path::PathBuf::from("/tmp/cortana-vault"))
            );
            assert_eq!(vault_workspaces, ["work"]);
            assert_eq!(vault_seconds, 3_600);
        }
        other => panic!("unexpected command: {other:?}"),
    }
    for args in [
        vec!["cortana", "service", "install", "--enable-vault-service"],
        vec![
            "cortana",
            "service",
            "install",
            "--vault-output",
            "/tmp/cortana-vault",
        ],
    ] {
        assert!(Cli::try_parse_from(args).is_err());
    }
}

#[tokio::test]
async fn filesystem_validation_records_a_partial_scope_only_when_sampled() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory.path().join("root");
    std::fs::create_dir_all(&root).expect("source root");
    std::fs::write(root.join("one.rs"), "aa").expect("first file");
    std::fs::write(root.join("two.rs"), "bb").expect("second file");
    std::fs::write(root.join(".env"), "synthetic fixture value").expect("environment file");
    std::fs::write(root.join("credentials.json"), "{}").expect("credential file");
    std::fs::create_dir_all(root.join(".aws")).expect("credential directory");
    std::fs::write(root.join(".aws/config.md"), "synthetic fixture value")
        .expect("credential directory entry");
    let data_dir = directory.path().join("data");
    let mut config = Config {
        data_dir: data_dir.clone(),
        ..Config::default()
    };
    config.sources.push(SourceConfig {
        name: "work-code".into(),
        kind: "filesystem".into(),
        project: "work".into(),
        root: Some(root),
        source: Some("work-code".into()),
        ..SourceConfig::default()
    });
    let cancellation = Cancellation::inert();

    // A root larger than the budget fails closed without --sample.
    let error = validate_configured_source(
        &config,
        "work-code",
        validation_overrides(Some(1), None, None),
        false,
        &cancellation,
    )
    .await
    .expect_err("an oversized root must fail a plain validation");
    assert!(format!("{error:#}").contains("1 document budget"));

    // The same bounded validation records a partial sample with --sample.
    validate_configured_source(
        &config,
        "work-code",
        validation_overrides(Some(1), None, None),
        true,
        &cancellation,
    )
    .await
    .expect("a sampled validation accepts an oversized root");
    let validations = cortana::source_validation::load(&data_dir).expect("validation state");
    let record = validations
        .get("work-code")
        .expect("persisted validation record");
    assert_eq!(record.status, "succeeded");
    assert_eq!(record.documents, Some(1));
    assert_eq!(record.complete, Some(false));

    // A root that fits the budget records a complete validation even with
    // --sample, so it keeps full-corpus authority.
    validate_configured_source(
        &config,
        "work-code",
        validation_overrides(Some(10), None, None),
        true,
        &cancellation,
    )
    .await
    .expect("a sample covering the whole corpus succeeds");
    let validations = cortana::source_validation::load(&data_dir).expect("validation state");
    assert_eq!(validations["work-code"].complete, Some(true));
    assert_eq!(validations["work-code"].documents, Some(2));
    assert_eq!(validations["work-code"].secret_paths_skipped, Some(3));

    // --sample is rejected for non-filesystem kinds before any connector
    // is contacted.
    let mut remote = SourceConfig {
        kind: "google-drive".into(),
        ..config.sources[0].clone()
    };
    remote.name = "drive".into();
    config.sources.push(remote);
    let error = validate_configured_source(
        &config,
        "drive",
        validation_overrides(None, None, None),
        true,
        &cancellation,
    )
    .await
    .expect_err("--sample must be rejected for connector sources");
    assert!(format!("{error:#}").contains("does not support --sample"));
    cancellation.stop();
}

#[tokio::test]
async fn filesystem_sync_reports_sensitive_paths_without_indexing_them() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory.path().join("root");
    std::fs::create_dir_all(&root).expect("source root");
    std::fs::write(root.join("keep.md"), "ordinary notes").expect("safe document");
    std::fs::write(root.join("credentials.json"), "synthetic fixture value")
        .expect("credential document");
    std::fs::create_dir_all(root.join(".ssh")).expect("credential directory");
    std::fs::write(root.join(".ssh/config.md"), "synthetic fixture value")
        .expect("credential directory entry");

    let mut config = Config {
        data_dir: directory.path().join("data"),
        ..Config::default()
    };
    let mut source = filesystem_source("work-code");
    source.root = Some(root);
    source.exclude_sensitive_files = true;
    config.sources.push(source.clone());
    let store = Store::open(&config.data_dir.join("cortana.sqlite3")).expect("store");
    let indexed_source = source.source.as_deref().unwrap_or(&source.name);
    for source_id in ["credentials.json", ".ssh/config.md"] {
        let previous = Document {
            source: indexed_source.to_string(),
            source_id: source_id.into(),
            title: source_id.into(),
            content: "synthetic previously indexed credential fixture".into(),
            uri: None,
            updated_at: chrono::Utc::now(),
            project: source.project.clone(),
            acl: Vec::new(),
            metadata: serde_json::json!({}),
        };
        store
            .upsert(
                &previous,
                &[(
                    "synthetic previously indexed credential fixture".into(),
                    vec![0.25, -0.5],
                )],
            )
            .expect("seed previously indexed sensitive path");
    }
    let embedder = BatchRecordingEmbedder {
        maximum: AtomicUsize::new(0),
    };
    let cancellation = Cancellation::inert();
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 10,
            max_bytes: 10_000,
            max_seconds: 10,
            document_batch_size: 10,
            request_concurrency: 1,
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };

    let scope = sync_source_documents(&config, &store, &embedder, &source, &control, false)
        .await
        .expect("sync safe source paths");

    assert_eq!(scope.documents, 1);
    assert_eq!(scope.secret_paths_skipped, 2);
    assert_eq!(
        store.all_chunks(None, None).expect("stored chunks").len(),
        1
    );
    assert_eq!(
        store
            .all_chunks(Some(&source.project), Some(indexed_source))
            .expect("source evidence after non-reconciling sync")
            .len(),
        1
    );
    cancellation.stop();
}

#[tokio::test]
async fn sensitive_root_transition_keeps_prior_safe_root_evidence() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let safe_root = directory.path().join("project");
    std::fs::create_dir_all(&safe_root).expect("safe source root");
    std::fs::write(safe_root.join("keep.md"), "ordinary project notes").expect("safe document");
    let sensitive_root = directory.path().join(".ssh");
    std::fs::create_dir_all(&sensitive_root).expect("sensitive source root");
    std::fs::write(
        sensitive_root.join("current.md"),
        "synthetic secret-path fixture",
    )
    .expect("sensitive path fixture");

    let mut config = Config {
        data_dir: directory.path().join("data"),
        ..Config::default()
    };
    let mut source = filesystem_source("work-code");
    source.root = Some(safe_root.clone());
    config.sources.push(source.clone());
    let store = Store::open(&config.data_dir.join("cortana.sqlite3")).expect("store");
    let source_identity = source.source.clone().unwrap_or_else(|| source.name.clone());
    let safe_document = cortana::connectors::filesystem_documents_with_options(
        &safe_root,
        &source_identity,
        &source.project,
        &source.exclude,
        true,
    )
    .expect("safe filesystem documents")
    .into_iter()
    .next()
    .expect("safe document");
    store
        .upsert(
            &safe_document,
            &[("ordinary project notes".into(), vec![0.25, -0.5])],
        )
        .expect("seed evidence from safe root");
    let previously_secret = Document {
        source: source_identity.clone(),
        source_id: "old-key.md".into(),
        title: "old-key.md".into(),
        content: "synthetic prior sensitive-root fixture".into(),
        uri: None,
        updated_at: chrono::Utc::now(),
        project: source.project.clone(),
        acl: Vec::new(),
        metadata: serde_json::json!({"root": ".ssh"}),
    };
    store
        .upsert(
            &previously_secret,
            &[(
                "synthetic prior sensitive-root fixture".into(),
                vec![0.25, -0.5],
            )],
        )
        .expect("seed evidence from a previously sensitive root");

    let cancellation = Cancellation::inert();
    let embedder = BatchRecordingEmbedder {
        maximum: AtomicUsize::new(0),
    };

    let safe_scope = {
        let control = SourceControl {
            limits: SourceLimits {
                max_documents: 10,
                max_bytes: 10_000,
                max_seconds: 10,
                document_batch_size: 10,
                request_concurrency: 1,
            },
            started: Instant::now(),
            cancellation: &cancellation,
            progress: None,
        };
        sync_source_documents(&config, &store, &embedder, &source, &control, false)
            .await
            .expect("non-reconciling safe-root sync removes stored sensitive-root evidence")
    };
    assert_eq!(safe_scope.documents, 1);
    assert_eq!(
        store
            .all_chunks(Some(&source.project), Some(&source_identity))
            .expect("safe-root evidence after provenance cleanup")
            .len(),
        1
    );

    store
        .upsert(
            &previously_secret,
            &[(
                "synthetic prior sensitive-root fixture".into(),
                vec![0.25, -0.5],
            )],
        )
        .expect("restore the old sensitive-root record for reverse transition");
    source.root = Some(sensitive_root);
    let scope = {
        let control = SourceControl {
            limits: SourceLimits {
                max_documents: 10,
                max_bytes: 10_000,
                max_seconds: 10,
                document_batch_size: 10,
                request_concurrency: 1,
            },
            started: Instant::now(),
            cancellation: &cancellation,
            progress: None,
        };
        sync_source_documents(&config, &store, &embedder, &source, &control, false)
            .await
            .expect("non-reconciling sensitive-root sync preserves safe-root evidence")
    };

    assert_eq!(scope.documents, 0);
    assert_eq!(scope.secret_paths_skipped, 1);
    let retained = store
        .all_chunks(Some(&source.project), Some(&source_identity))
        .expect("remaining source chunks");
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].source_id, safe_document.source_id);
    cancellation.stop();
}

#[cfg(unix)]
#[tokio::test]
async fn validate_source_cancellation_terminates_connector() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    config.connectors.timeout_seconds = 30;
    config.sources.push(SourceConfig {
        name: "slow-validation".into(),
        kind: "external".into(),
        project: "work".into(),
        max_documents: Some(1),
        max_bytes: Some(1024),
        max_duration_seconds: Some(30),
        command: vec!["sh".into(), "-c".into(), "sleep 30".into()],
        ..SourceConfig::default()
    });
    let cancellation = Cancellation::inert();
    let mut validation = Box::pin(validate_configured_source(
        &config,
        "slow-validation",
        validation_overrides(None, None, None),
        false,
        &cancellation,
    ));

    tokio::select! {
        result = &mut validation => panic!("validation completed before cancellation: {result:?}"),
        _ = tokio::time::sleep(Duration::from_millis(100)) => {
            cancellation.requested.store(true, Ordering::Release);
        }
    }
    let error = tokio::time::timeout(Duration::from_secs(2), validation)
        .await
        .expect("connector cancellation should not hang")
        .expect_err("cancelled validation must fail closed");
    assert!(format!("{error:#}").contains("cancelled"));
    cancellation.stop();

    let staging = directory.path().join("staging");
    if staging.exists() {
        assert_eq!(
            std::fs::read_dir(staging)
                .expect("staging directory")
                .count(),
            0,
            "cancelled connector artifacts must be cleaned up"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn aborted_connector_kills_descendants_and_removes_spool() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_path_buf();
    let marker = path.join("descendant-ran");
    let ready = path.join("ready");
    let config = Config {
        data_dir: path.clone(),
        ..Config::default()
    };
    // Reproduce the desktop wrapper's environment: the CLI itself is
    // process-group leader, but each connector must still own its group.
    let mut config = config;
    config
        .environment
        .insert("CORTANA_DESKTOP_PROCESS_GROUP".into(), "1".into());
    let mut source = filesystem_source("abort");
    source.kind = "external".into();
    source.command = vec![
        "sh".into(),
        "-c".into(),
        format!(
            "(sleep 1; touch '{}') & echo ready > '{}'; wait",
            marker.display(),
            ready.display()
        ),
    ];
    let task = tokio::spawn(async move {
        let cancellation = Cancellation::inert();
        let control = SourceControl {
            limits: SourceLimits {
                max_documents: 1,
                max_bytes: 1024,
                max_seconds: 30,
                document_batch_size: 1,
                request_concurrency: 1,
            },
            started: Instant::now(),
            cancellation: &cancellation,
            progress: None,
        };
        run_connector_to_spool(&config, &source, &control, None, false).await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !ready.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("connector should start");
    task.abort();
    let _ = task.await;
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(!marker.exists(), "descendant survived task abort");
    assert_eq!(std::fs::read_dir(path.join("staging")).unwrap().count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn aborting_one_desktop_connector_preserves_sibling_connector() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_path_buf();
    let aborted_marker = path.join("aborted-descendant-ran");
    let aborted_ready = path.join("aborted-ready");
    let sibling_marker = path.join("sibling-ran");
    let mut config = Config {
        data_dir: path.clone(),
        ..Config::default()
    };
    config
        .environment
        .insert("CORTANA_DESKTOP_PROCESS_GROUP".into(), "1".into());

    let mut aborted_source = filesystem_source("aborted");
    aborted_source.kind = "external".into();
    aborted_source.command = vec![
        "sh".into(),
        "-c".into(),
        format!(
            "(sleep 1; touch '{}') & touch '{}'; wait",
            aborted_marker.display(),
            aborted_ready.display()
        ),
    ];
    let mut sibling_source = filesystem_source("sibling");
    sibling_source.kind = "external".into();
    sibling_source.command = vec![
        "sh".into(),
        "-c".into(),
        format!("sleep 0.5; touch '{}'", sibling_marker.display()),
    ];

    let aborted_config = config.clone();
    let aborted = tokio::spawn(async move {
        let cancellation = Cancellation::inert();
        let control = SourceControl {
            limits: SourceLimits {
                max_documents: 1,
                max_bytes: 1024,
                max_seconds: 30,
                document_batch_size: 1,
                request_concurrency: 1,
            },
            started: Instant::now(),
            cancellation: &cancellation,
            progress: None,
        };
        run_connector_to_spool(&aborted_config, &aborted_source, &control, None, false).await
    });
    let sibling_config = config;
    let sibling = tokio::spawn(async move {
        let cancellation = Cancellation::inert();
        let control = SourceControl {
            limits: SourceLimits {
                max_documents: 1,
                max_bytes: 1024,
                max_seconds: 30,
                document_batch_size: 1,
                request_concurrency: 1,
            },
            started: Instant::now(),
            cancellation: &cancellation,
            progress: None,
        };
        run_connector_to_spool(&sibling_config, &sibling_source, &control, None, false).await
    });

    tokio::time::timeout(Duration::from_secs(3), async {
        while !aborted_ready.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("aborted connector should start");
    aborted.abort();
    let _ = aborted.await;
    let (spool, diagnostics) = tokio::time::timeout(Duration::from_secs(3), sibling)
        .await
        .expect("sibling connector should finish")
        .expect("sibling task should not panic")
        .expect("sibling connector should succeed");
    let _ = std::fs::remove_file(spool);
    let _ = std::fs::remove_file(diagnostics);
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(sibling_marker.exists(), "sibling connector was terminated");
    assert!(
        !aborted_marker.exists(),
        "aborted connector descendant survived"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn completed_connector_reaps_background_descendant() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_path_buf();
    let marker = path.join("background-descendant-ran");
    let config = Config {
        data_dir: path.clone(),
        ..Config::default()
    };
    let mut source = filesystem_source("background");
    source.kind = "external".into();
    source.command = vec![
        "sh".into(),
        "-c".into(),
        format!("(sleep 1; touch '{}') & exit 0", marker.display()),
    ];
    let cancellation = Cancellation::inert();
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 1,
            max_bytes: 1024,
            max_seconds: 30,
            document_batch_size: 1,
            request_concurrency: 1,
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };
    let (spool, diagnostics) = run_connector_to_spool(&config, &source, &control, None, false)
        .await
        .expect("connector succeeds");
    std::fs::remove_file(spool).unwrap();
    std::fs::remove_file(diagnostics).unwrap();
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(
        !marker.exists(),
        "background descendant survived connector exit"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancelled_connector_does_not_spawn_or_leave_spool_files() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    let marker = directory.path().join("spawned");
    let mut source = filesystem_source("cancelled");
    source.kind = "external".into();
    source.command = vec![
        "sh".into(),
        "-c".into(),
        format!("touch '{}'", marker.display()),
    ];
    let cancellation = Cancellation::inert();
    cancellation.requested.store(true, Ordering::Release);
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 1,
            max_bytes: 1024,
            max_seconds: 30,
            document_batch_size: 1,
            request_concurrency: 1,
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };
    assert!(
        run_connector_to_spool(&config, &source, &control, None, false)
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!marker.exists(), "cancelled connector must not run");
    let staging = directory.path().join("staging");
    assert!(!staging.exists() || std::fs::read_dir(staging).unwrap().count() == 0);
    cancellation.stop();
}

#[cfg(unix)]
#[tokio::test]
async fn expired_connector_does_not_spawn_or_leave_spool_files() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    let marker = directory.path().join("spawned");
    let mut source = filesystem_source("expired");
    source.kind = "external".into();
    source.command = vec![
        "sh".into(),
        "-c".into(),
        format!("touch '{}'", marker.display()),
    ];
    let cancellation = Cancellation::inert();
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 1,
            max_bytes: 1024,
            max_seconds: 1,
            document_batch_size: 1,
            request_concurrency: 1,
        },
        started: Instant::now() - Duration::from_secs(2),
        cancellation: &cancellation,
        progress: None,
    };
    assert!(
        run_connector_to_spool(&config, &source, &control, None, false)
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!marker.exists(), "expired connector must not run");
    let staging = directory.path().join("staging");
    assert!(!staging.exists() || std::fs::read_dir(staging).unwrap().count() == 0);
    cancellation.stop();
}

struct FailingEmbedder;

#[async_trait]
impl Embedder for FailingEmbedder {
    async fn embed(&self, _input: &[String]) -> Result<Vec<Vec<f32>>> {
        anyhow::bail!("synthetic embedding failure")
    }

    fn fingerprint(&self) -> String {
        "failing:1".into()
    }
}

struct BatchRecordingEmbedder {
    maximum: AtomicUsize,
}

struct ConcurrencyRecordingEmbedder {
    active: AtomicUsize,
    maximum: AtomicUsize,
}

struct CancellingEmbedder {
    calls: AtomicUsize,
    cancellation: Arc<AtomicBool>,
}

#[async_trait]
impl Embedder for BatchRecordingEmbedder {
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        self.maximum.fetch_max(input.len(), Ordering::SeqCst);
        Ok(input.iter().map(|_| vec![1.0]).collect())
    }

    fn fingerprint(&self) -> String {
        "recording:1".into()
    }
}

#[async_trait]
impl Embedder for ConcurrencyRecordingEmbedder {
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum.fetch_max(active, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(input.iter().map(|_| vec![1.0]).collect())
    }

    fn fingerprint(&self) -> String {
        "concurrency-recording:1".into()
    }

    fn request_concurrency(&self) -> usize {
        4
    }
}

#[async_trait]
impl Embedder for CancellingEmbedder {
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.cancellation.store(true, Ordering::Release);
        } else {
            // Keep the second request in flight long enough for the
            // cancellation watcher to interrupt the batch after the
            // first request has committed its documents.
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(input.iter().map(|_| vec![1.0]).collect())
    }

    fn fingerprint(&self) -> String {
        "cancelling:1".into()
    }

    fn request_concurrency(&self) -> usize {
        4
    }
}

#[cfg(unix)]
#[test]
fn connector_spools_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("private.jsonl");
    drop(private_file(&path).expect("private spool"));

    let mode = std::fs::metadata(path)
        .expect("spool metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn stale_connector_spools_are_removed_without_touching_other_files() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let staging = directory.path().join("staging");
    std::fs::create_dir(&staging).expect("staging directory");
    std::fs::write(staging.join("connector-old.jsonl"), "private").expect("stale spool");
    std::fs::write(staging.join("connector-old.stderr"), "diagnostic").expect("stale diagnostics");
    std::fs::write(staging.join("retain.txt"), "unrelated").expect("retained file");

    assert_eq!(
        cleanup_connector_spools(directory.path()).expect("cleanup"),
        2
    );
    assert!(staging.join("retain.txt").is_file());
    assert_eq!(
        cleanup_connector_spools(directory.path()).expect("repeat cleanup"),
        0
    );
}

#[cfg(unix)]
#[test]
fn connector_staging_rejects_symlinked_directories() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().expect("temporary directory");
    let external = directory.path().join("external");
    std::fs::create_dir(&external).expect("external staging");
    symlink(&external, directory.path().join("staging")).expect("staging symlink");

    let error = cleanup_connector_spools(directory.path())
        .expect_err("connector staging symlink must fail");
    assert!(
        error
            .to_string()
            .contains("symlinked connector staging path")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn connector_polling_does_not_block_other_async_tasks() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    config.connectors.timeout_seconds = 2;
    let source = SourceConfig {
        name: "slow-external".into(),
        kind: "external".into(),
        project: "work".into(),
        max_documents: Some(1),
        max_bytes: Some(1024),
        max_duration_seconds: Some(2),
        command: vec!["sh".into(), "-c".into(), "sleep 0.2; printf done".into()],
        ..SourceConfig::default()
    };
    let cancellation = Cancellation::inert();
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 1,
            max_bytes: 1024,
            max_seconds: 2,
            document_batch_size: 1,
            request_concurrency: 1,
        },
        started: std::time::Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };
    let ticks = Arc::new(AtomicUsize::new(0));
    let tick_counter = Arc::clone(&ticks);
    let heartbeat = tokio::spawn(async move {
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            tick_counter.fetch_add(1, Ordering::SeqCst);
        }
    });

    let result = run_connector_to_spool(&config, &source, &control, None, false).await;
    heartbeat.abort();
    cancellation.stop();

    let (spool, diagnostics) = result.expect("connector should finish");
    let _ = std::fs::remove_file(spool);
    let _ = std::fs::remove_file(diagnostics);
    assert!(
        ticks.load(Ordering::SeqCst) > 0,
        "connector polling blocked the Tokio runtime"
    );
}

#[tokio::test]
async fn ingestion_redacts_before_storing_documents_chunks_and_code_indexes() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let embedder = BatchRecordingEmbedder {
        maximum: AtomicUsize::new(0),
    };
    let token = format!("ghp_{}", "T".repeat(36));
    let high_entropy_fixture = ["K9vT2mR8xP", "5qW1zA6nC3"].concat();
    let high_entropy = high_entropy_fixture.as_str();
    let document = Document {
        source: "repo".into(),
        source_id: "repo-1:src/lib.rs".into(),
        title: format!("Release {token}"),
        content: format!("/// token: {token}\npub fn safe_start() {{}}\n"),
        uri: Some(format!("https://example.test/{token}")),
        updated_at: Utc::now(),
        project: "work".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({
            "code": {
                "repository_id": "repo-1",
                "revision": "main",
                "description": token,
            },
            "credentials": {"api_key": high_entropy},
        }),
    };
    store
        .upsert(
            &document,
            &[(format!("old indexed chunk {token}"), vec![1.0])],
        )
        .expect("seed the previously indexed secret version");
    store
        .cache_embedding("recording:1", &token, &[1.0])
        .expect("cache the prior secret vector");
    store
        .cache_query("old-secret-query", &format!("{{\"text\":\"{token}\"}}"), 10)
        .expect("cache a response containing the prior secret");
    let cancellation = Cancellation::inert();
    let run = store
        .begin_sync("repo", "work", 10, 10_000, 30)
        .expect("begin sync");
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 10,
            max_bytes: 10_000,
            max_seconds: 30,
            document_batch_size: 10,
            request_concurrency: 1,
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: Some(SyncProgress {
            store: store.clone(),
            run_id: run.clone(),
        }),
    };

    ingest_documents_controlled(
        &store,
        &embedder,
        vec![document],
        "repo",
        cortana::config::SecretPolicy::Redact,
        &control,
    )
    .await
    .expect("redacted ingestion");
    store
        .finish_sync(&run, SyncRunStatus::Succeeded, Some(1), Some(100), Some(0))
        .expect("finish sync");

    let stored = store
        .code_document_by_source_id_scoped("repo-1:src/lib.rs", Some("work"), &["*".into()])
        .expect("load redacted document")
        .expect("document remains indexed");
    assert!(!stored.content.contains(&token));
    assert!(!stored.title.contains(&token));
    assert!(!stored.uri.as_deref().unwrap_or_default().contains(&token));
    assert!(!stored.metadata.to_string().contains(&token));
    assert!(!stored.metadata.to_string().contains(high_entropy));

    let chunks = store
        .all_chunks(Some("work"), Some("repo"))
        .expect("stored chunks");
    assert!(!chunks.is_empty());
    assert!(chunks.iter().all(|chunk| {
        !chunk.content.contains(&token)
            && !chunk.title.contains(&token)
            && !chunk.uri.as_deref().unwrap_or_default().contains(&token)
            && !chunk.metadata.to_string().contains(&token)
            && !chunk.metadata.to_string().contains(high_entropy)
    }));
    assert!(
        store
            .search_code_symbols(
                &token,
                Some("work"),
                Some("repo"),
                &cortana::code_intelligence::CodeSymbolFilters::default(),
                &["*".into()],
                10,
            )
            .expect("search sanitized code index")
            .is_empty()
    );
    assert_eq!(
        store
            .cached_query("old-secret-query", 10)
            .expect("cached query after cleanup"),
        None
    );
    let stats = store.stats().expect("sync stats");
    assert_eq!(stats.embedding_cache_entries, 0);
    assert_eq!(stats.sync_runs[0].secret_documents_redacted, 1);
    assert_eq!(stats.sync_runs[0].secret_documents_skipped, 0);
    let audit = store.audit_events(10).expect("secret scan audit");
    let serialized_audit = serde_json::to_string(&audit).expect("serialize audit");
    assert!(!serialized_audit.contains(&token));
    assert!(!serialized_audit.contains(high_entropy));
    assert!(audit.iter().any(|event| {
        event.action == "ingestion.secret_scan"
            && event.outcome == "redacted"
            && event.result_count == Some(1)
    }));
    cancellation.stop();
}

#[cfg(unix)]
#[tokio::test]
async fn python_connector_output_is_normalized_then_scanned_before_indexing() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().join("data"),
        ..Config::default()
    };
    let store = Store::open(&config.data_dir.join("store.sqlite3")).expect("store");
    let embedder = BatchRecordingEmbedder {
        maximum: AtomicUsize::new(0),
    };
    let token = format!("ghp_{}", "P".repeat(36));
    let document = Document {
        source: token.clone(),
        source_id: "repo-1:src/python.py".into(),
        title: format!("Python connector {token}"),
        content: format!("# {token}\ndef safe_value():\n    return 1\n"),
        uri: Some(format!("https://example.test/{token}")),
        updated_at: Utc::now(),
        project: token.clone(),
        acl: Vec::new(),
        metadata: serde_json::json!({
            "code": {
                "repository_id": "repo-1",
                "revision": "main",
                "description": token,
            },
        }),
    };
    let input = directory.path().join("python-document.json");
    std::fs::write(
        &input,
        serde_json::to_string(&document).expect("serialize document"),
    )
    .expect("write connector fixture");
    let python = "import json, pathlib, sys; print(json.dumps(json.loads(pathlib.Path(sys.argv[1]).read_text())))";
    let mut source = filesystem_source("python-fixture");
    source.kind = "external".into();
    source.root = None;
    source.source = Some("python-repo".into());
    source.command = vec![
        "python3".into(),
        "-c".into(),
        python.into(),
        input.display().to_string(),
    ];
    source.secret_policy = cortana::config::SecretPolicy::Redact;
    config.sources.push(source.clone());

    let cancellation = Cancellation::inert();
    let run = store
        .begin_sync("python-repo", "work", 10, 10_000, 30)
        .expect("begin sync");
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 10,
            max_bytes: 10_000,
            max_seconds: 30,
            document_batch_size: 10,
            request_concurrency: 1,
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: Some(SyncProgress {
            store: store.clone(),
            run_id: run.clone(),
        }),
    };
    let scope = sync_source_documents(&config, &store, &embedder, &source, &control, false)
        .await
        .expect("scan normalized Python connector document");
    store
        .finish_sync(
            &run,
            SyncRunStatus::Succeeded,
            Some(scope.documents),
            Some(scope.bytes),
            Some(0),
        )
        .expect("finish sync");

    let stored = store
        .code_document_by_source_id_scoped("repo-1:src/python.py", Some("work"), &["*".into()])
        .expect("load normalized Python document")
        .expect("document remains indexed");
    assert_eq!(stored.source, "python-repo");
    assert_eq!(stored.project, "work");
    assert!(!stored.content.contains(&token));
    assert!(!stored.title.contains(&token));
    assert!(!stored.uri.as_deref().unwrap_or_default().contains(&token));
    assert!(!stored.metadata.to_string().contains(&token));
    assert!(stored.metadata.to_string().contains("[REDACTED]"));
    assert_eq!(
        store.stats().expect("sync stats").sync_runs[0].secret_documents_redacted,
        1
    );
    assert!(
        store
            .search_code_symbols(
                &token,
                Some("work"),
                Some("python-repo"),
                &cortana::code_intelligence::CodeSymbolFilters::default(),
                &["*".into()],
                10,
            )
            .expect("search sanitized Python code index")
            .is_empty()
    );
    cancellation.stop();
}

#[tokio::test]
async fn redacted_ingestion_drops_legacy_secret_before_embedding_can_fail() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let token = format!("ghp_{}", "F".repeat(36));
    let document = Document {
        source: "repo".into(),
        source_id: "repo-1:src/legacy.rs".into(),
        title: "Legacy source".into(),
        content: format!("/// {token}\npub fn legacy() {{}}\n"),
        uri: None,
        updated_at: Utc::now(),
        project: "work".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({"code": {"repository_id": "repo-1"}}),
    };
    store
        .upsert(
            &document,
            &[(format!("old secret chunk {token}"), vec![1.0])],
        )
        .expect("seed legacy secret evidence");
    store
        .cache_embedding("failing:1", &token, &[1.0])
        .expect("cache legacy secret vector");
    store
        .cache_query("legacy-secret-query", &token, 10)
        .expect("cache response containing legacy secret");

    let cancellation = Cancellation::inert();
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 10,
            max_bytes: 10_000,
            max_seconds: 30,
            document_batch_size: 10,
            request_concurrency: 1,
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };
    let error = ingest_documents_controlled(
        &store,
        &FailingEmbedder,
        vec![document.clone()],
        "repo",
        cortana::config::SecretPolicy::Redact,
        &control,
    )
    .await
    .expect_err("synthetic embedding failure");
    assert!(error.to_string().contains("synthetic embedding failure"));
    assert!(
        store
            .code_document_by_source_id_scoped(&document.source_id, Some("work"), &["*".into()],)
            .expect("load legacy document")
            .is_none()
    );
    assert!(
        store
            .all_chunks(Some("work"), Some("repo"))
            .expect("remaining chunks")
            .is_empty()
    );
    assert_eq!(
        store
            .cached_query("legacy-secret-query", 10)
            .expect("cached query after cleanup"),
        None
    );
    assert_eq!(
        store.stats().expect("cache stats").embedding_cache_entries,
        0
    );
    let audit = serde_json::to_string(&store.audit_events(10).expect("scan audit"))
        .expect("serialize audit");
    assert!(!audit.contains(&token));
    cancellation.stop();
}

#[tokio::test]
async fn an_unchanged_redacted_document_stays_indexed_while_the_provider_is_down() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let document = Document {
        source: "repo".into(),
        source_id: "notes/setup.md".into(),
        title: "Setup".into(),
        content: format!("The build token is ghp_{}", "U".repeat(36)),
        uri: None,
        updated_at: Utc::now(),
        project: "work".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({}),
    };
    ingest_documents(
        &store,
        &BatchRecordingEmbedder {
            maximum: AtomicUsize::new(0),
        },
        vec![document.clone()],
    )
    .await
    .expect("first sync");
    store
        .cache_embedding("recording:1", "an unrelated passage", &[1.0])
        .expect("cache an unrelated vector");
    let before = store.stats().expect("stats");

    ingest_documents(&store, &FailingEmbedder, vec![document])
        .await
        .expect("nothing changed, so nothing needs embedding");

    let after = store.stats().expect("stats");
    assert_eq!(after.documents, 1);
    assert_eq!(
        after.embedding_cache_entries,
        before.embedding_cache_entries
    );
}

#[tokio::test]
async fn skip_policy_removes_legacy_secret_identity_and_records_safe_counts() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let token = format!("ghp_{}", "S".repeat(36));
    let document = Document {
        source: "repo".into(),
        source_id: "repo-1:src/skip.rs".into(),
        title: "Old source".into(),
        content: format!("old content {token}"),
        uri: None,
        updated_at: Utc::now(),
        project: "work".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({"code": {"repository_id": "repo-1"}}),
    };
    store
        .upsert(
            &document,
            &[(format!("old secret chunk {token}"), vec![1.0])],
        )
        .expect("seed legacy secret document");
    store
        .cache_embedding("recording:1", &token, &[1.0])
        .expect("cache prior secret vector");
    store
        .cache_query("skip-secret-query", &token, 10)
        .expect("cache prior secret response");

    let cancellation = Cancellation::inert();
    let run = store
        .begin_sync("repo", "new-work", 10, 10_000, 30)
        .expect("begin sync");
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 10,
            max_bytes: 10_000,
            max_seconds: 30,
            document_batch_size: 10,
            request_concurrency: 1,
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: Some(SyncProgress {
            store: store.clone(),
            run_id: run.clone(),
        }),
    };

    ingest_documents_controlled(
        &store,
        &BatchRecordingEmbedder {
            maximum: AtomicUsize::new(0),
        },
        vec![Document {
            project: "new-work".into(),
            ..document.clone()
        }],
        "repo",
        cortana::config::SecretPolicy::Skip,
        &control,
    )
    .await
    .expect("skip unsafe document");
    store
        .finish_sync(&run, SyncRunStatus::Succeeded, Some(1), Some(100), Some(0))
        .expect("finish sync");

    assert!(
        store
            .code_document_by_source_id_scoped(&document.source_id, None, &["*".into()],)
            .expect("load skipped document")
            .is_none()
    );
    assert!(
        store
            .all_chunks(None, None)
            .expect("remaining chunks")
            .is_empty()
    );
    assert_eq!(
        store
            .cached_query("skip-secret-query", 10)
            .expect("cached query after cleanup"),
        None
    );
    let stats = store.stats().expect("sync stats");
    assert_eq!(stats.sync_runs[0].secret_documents_redacted, 0);
    assert_eq!(stats.sync_runs[0].secret_documents_skipped, 1);
    assert_eq!(stats.embedding_cache_entries, 0);
    let audit = serde_json::to_string(&store.audit_events(10).expect("scan audit"))
        .expect("serialize audit");
    assert!(!audit.contains(&token));
    assert!(audit.contains("\"outcome\":\"skipped\""));
    cancellation.stop();
}

#[test]
fn preembedded_import_skips_secret_chunk_vectors_without_reconciling_other_docs() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let token = format!("glpat-{}", "L".repeat(24));
    let prior = Document {
        source: "repo".into(),
        source_id: "repo-1:src/import.rs".into(),
        title: "Prior evidence".into(),
        content: format!("old vector-derived secret {token}"),
        uri: None,
        updated_at: Utc::now(),
        project: "work".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({"code": {"repository_id": "repo-1"}}),
    };
    store
        .upsert(&prior, &[(format!("old chunk {token}"), vec![1.0])])
        .expect("seed prior secret document");
    let unrelated = Document {
        source: "repo".into(),
        source_id: "repo-1:src/safe.rs".into(),
        title: "Safe evidence".into(),
        content: "safe unrelated source".into(),
        uri: None,
        updated_at: Utc::now(),
        project: "work".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({"code": {"repository_id": "repo-1"}}),
    };
    store
        .upsert(&unrelated, &[(unrelated.content.clone(), vec![1.0])])
        .expect("seed unrelated safe document");

    let incoming = Document {
        source: prior.source.clone(),
        source_id: prior.source_id.clone(),
        title: "Safe source header".into(),
        content: "safe canonical body".into(),
        uri: None,
        updated_at: Utc::now(),
        project: "new-work".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({}),
    };
    let record = serde_json::json!({
        "type": "document",
        "embedding_fingerprint": "recording:1",
        "document": incoming,
        "chunks": [{"content": format!("unsafe imported chunk {token}"), "embedding": [1.0]}],
    });
    let complete = serde_json::json!({"type": "complete", "records": 1});
    let input = directory.path().join("embedded.jsonl");
    std::fs::write(&input, format!("{}\n{}\n", record, complete))
        .expect("write synthetic embedded import");

    import_embeddings(
        &store,
        &BatchRecordingEmbedder {
            maximum: AtomicUsize::new(0),
        },
        input.to_str().expect("UTF-8 input path"),
        1,
        100,
        true,
    )
    .expect("skip unsafe pre-embedded vector");

    assert!(
        store
            .code_document_by_source_id_scoped(&prior.source_id, None, &["*".into()])
            .expect("load skipped document")
            .is_none()
    );
    assert!(
        store
            .all_chunks(None, None)
            .expect("remaining chunks")
            .iter()
            .all(|chunk| chunk.source_id != prior.source_id)
    );
    assert!(
        store
            .code_document_by_source_id_scoped(&unrelated.source_id, Some("work"), &["*".into()])
            .expect("load unrelated document")
            .is_some()
    );
    let audit = serde_json::to_string(&store.audit_events(10).expect("scan audit"))
        .expect("serialize audit");
    assert!(!audit.contains(&token));
    assert!(audit.contains("\"outcome\":\"skipped\""));
}

#[tokio::test]
async fn oversized_documents_respect_embedding_provider_batch_bound() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let embedder = BatchRecordingEmbedder {
        maximum: AtomicUsize::new(0),
    };
    let document = Document {
        source: "test".into(),
        source_id: "large".into(),
        title: "Large".into(),
        content: "large document content\n".repeat(2_000),
        uri: None,
        updated_at: Utc::now(),
        project: "test".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({}),
    };

    ingest_documents(&store, &embedder, vec![document])
        .await
        .expect("ingest");

    assert_eq!(embedder.maximum.load(Ordering::SeqCst), 8);
}

#[tokio::test]
async fn empty_documents_commit_without_an_embedding_request() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let embedder = BatchRecordingEmbedder {
        maximum: AtomicUsize::new(0),
    };
    let document = Document {
        source: "test".into(),
        source_id: "empty".into(),
        title: "Empty".into(),
        content: String::new(),
        uri: None,
        updated_at: Utc::now(),
        project: "test".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({}),
    };

    ingest_documents(&store, &embedder, vec![document])
        .await
        .expect("ingest");

    assert_eq!(store.stats().expect("stats").documents, 1);
    assert_eq!(embedder.maximum.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ingestion_uses_bounded_embedding_request_concurrency() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let embedder = ConcurrencyRecordingEmbedder {
        active: AtomicUsize::new(0),
        maximum: AtomicUsize::new(0),
    };
    let document = Document {
        source: "test".into(),
        source_id: "concurrent".into(),
        title: "Concurrent".into(),
        content: "concurrent embedding content\n".repeat(2_000),
        uri: None,
        updated_at: Utc::now(),
        project: "test".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({}),
    };

    ingest_documents(&store, &embedder, vec![document])
        .await
        .expect("ingest");

    assert_eq!(embedder.maximum.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn interrupted_embedding_batch_preserves_committed_prefix_for_resume() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let cancellation = Cancellation::inert();
    let embedder = CancellingEmbedder {
        calls: AtomicUsize::new(0),
        cancellation: Arc::clone(&cancellation.requested),
    };
    let documents = (0..10)
        .map(|index| Document {
            source: "test".into(),
            source_id: format!("resume-{index}"),
            title: format!("Resume {index}"),
            content: format!("resume document {index}"),
            uri: None,
            updated_at: Utc::now(),
            project: "test".into(),
            acl: Vec::new(),
            metadata: serde_json::json!({}),
        })
        .map(|document| {
            let chunks = chunk_document(&document);
            (document, chunks)
        })
        .collect::<Vec<_>>();
    let mut pending = documents;
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: 10,
            max_bytes: 10_000,
            max_seconds: 30,
            document_batch_size: 16,
            request_concurrency: 4,
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };
    let mut changed = 0;
    let mut unchanged = 0;

    let result = flush_ingest_batch(
        &store,
        &embedder,
        &mut pending,
        &mut changed,
        &mut unchanged,
        "test",
        &control,
    )
    .await;
    cancellation.stop();

    assert!(result.is_err(), "cancellation should interrupt the batch");
    assert_eq!(changed, 8, "the completed request should be durable");
    assert_eq!(
        pending.len(),
        2,
        "only the unfinished tail should be retried"
    );
    assert_eq!(store.stats().expect("stats").documents, 8);
}

#[test]
fn sync_lock_prevents_overlapping_processes_and_recovers_on_drop() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("sync.lock");
    let first = SyncLock::acquire(&path).expect("first lock");

    assert!(SyncLock::acquire(&path).is_err());
    drop(first);
    SyncLock::acquire(&path).expect("lock after release");
}

#[test]
fn identity_fleet_and_bundle_commands_share_the_restore_lock() {
    let commands = [
        Command::Identity {
            action: IdentityAction::Show,
        },
        Command::Fleet {
            action: FleetAction::Verify {
                token_file: std::path::PathBuf::from("grant.json"),
            },
        },
        Command::SyncBundle {
            action: SyncBundleAction::Status,
        },
    ];
    for command in commands {
        assert!(
            command_requires_sync_lock(Some(&command)),
            "{command:?} must serialize with restore"
        );
    }
}

#[cfg(unix)]
#[test]
fn sync_lock_rejects_symlinked_paths() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().expect("temporary directory");
    let target = directory.path().join("outside.lock");
    let link = directory.path().join("sync.lock");
    std::fs::write(&target, b"not a lock").expect("target lock");
    symlink(&target, &link).expect("lock symlink");

    let error = SyncLock::acquire(&link)
        .err()
        .expect("sync lock must not follow a symlink");
    assert!(error.to_string().contains("sync lock"));
}

#[test]
fn context_command_parses_scopes_and_explicit_bounds() {
    let cli = Cli::try_parse_from([
        "cortana",
        "context",
        "how do releases work?",
        "--project",
        "engineering",
        "--source",
        "runbooks",
        "--limit",
        "5",
        "--max-tokens",
        "4096",
    ])
    .expect("context command");
    match cli.command {
        Some(Command::Context {
            query,
            project,
            source,
            limit,
            max_tokens,
        }) => {
            assert_eq!(query, "how do releases work?");
            assert_eq!(project.as_deref(), Some("engineering"));
            assert_eq!(source.as_deref(), Some("runbooks"));
            assert_eq!(limit, 5);
            assert_eq!(max_tokens, Some(4096));
        }
        _ => panic!("expected the context subcommand"),
    }
}

#[test]
fn context_command_applies_contract_defaults() {
    let cli = Cli::try_parse_from(["cortana", "context", "releases"]).expect("context command");
    match cli.command {
        Some(Command::Context {
            query,
            project,
            source,
            limit,
            max_tokens,
        }) => {
            assert_eq!(query, "releases");
            assert_eq!(project, None);
            assert_eq!(source, None);
            assert_eq!(limit, DEFAULT_CONTEXT_LIMIT);
            assert_eq!(max_tokens, None);
        }
        _ => panic!("expected the context subcommand"),
    }
}

#[test]
fn context_command_rejects_out_of_contract_bounds() {
    for limit in ["0", "51"] {
        let error = Cli::try_parse_from(["cortana", "context", "query", "--limit", limit])
            .expect_err("out-of-range limit");
        assert!(error.to_string().contains("is not in 1..=50"));
    }
    for tokens in ["255", "64001"] {
        let error = Cli::try_parse_from(["cortana", "context", "query", "--max-tokens", tokens])
            .expect_err("out-of-range max tokens");
        assert!(error.to_string().contains("is not in 256..=64000"));
    }
}

#[test]
fn migrate_embedding_command_parses_exact_source_and_confirmation() {
    let cli = Cli::try_parse_from([
        "cortana",
        "migrate-embedding",
        "--from",
        "legacy:model:16",
        "--force",
    ])
    .expect("embedding migration command");
    match cli.command {
        Some(Command::MigrateEmbedding { from, force }) => {
            assert_eq!(from, "legacy:model:16");
            assert!(force);
        }
        _ => panic!("expected the migrate-embedding subcommand"),
    }
}

#[test]
fn rebuild_embeddings_command_requires_exact_source_and_confirmation() {
    let cli = Cli::try_parse_from([
        "cortana",
        "rebuild-embeddings",
        "--from",
        "legacy:model:16",
        "--force",
    ])
    .expect("embedding rebuild command");
    match cli.command {
        Some(Command::RebuildEmbeddings { from, force }) => {
            assert_eq!(from, "legacy:model:16");
            assert!(force);
        }
        _ => panic!("expected the rebuild-embeddings subcommand"),
    }
}

#[tokio::test]
async fn context_bundle_output_is_stable_cited_json() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
    store
        .ensure_fingerprint(&embedder.fingerprint())
        .expect("fingerprint");
    let content = "Deploy after validation.".to_string();
    let vector = embedder
        .embed(std::slice::from_ref(&content))
        .await
        .expect("embedding")
        .remove(0);
    store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "runbook".into(),
                title: "Release runbook".into(),
                content: content.clone(),
                uri: Some("file:///runbook.md".into()),
                updated_at: Utc::now(),
                project: "engineering".into(),
                acl: Vec::new(),
                metadata: serde_json::json!({}),
            },
            &[(content, vector)],
        )
        .expect("upsert");
    store
        .remember(&MemoryInput {
            kind: "procedural".into(),
            project: "engineering".into(),
            title: "Deploy preference".into(),
            content: "Always deploy after validation.".into(),
            source: "agent".into(),
            source_id: String::new(),
            dedupe_key: Some("test:deploy-preference".into()),
            confidence: 0.9,
            importance: 0.8,
            acl: Vec::new(),
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("remember");

    let bundle = context_bundle(
        &store,
        &embedder,
        "deploy",
        Some("engineering"),
        None,
        10,
        2_000,
        cortana::retrieval::RetrievalTuning::default(),
        None,
    )
    .await
    .expect("context bundle");
    assert!(bundle.context.contains("### [1] Evidence"));
    assert!(bundle.context.contains("Title: Release runbook"));
    assert!(
        bundle
            .context
            .contains("source evidence for factual claims")
    );
    assert_eq!(bundle.evidence.len(), 1);
    assert_eq!(bundle.memories.len(), 1);
    assert_eq!(bundle.metrics.memories_included, 1);
    assert_eq!(bundle.metrics.retrieved, 1);
    assert_eq!(bundle.metrics.included, 1);
    assert_eq!(bundle.metrics.omitted, 0);
    assert_eq!(bundle.metrics.max_tokens, 2_000);

    let json = serde_json::to_string_pretty(&bundle).expect("serialized bundle");
    for field in [
        "\"query\"",
        "\"context\"",
        "\"evidence\"",
        "\"metrics\"",
        "\"estimated_tokens\"",
        "\"max_tokens\"",
    ] {
        assert!(json.contains(field), "missing {field} in {json}");
    }
    assert!(json.contains("### [1] Evidence"));
    assert!(json.contains("Title: Release runbook"));
}

#[test]
fn piped_logs_have_no_colour_codes() {
    if std::env::var_os("CORTANA_TEST_PIPED_LOG").is_some() {
        crate::init_tracing();
        tracing::warn!("a plain line");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "cli::tests::piped_logs_have_no_colour_codes"])
        .env("CORTANA_TEST_PIPED_LOG", "1")
        .env("RUST_LOG", "warn")
        .env_remove("NO_COLOR")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(log.contains("a plain line"), "{log}");
    assert!(!log.contains('\u{1b}'), "{log:?}");
}

#[test]
fn candidate_commands_return_the_newest_rows_up_to_the_requested_limit() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    let store = Store::open(&config.database_path()).expect("store");
    let run = |arguments: &[&str]| {
        let cli = Cli::try_parse_from(
            ["cortana", "memory", "candidate"]
                .iter()
                .chain(arguments)
                .copied(),
        )
        .expect("arguments");
        let Some(Command::Memory { action }) = cli.command else {
            panic!("memory command");
        };
        manage_memory(&config, &store, &action)
    };
    let expires = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    for index in ["1", "2", "3"] {
        run(&[
            "propose",
            "--observation-kind=evidence-backed",
            "--content-type=semantic",
            "--retention-tier=working",
            "--scope=workspace",
            "--project=work",
            "--title=Candidate",
            "--content=Review this candidate",
            "--source=test",
            "--source-id",
            index,
            "--confidence=0.8",
            "--importance=0.5",
            "--provenance={}",
            "--expires-at",
            &expires,
        ])
        .expect("propose");
    }
    for (arguments, rows) in [
        (vec!["list", "--limit=2"], 2),
        (vec!["export", "--limit=2"], 2),
        (vec!["list"], 3),
        (vec!["export"], 3),
    ] {
        run(&arguments).expect("candidates");
        let audit = store.audit_events(1).expect("audit");
        assert_eq!(audit[0].result_count, Some(rows), "{arguments:?}");
    }
}

#[test]
fn local_memory_commands_record_metadata_only_audit_events() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    config.auth.audit_max_events = 10;
    let store = Store::open(&config.database_path()).expect("store");
    manage_memory(
        &config,
        &store,
        &MemoryAction::Remember {
            kind: "preference".into(),
            content_type: None,
            retention_tier: None,
            scope: None,
            project: "work".into(),
            title: "Release style".into(),
            content: "Prefer concise notes.".into(),
            source: "agent".into(),
            source_id: String::new(),
            dedupe_key: Some("test:release-style".into()),
            confidence: None,
            importance: None,
            acl: Vec::new(),
            provenance: None,
            supersedes_id: None,
            valid_until: None,
        },
    )
    .expect("remember command");
    let id = store
        .recall_memories("concise notes", Some("work"), None, 1, &["*".into()])
        .expect("recall")
        .pop()
        .expect("memory")
        .memory
        .id;
    manage_memory(
        &config,
        &store,
        &MemoryAction::Recall {
            query: "concise notes".into(),
            project: Some("work".into()),
            kind: None,
            content_type: None,
            retention_tier: None,
            scope: None,
            limit: 1,
        },
    )
    .expect("recall command");
    manage_memory(&config, &store, &MemoryAction::Forget { id: id.clone() })
        .expect("forget command");
    // A repeat is idempotent; an unknown id is still an error.
    manage_memory(&config, &store, &MemoryAction::Forget { id }).expect("repeated forget");
    assert!(
        manage_memory(
            &config,
            &store,
            &MemoryAction::Forget {
                id: "no-such-memory".into()
            }
        )
        .is_err()
    );
    let audit = store.audit_events(10).expect("audit");
    assert_eq!(audit.len(), 5);
    assert_eq!(audit[0].outcome, "not_found");
    assert_eq!(audit[1].action, "local-cli/memory/forget");
    assert_eq!(audit[1].outcome, "already_forgotten");
    assert_eq!(audit[2].action, "local-cli/memory/forget");
    assert_eq!(audit[2].outcome, "succeeded");
    assert_eq!(audit[3].action, "local-cli/memory/recall");
    assert_eq!(audit[4].action, "local-cli/memory/remember");
    assert_eq!(audit[4].project.as_deref(), Some("work"));
    assert_eq!(audit[4].source.as_deref(), Some("agent"));
}

#[test]
fn addon_parent_guard_takes_only_a_plain_pid_above_one() {
    assert_eq!(super::addon_parent_pid(Some("4242")), Some(4242));
    for refused in [
        None,
        Some(""),
        Some("1"),
        Some("0"),
        Some("-5"),
        Some(" 42"),
        Some("4x"),
    ] {
        assert_eq!(super::addon_parent_pid(refused), None, "{refused:?}");
    }
    assert_eq!(super::addon_parent_pid(Some("99999999999")), None);
}

#[tokio::test]
async fn doctor_probes_the_store_without_loading_the_corpus() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("cortana.sqlite3")).expect("store");
    let embedder = DeterministicEmbedder::new(16);
    super::doctor(&store, &embedder).await.expect("healthy");
}

/// Answers until it is switched off, like a provider that is stopped later.
struct StoppableEmbedder(AtomicBool);

#[async_trait]
impl Embedder for StoppableEmbedder {
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        anyhow::ensure!(!self.0.load(Ordering::SeqCst), "connection refused");
        DeterministicEmbedder::new(16).embed(input).await
    }

    fn fingerprint(&self) -> String {
        "stoppable".into()
    }
}

#[tokio::test]
async fn doctor_asks_the_provider_instead_of_the_embedding_cache() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("cortana.sqlite3")).expect("store");
    let provider = Arc::new(StoppableEmbedder(AtomicBool::new(false)));
    let embedder = cortana::embed::CachedEmbedder::new(store.clone(), provider.clone());
    super::doctor(&store, &embedder).await.expect("healthy");

    provider.0.store(true, Ordering::SeqCst);
    let error = super::doctor(&store, &embedder)
        .await
        .expect_err("a stopped provider is not healthy");
    assert!(
        format!("{error:#}").contains("connection refused"),
        "{error:#}"
    );
}

#[test]
fn a_config_named_without_a_directory_keeps_its_place() {
    let cli = Cli::try_parse_from(["cortana", "--config", "config.toml", "doctor"]).expect("cli");
    assert_eq!(
        cli.config,
        Some(
            std::env::current_dir()
                .expect("working directory")
                .join("config.toml")
        )
    );
}

#[tokio::test]
async fn ingested_documents_without_a_project_go_to_the_default_one() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let input = directory.path().join("documents.jsonl");
    std::fs::write(
        &input,
        r#"{"source":"loose","source_id":"1","title":"Loose","content":"A loose note."}"#,
    )
    .expect("documents");
    ingest(
        &store,
        &DeterministicEmbedder::new(8),
        input.to_str().expect("path"),
    )
    .await
    .expect("ingest");
    assert_eq!(
        store
            .source_evidence_counts("loose", "default")
            .expect("counts"),
        (1, 1)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_pull_keeps_going_past_a_bad_bundle_and_leaves_it_on_the_relay() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("cortana.sqlite3")).expect("store");
    let identity = cortana::device_identity::initialize(&store, "laptop", 1_000).expect("identity");
    let self_device = store
        .sync_self_device()
        .expect("self device")
        .expect("initialized device");
    let relay =
        cortana::relay::RelayServer::open(&directory.path().join("relay"), None).expect("relay");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let relay_url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { relay.serve(listener).await });
    for payload in [
        b"not a sealed bundle".as_slice(),
        b"also garbage".as_slice(),
    ] {
        cortana::relay::push_bundle(&relay_url, &self_device, None, payload)
            .await
            .expect("push");
    }
    let recovery_env = "CORTANA_TEST_PULL_RECOVERY_KEY";
    // SAFETY: the variable name is unique to this test and only read below.
    unsafe {
        std::env::set_var(recovery_env, identity.recovery_key.expose());
    }

    let error = super::manage_sync(
        &Config::default(),
        &store,
        &SyncBundleAction::Pull {
            relay_url: relay_url.clone(),
            recovery_key_env: recovery_env.into(),
            token_env: "CORTANA_TEST_PULL_NO_TOKEN".into(),
        },
    )
    .await
    .expect_err("bad bundles are reported");
    assert!(
        error
            .to_string()
            .contains("2 of 2 bundles left on the relay"),
        "{error:#}"
    );
    let remaining = cortana::relay::list_remote_bundles(&relay_url, &self_device, None)
        .await
        .expect("list");
    assert_eq!(remaining.len(), 2);
}

#[test]
fn destructive_tenant_and_team_commands_require_a_typed_confirmation() {
    for arguments in [
        vec![
            "cortana",
            "tenant",
            "purge",
            "--registry",
            "r",
            "--tenant-id",
            "acme",
        ],
        vec![
            "cortana",
            "team",
            "delete",
            "--registry",
            "r",
            "--workspace-id",
            "w",
            "--actor",
            "a",
        ],
    ] {
        assert!(
            Cli::try_parse_from(&arguments).is_err(),
            "{arguments:?} must require --confirm"
        );
        let mut confirmed = arguments.clone();
        confirmed.extend(["--confirm", "typed"]);
        Cli::try_parse_from(&confirmed).expect("confirmation accepted by the parser");
    }

    // The typed value, not the target ID, is what the control plane checks.
    let directory = tempfile::tempdir().expect("temporary directory");
    let registry = directory.path().join("tenants");
    let cli = Cli::try_parse_from([
        "cortana",
        "tenant",
        "purge",
        "--registry",
        registry.to_str().expect("utf-8 path"),
        "--tenant-id",
        "acme",
        "--confirm",
        "acne",
    ])
    .expect("parse");
    let Some(Command::Tenant { action }) = cli.command else {
        panic!("tenant command");
    };
    let error = super::manage_tenant(&action).expect_err("mismatched confirmation");
    assert!(format!("{error:#}").contains("confirmation"), "{error:#}");
}

#[test]
fn model_commands_require_one_explicit_catalog_source() {
    Cli::try_parse_from(["cortana", "models", "--release-catalog", "list"])
        .expect("the current signed release catalog can be selected");
    Cli::try_parse_from(["cortana", "models", "--catalog", "synthetic.json", "list"])
        .expect("a local signed catalog remains supported");
    assert!(Cli::try_parse_from(["cortana", "models", "list"]).is_err());
    assert!(
        Cli::try_parse_from([
            "cortana",
            "models",
            "--release-catalog",
            "--catalog",
            "synthetic.json",
            "list",
        ])
        .is_err()
    );
}

#[test]
fn model_setup_plan_requires_a_destination_and_explicit_catalog_source() {
    Cli::try_parse_from([
        "cortana",
        "models",
        "--release-catalog",
        "setup-plan",
        "--data-dir",
        "synthetic-destination",
    ])
    .expect("setup planning accepts a destination before it exists");
    assert!(Cli::try_parse_from(["cortana", "models", "--release-catalog", "setup-plan"]).is_err());
}

#[test]
fn model_catalog_approval_can_accompany_exactly_one_source() {
    for source in [
        vec!["--release-catalog"],
        vec!["--catalog", "synthetic.json"],
    ] {
        let mut args = vec!["cortana", "models"];
        args.extend(source);
        args.extend(["--expected-catalog-digest", "synthetic-preview", "list"]);
        Cli::try_parse_from(args).expect("approval accompanies the selected source");
    }
    assert!(
        Cli::try_parse_from([
            "cortana",
            "models",
            "--expected-catalog-digest",
            "synthetic-preview",
            "list"
        ])
        .is_err()
    );
}

#[test]
fn cached_model_catalog_requires_a_digest_and_its_store_directory() {
    Cli::try_parse_from([
        "cortana",
        "models",
        "--cached-catalog",
        "synthetic-digest",
        "--model-data-dir",
        "synthetic-store",
        "list",
    ])
    .expect("cached catalogs have an explicit store and digest");
    for args in [
        vec![
            "cortana",
            "models",
            "--cached-catalog",
            "synthetic-digest",
            "list",
        ],
        vec![
            "cortana",
            "models",
            "--model-data-dir",
            "synthetic-store",
            "--release-catalog",
            "list",
        ],
        vec![
            "cortana",
            "models",
            "--cached-catalog",
            "synthetic-digest",
            "--model-data-dir",
            "synthetic-store",
            "--release-catalog",
            "list",
        ],
    ] {
        assert!(
            Cli::try_parse_from(&args).is_err(),
            "unexpected accepted arguments: {args:?}"
        );
    }
}

#[test]
fn a_page_over_the_relay_limit_is_sent_in_smaller_pages() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let identity = cortana::device_identity::initialize(&store, "laptop", 1_000).expect("identity");
    let recovery = identity.recovery_key.expose();
    let mut registry = identity.registry;
    let peer = cortana::device_identity::enroll(&store, &mut registry, recovery, "desktop", 1_000)
        .expect("enroll");
    for index in 0..8 {
        store
            .upsert(
                &Document {
                    source: "test".into(),
                    source_id: format!("doc-{index}"),
                    title: "note".into(),
                    content: "x".repeat(10_000),
                    uri: None,
                    updated_at: Utc::now(),
                    project: "demo".into(),
                    acl: Vec::new(),
                    metadata: serde_json::json!({}),
                },
                &[],
            )
            .expect("document");
    }
    let page = |byte_limit| {
        super::seal_page_within(
            &store,
            &registry,
            recovery,
            &peer.device_id,
            500,
            byte_limit,
        )
        .expect("page")
    };

    let (export, bundle) = page(50_000);
    assert!(bundle.len() <= 50_000, "{}", bundle.len());
    assert_eq!(export.entries.len(), 2);
    assert_eq!(
        export.up_to, export.entries[1].journal_id,
        "the receiver acknowledges only what this page carries"
    );
    assert_eq!(page(usize::MAX).0.entries.len(), 8);
    assert_eq!(page(1).0.entries.len(), 1, "a single entry is not split");
}

#[tokio::test]
async fn an_unchanged_redacted_document_keeps_the_caches_of_everything_else() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let token = format!("ghp_{}", "R".repeat(36));
    let mut document = Document {
        source: "notes".into(),
        source_id: "with-token.md".into(),
        title: "Setup".into(),
        content: format!("Use {token} to sign in."),
        uri: None,
        updated_at: Utc::now(),
        project: "work".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({"api_token": token, "note": format!("password={token}")}),
    };
    let embedder = BatchRecordingEmbedder {
        maximum: AtomicUsize::new(0),
    };
    let caches = || {
        let stats = store.stats().expect("stats");
        (stats.embedding_cache_entries, stats.query_cache_entries)
    };
    ingest_documents(&store, &embedder, vec![document.clone()])
        .await
        .expect("first sync");
    store
        .cache_embedding("recording:1", "unrelated text", &[1.0])
        .expect("cache vector");
    store
        .cache_query("unrelated", "answer", 10)
        .expect("cache answer");
    let revision = store.corpus_revision().expect("revision");
    embedder.maximum.store(0, Ordering::SeqCst);

    ingest_documents(&store, &embedder, vec![document.clone()])
        .await
        .expect("second sync");
    assert_eq!(caches(), (1, 1));
    assert_eq!(store.corpus_revision().expect("revision"), revision);
    assert_eq!(embedder.maximum.load(Ordering::SeqCst), 0, "embedded again");

    // An edit replaces the redacted copy, which held no secret either.
    document.content.push_str(" Then open the page.");
    ingest_documents(&store, &embedder, vec![document])
        .await
        .expect("third sync");
    assert_eq!(caches(), (1, 1));
    let chunks = store.all_chunks(None, None).expect("chunks");
    assert!(chunks[0].content.contains("open the page"));
    assert!(!chunks[0].content.contains(&token));
}

/// One `notes` folder source per project, all indexed under the same name.
struct FolderSync {
    directory: tempfile::TempDir,
    config: Config,
}

impl FolderSync {
    fn new(projects: &[&str]) -> Self {
        let directory = tempfile::tempdir().expect("temporary directory");
        let mut config = Config {
            data_dir: directory.path().join("data"),
            ..Config::default()
        };
        for project in projects {
            let root = directory.path().join(project);
            std::fs::create_dir(&root).expect("source folder");
            let mut source = filesystem_source(&format!("{project}-notes"));
            source.source = Some("notes".into());
            source.project = (*project).into();
            source.root = Some(root);
            source.enabled = true;
            config.sources.push(source);
        }
        Self { directory, config }
    }

    fn write(&self, project: &str, name: &str) {
        std::fs::write(
            self.directory.path().join(project).join(name),
            format!("lantern notes for {project}"),
        )
        .expect("write note");
    }

    fn delete(&self, project: &str, name: &str) {
        std::fs::remove_file(self.directory.path().join(project).join(name)).expect("delete note");
    }

    /// Every sync and read opens the store again, as each process does.
    fn store(&self) -> Store {
        Store::open(&self.config.data_dir.join("cortana.sqlite3")).expect("store")
    }

    async fn sync(&self, reconcile: Reconcile) {
        let cancellation = Cancellation::inert();
        sync_configured_sources(
            &self.config,
            &self.store(),
            &DeterministicEmbedder::new(self.config.embedding.dimension),
            None,
            reconcile,
            SyncOverrides::default(),
            &cancellation,
        )
        .await
        .expect("sync succeeds");
    }

    fn documents(&self, project: &str) -> usize {
        self.store()
            .source_evidence_counts("notes", project)
            .expect("counts")
            .0
    }

    fn emptied_since(&self, project: &str) -> Option<String> {
        self.store()
            .stats()
            .expect("stats")
            .sync_runs
            .into_iter()
            .find(|run| run.project == project)
            .expect("sync run")
            .emptied_since
    }
}

#[tokio::test]
async fn an_emptied_folder_keeps_its_documents_until_they_return() {
    let folder = FolderSync::new(&["work"]);
    folder.write("work", "one.md");
    folder.write("work", "two.md");
    folder.sync(Reconcile::KeepEmptied).await;
    assert_eq!(folder.emptied_since("work"), None);

    // One of two deleted: removed as always.
    folder.delete("work", "one.md");
    folder.sync(Reconcile::KeepEmptied).await;
    assert_eq!(folder.documents("work"), 1);
    assert_eq!(folder.emptied_since("work"), None);

    // Nothing left: kept, marked and still searchable.
    folder.delete("work", "two.md");
    folder.sync(Reconcile::KeepEmptied).await;
    assert_eq!(folder.documents("work"), 1);
    let since = folder.emptied_since("work").expect("marked");
    assert_eq!(
        folder
            .store()
            .lexical_ids_scoped("lantern", Some("work"), None, 5, &["*".into()])
            .expect("search")
            .len(),
        1
    );

    // The next scheduled sync is the same occurrence.
    folder.sync(Reconcile::KeepEmptied).await;
    assert_eq!(folder.emptied_since("work"), Some(since));

    folder.write("work", "three.md");
    folder.sync(Reconcile::KeepEmptied).await;
    assert_eq!(folder.emptied_since("work"), None);
    assert_eq!(
        folder.documents("work"),
        1,
        "two.md is gone, three.md is in"
    );
}

#[tokio::test]
async fn a_partial_sync_that_finds_documents_clears_the_emptied_mark() {
    let folder = FolderSync::new(&["work"]);
    folder.write("work", "one.md");
    folder.sync(Reconcile::KeepEmptied).await;
    folder.delete("work", "one.md");
    folder.sync(Reconcile::KeepEmptied).await;
    folder.sync(Reconcile::Off).await;
    assert!(folder.emptied_since("work").is_some());

    folder.write("work", "one.md");
    folder.sync(Reconcile::Off).await;
    assert_eq!(folder.emptied_since("work"), None);
}

#[tokio::test]
async fn confirming_an_emptied_source_removes_its_documents() {
    let folder = FolderSync::new(&["work"]);
    folder.write("work", "one.md");
    folder.sync(Reconcile::KeepEmptied).await;
    folder.delete("work", "one.md");
    folder.sync(Reconcile::KeepEmptied).await;
    folder.sync(Reconcile::RemoveEmptied).await;
    assert_eq!(folder.documents("work"), 0);
    assert_eq!(folder.emptied_since("work"), None);

    // Still empty afterwards, with nothing left to keep.
    folder.sync(Reconcile::KeepEmptied).await;
    assert_eq!(folder.emptied_since("work"), None);
}

#[tokio::test]
async fn confirming_keeps_documents_that_came_back_meanwhile() {
    let folder = FolderSync::new(&["work"]);
    folder.write("work", "one.md");
    folder.sync(Reconcile::KeepEmptied).await;
    folder.delete("work", "one.md");
    folder.sync(Reconcile::KeepEmptied).await;
    folder.write("work", "one.md");
    folder.sync(Reconcile::RemoveEmptied).await;
    assert_eq!(folder.documents("work"), 1);
    assert_eq!(folder.emptied_since("work"), None);
}

#[tokio::test]
async fn a_first_sync_that_finds_nothing_is_not_marked() {
    let folder = FolderSync::new(&["work"]);
    folder.sync(Reconcile::KeepEmptied).await;
    assert_eq!(folder.emptied_since("work"), None);
}

#[tokio::test]
async fn an_emptied_folder_is_kept_per_project() {
    let folder = FolderSync::new(&["work", "home"]);
    folder.write("work", "one.md");
    folder.write("home", "one.txt");
    folder.write("home", "two.txt");
    folder.sync(Reconcile::KeepEmptied).await;
    folder.delete("work", "one.md");
    folder.delete("home", "one.txt");
    // Work is wholly gone, although the same source name has documents in home.
    folder.sync(Reconcile::KeepEmptied).await;
    assert_eq!(folder.documents("work"), 1);
    assert!(folder.emptied_since("work").is_some());
    assert_eq!(folder.documents("home"), 1);
    assert_eq!(folder.emptied_since("home"), None);
}

#[test]
fn removing_an_emptied_source_names_the_source() {
    let parse = |arguments: &[&str]| {
        Cli::try_parse_from([&["cortana", "sync"], arguments].concat()).is_ok()
    };
    assert!(parse(&["--source", "notes", "--remove-emptied"]));
    assert!(!parse(&["--remove-emptied"]));
    assert!(!parse(&[
        "--source",
        "notes",
        "--remove-emptied",
        "--no-reconcile"
    ]));
}
