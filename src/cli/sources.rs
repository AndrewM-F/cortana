use super::*;

pub(crate) async fn validate_configured_source(
    config: &Config,
    selected: &str,
    overrides: SyncOverrides,
    sample: bool,
    cancellation: &Cancellation,
) -> Result<()> {
    let source = config
        .sources
        .iter()
        .find(|source| source.name == selected)
        .with_context(|| format!("configured source {selected} was not found"))?;
    let limits = SourceLimits::resolve(config, source, overrides)?;
    anyhow::ensure!(
        !sample || source.kind == "filesystem",
        "source {} kind {} does not support --sample; only filesystem validation can record a bounded sample",
        source.name,
        source.kind
    );
    let control = SourceControl {
        limits,
        started: Instant::now(),
        cancellation,
        progress: None,
    };
    let validation: Result<serde_json::Value> = async {
        if source.kind == "filesystem" {
            let root = source
                .root
                .as_ref()
                .with_context(|| format!("source {} requires root", source.name))?;
            let scope = connectors::filesystem_plan_with_options(
                root,
                &source.exclude,
                source.exclude_sensitive_files,
                limits.max_documents,
                limits.max_bytes,
                control.remaining(&source.name)?,
                sample,
            )?;
            return Ok(serde_json::json!({
                "documents": scope.documents,
                "bytes": scope.bytes,
                "secret_paths_skipped": scope.secret_paths_skipped,
                "complete": scope.complete,
                "inspection": if scope.complete {
                    "filesystem preflight"
                } else {
                    "filesystem sample"
                }
            }));
        }
        cleanup_connector_spools(&config.data_dir)?;
        let (spool, diagnostics) = run_connector_to_spool(
            config,
            source,
            &control,
            Some(control.limits.max_documents),
            true,
        )
        .await?;
        let validation = validate_connector_spool(&spool, source, &control);
        let _ = std::fs::remove_file(&spool);
        let _ = std::fs::remove_file(&diagnostics);
        let scope = validation?;
        Ok(serde_json::json!({
            "documents": scope.documents,
            "bytes": scope.bytes,
            "secret_paths_skipped": scope.secret_paths_skipped,
            "complete": true,
            "inspection": "connector snapshot"
        }))
    }
    .await;
    let validated_at = chrono::Utc::now();
    let result = match validation {
        Ok(result) => result,
        Err(error) => {
            let status = source_validation::SourceValidationStatus {
                source: source.name.clone(),
                project: source.project.clone(),
                kind: source.kind.clone(),
                status: "failed".into(),
                validated_at,
                documents: None,
                bytes: None,
                secret_paths_skipped: None,
                max_documents: limits.max_documents,
                max_bytes: limits.max_bytes,
                max_seconds: limits.max_seconds,
                configuration_fingerprint: source_validation::configuration_fingerprint(source)
                    .ok(),
                complete: None,
                error: Some(error.to_string()),
            };
            if let Err(state_error) = source_validation::record(&config.data_dir, status) {
                eprintln!("failed to persist source validation outcome: {state_error}");
            }
            return Err(error);
        }
    };
    source_validation::record(
        &config.data_dir,
        source_validation::SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "succeeded".into(),
            validated_at,
            documents: result
                .get("documents")
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| usize::try_from(value).ok()),
            bytes: result.get("bytes").and_then(serde_json::Value::as_u64),
            secret_paths_skipped: result
                .get("secret_paths_skipped")
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| usize::try_from(value).ok()),
            max_documents: limits.max_documents,
            max_bytes: limits.max_bytes,
            max_seconds: limits.max_seconds,
            configuration_fingerprint: Some(source_validation::configuration_fingerprint(source)?),
            complete: result.get("complete").and_then(serde_json::Value::as_bool),
            error: None,
        },
    )?;
    println!(
        "{}",
        serde_json::json!({
            "source": source.name,
            "kind": source.kind,
            "enabled": source.enabled,
            "project": source.project,
            "limits": limits,
            "validated": true,
            "writes": {
                "documents": 0,
                "embeddings": 0,
                "reconciliations": 0
            },
            "scope": result,
        })
    );
    Ok(())
}

pub(crate) async fn check_configured_source(
    config: &Config,
    selected: &str,
    cancellation: &Cancellation,
) -> Result<()> {
    let source = config
        .sources
        .iter()
        .find(|source| source.name == selected)
        .with_context(|| format!("configured source {selected} was not found"))?;
    let scope = if source.kind == "filesystem" {
        let root = source
            .root
            .as_ref()
            .with_context(|| format!("source {} requires root", source.name))?;
        let metadata = std::fs::metadata(root)
            .with_context(|| format!("source {} path is not accessible", source.name))?;
        anyhow::ensure!(
            metadata.is_dir(),
            "source {} path must be a directory",
            source.name
        );
        anyhow::ensure!(!cancellation.is_requested(), "source check was cancelled");
        serde_json::json!({ "inspection": "filesystem path" })
    } else if source.kind == "external" {
        anyhow::ensure!(
            !source.command.is_empty(),
            "external source {} requires command",
            source.name
        );
        anyhow::ensure!(!cancellation.is_requested(), "source check was cancelled");
        serde_json::json!({ "inspection": "external command configuration" })
    } else {
        // Connector probes are deliberately capped and cache-free. We only
        // need the connector's exit status here; parsing its document output
        // would turn this quick auth/reachability check back into validation.
        let limits = SourceLimits::resolve(
            config,
            source,
            SyncOverrides {
                max_documents: Some(1),
                max_bytes: Some(1024 * 1024),
                max_seconds: Some(30),
            },
        )?;
        let control = SourceControl {
            limits,
            started: Instant::now(),
            cancellation,
            progress: None,
        };
        cleanup_connector_spools(&config.data_dir)?;
        let (spool, diagnostics) =
            run_connector_to_spool(config, source, &control, Some(limits.max_documents), true)
                .await?;
        let _ = std::fs::remove_file(&spool);
        let _ = std::fs::remove_file(&diagnostics);
        serde_json::json!({ "inspection": "connector credentials and reachability" })
    };

    println!(
        "{}",
        serde_json::json!({
            "source": source.name,
            "kind": source.kind,
            "enabled": source.enabled,
            "project": source.project,
            "checked": true,
            "writes": {
                "documents": 0,
                "embeddings": 0,
                "reconciliations": 0,
                "validation_coverage": 0
            },
            "scope": scope,
        })
    );
    Ok(())
}

pub(crate) fn require_sync_validation(
    config: &Config,
    selected: Option<&str>,
    overrides: SyncOverrides,
    reconcile: bool,
) -> Result<()> {
    ensure_reconcile_validation_freshness(config, reconcile)?;
    let Some(selected) = selected else {
        return require_enabled_sources_validated(config, overrides, reconcile);
    };
    let source = config
        .sources
        .iter()
        .find(|candidate| candidate.name == selected)
        .with_context(|| format!("configured source {selected} was not found"))?;
    anyhow::ensure!(
        source.enabled,
        "source {selected} must be enabled before sync"
    );
    let limits = SourceLimits::resolve(config, source, overrides)?;
    source_validation::require_success(
        &config.data_dir,
        source,
        limits.max_documents,
        limits.max_bytes,
        limits.max_seconds,
        chrono::Duration::hours(config.ingestion.validation_max_age_hours as i64),
        reconcile,
    )
}

pub(crate) fn ad_hoc_filesystem_source(
    root: PathBuf,
    source: String,
    project: String,
    exclude: &[String],
) -> SourceConfig {
    SourceConfig {
        name: source.clone(),
        kind: "filesystem".into(),
        enabled: true,
        project,
        root: Some(root),
        source: Some(source),
        channels: Vec::new(),
        folders: Vec::new(),
        exclude_folders: Vec::new(),
        servers: Vec::new(),
        teams: Vec::new(),
        team_names: Vec::new(),
        communities: Vec::new(),
        community_names: Vec::new(),
        repositories: Vec::new(),
        token_env: None,
        token: None,
        oauth_client: None,
        query: None,
        labels: Vec::new(),
        max_content_chars: None,
        permission_acl: false,
        urls: Vec::new(),
        allowed_domains: Vec::new(),
        max_documents: None,
        max_bytes: None,
        max_duration_seconds: None,
        exclude: exclude.to_vec(),
        exclude_sensitive_files: true,
        secret_policy: cortana::config::SecretPolicy::Redact,
        command: Vec::new(),
        acl: Vec::new(),
    }
}

pub(super) fn ensure_recurring_sync_validated(config: &Config) -> Result<()> {
    // The recurring job runs a full-corpus (reconciling) sync, so only a
    // complete validation may bless it; sampled records never qualify.
    require_enabled_sources_validated(config, SyncOverrides::default(), true)
}

fn ensure_reconcile_validation_freshness(config: &Config, reconcile: bool) -> Result<()> {
    if reconcile {
        anyhow::ensure!(
            config.ingestion.validation_max_age_hours > 0,
            "reconciling sync requires a positive ingestion.validation_max_age_hours; set it to at least 1 hour"
        );
    }
    Ok(())
}

/// Re-check that every enabled source has a current successful validation at
/// equal or larger budgets than its resolved run limits.
///
/// The installed recurring sync job invokes this gate on every scheduled run
/// (`sync --require-validation` without `--source`) so a validation that
/// lapsed, failed, lost its configuration fingerprint, or covers smaller
/// budgets than the configured limits fails the run fast instead of ingesting
/// against it; `service install --enable-sync-service` applies the same gate
/// once before scheduling the job. `reconcile` marks whether the guarded run
/// will delete records absent from its snapshot: reconciling runs require a
/// complete validation, while an explicitly bounded non-reconciling run may
/// rely on a matching successful sample validation.
fn require_enabled_sources_validated(
    config: &Config,
    overrides: SyncOverrides,
    reconcile: bool,
) -> Result<()> {
    ensure_reconcile_validation_freshness(config, reconcile)?;
    let mut checked = 0usize;
    for source in config.sources.iter().filter(|source| source.enabled) {
        checked += 1;
        let limits = SourceLimits::resolve(config, source, overrides)
            .with_context(|| format!("invalid recurring sync budget for {}", source.name))?;
        source_validation::require_success(
            &config.data_dir,
            source,
            limits.max_documents,
            limits.max_bytes,
            limits.max_seconds,
            chrono::Duration::hours(config.ingestion.validation_max_age_hours as i64),
            reconcile,
        )
        .with_context(|| {
            format!(
                "recurring sync requires a current successful validation for source {}",
                source.name
            )
        })?;
    }
    anyhow::ensure!(
        checked > 0,
        "recurring sync requires at least one enabled source"
    );
    Ok(())
}
