use super::*;

pub(crate) fn manage_migrations(store: &Store, action: &MigrationsAction) -> Result<()> {
    match action {
        MigrationsAction::List => {
            println!(
                "{}",
                serde_json::to_string_pretty(&store.list_migrations()?)?
            );
        }
        MigrationsAction::Record {
            id,
            maintenance_gated,
            reversible,
        } => {
            let recorded = store.record_migration(id, *maintenance_gated, *reversible)?;
            if recorded {
                println!("migration {id} recorded");
            } else {
                println!("migration {id} was already recorded");
            }
        }
        MigrationsAction::AcquireGate { reason } => {
            store.acquire_maintenance_gate(reason)?;
            println!("maintenance gate held");
        }
        MigrationsAction::ReleaseGate => {
            store.release_maintenance_gate()?;
            println!("maintenance gate released");
        }
    }
    Ok(())
}

pub(crate) fn backup_database(
    config: &Config,
    output: Option<&std::path::Path>,
    keep: usize,
) -> Result<()> {
    // Backups must serialize with ingestion and other index mutations. The
    // SQLite backup API produces a consistent database snapshot, but without
    // the process-wide lock a concurrent sync could still race with backup
    // pruning and the operational metadata captured around the snapshot.
    let _lock = SyncLock::acquire(&config.data_dir.join("sync.lock"))?;
    let directory = config.data_dir.join("backups");
    let destination = output.map(PathBuf::from).unwrap_or_else(|| {
        directory.join(format!(
            "cortana-{}.sqlite3",
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        ))
    });
    let store = Store::open(&config.database_path())?;
    store.integrity_check()?;
    store.backup(&destination)?;
    if output.is_none() {
        prune_backups(&directory, keep, Some(&destination))?;
    }
    println!("backup verified: {}", destination.display());
    Ok(())
}

pub(crate) fn migrate_embedding_generation(
    config: &Config,
    store: &Store,
    base_embedder: &dyn Embedder,
    from: &str,
    force: bool,
) -> Result<()> {
    let target = base_embedder.fingerprint();
    let _lock = SyncLock::acquire(&config.data_dir.join("sync.lock"))?;
    let current = store
        .stats()?
        .embedding_fingerprint
        .context("the index has no embedding generation; initialize it before migrating")?;
    anyhow::ensure!(
        current == from,
        "embedding generation does not match --from (expected: {from}; actual: {current})"
    );
    if current == target {
        println!("embedding generation already matches configured provider: {target}");
        return Ok(());
    }
    anyhow::ensure!(
        force,
        "embedding migration changes index metadata and clears derived caches; rerun with --force after reviewing the exact --from fingerprint"
    );
    store.integrity_check()?;

    let backup = config.data_dir.join("backups").join(format!(
        "cortana-embedding-migration-{}-{}.sqlite3",
        chrono::Utc::now().format("%Y%m%d-%H%M%S"),
        uuid::Uuid::new_v4()
    ));
    store.backup(&backup)?;
    store.migrate_embedding_fingerprint(&current, &target)?;
    if let Err(error) = store.record_audit(
        "local-cli",
        "embedding-generation-migrate",
        None,
        None,
        "ok",
        None,
        0,
        config.auth.audit_max_events,
    ) {
        tracing::warn!(%error, "embedding generation migration audit write failed");
    }
    println!("embedding generation migrated");
    println!("  from: {current}");
    println!("  to: {target}");
    println!("  verified backup: {}", backup.display());
    println!("  indexed documents were not rebuilt; derived caches were cleared");
    Ok(())
}

pub(crate) async fn rebuild_embedding_generation(
    config: &Config,
    store: &Store,
    embedder: &dyn Embedder,
    from: &str,
    force: bool,
) -> Result<()> {
    anyhow::ensure!(
        force,
        "embedding rebuild re-embeds the entire index and creates a recovery snapshot; rerun with --force after reviewing the target provider"
    );
    let target = embedder.fingerprint();
    let _lock = SyncLock::acquire(&config.data_dir.join("sync.lock"))?;
    let current = store
        .stats()?
        .embedding_fingerprint
        .context("the index has no embedding generation; initialize it before rebuilding")?;
    anyhow::ensure!(
        current == from,
        "embedding generation does not match --from (expected: {from}; actual: {current})"
    );
    anyhow::ensure!(
        current != target,
        "embedding generation already matches configured provider: {target}"
    );

    // Probe before creating a recovery snapshot or staging table so a missing
    // local/cloud provider fails without changing the index.
    embedder
        .probe()
        .await
        .context("embedding provider probe failed")?;
    store.integrity_check()?;
    let backup = config.data_dir.join("backups").join(format!(
        "cortana-embedding-rebuild-{}-{}.sqlite3",
        chrono::Utc::now().format("%Y%m%d-%H%M%S"),
        uuid::Uuid::new_v4()
    ));
    store.backup(&backup)?;
    let expected = store.begin_embedding_rebuild(&current, &target)?;
    let rebuild = async {
        let concurrency = embedder.request_concurrency().max(1);
        let mut after = None;
        let mut processed = 0_usize;
        loop {
            let page = store.embedding_rebuild_chunks(after.as_deref(), 256)?;
            if page.is_empty() {
                break;
            }
            let requests = page
                .iter()
                .map(|(_, content)| content.clone())
                .collect::<Vec<_>>();
            let batches = stream::iter(requests.chunks(EMBEDDING_REQUEST_SIZE))
                .map(|request| embedder.embed(request))
                .buffered(concurrency)
                .try_collect::<Vec<_>>()
                .await?;
            let vectors = batches.into_iter().flatten().collect::<Vec<_>>();
            anyhow::ensure!(
                vectors.len() == page.len(),
                "embedding provider returned an unexpected vector count during rebuild"
            );
            let staged = page
                .into_iter()
                .zip(vectors)
                .map(|((chunk_id, _), vector)| (chunk_id, vector))
                .collect::<Vec<_>>();
            after = staged.last().map(|(chunk_id, _)| chunk_id.clone());
            store.stage_embedding_rebuild(&staged)?;
            processed = processed.saturating_add(staged.len());
            if processed.is_multiple_of(1_000) || processed == expected {
                eprintln!("rebuilding embeddings: {processed}/{expected} chunks");
            }
        }
        anyhow::ensure!(
            processed == expected,
            "embedding rebuild scanned {processed} of {expected} chunks"
        );
        Ok::<usize, anyhow::Error>(processed)
    }
    .await;
    let processed = match rebuild {
        Ok(processed) => processed,
        Err(error) => {
            if let Err(discard_error) = store.discard_embedding_rebuild() {
                tracing::warn!(%discard_error, "embedding rebuild cleanup failed");
            }
            return Err(error);
        }
    };
    let committed = store.commit_embedding_rebuild(&current, &target)?;
    anyhow::ensure!(
        committed == processed,
        "embedding rebuild commit count mismatch"
    );
    if let Err(error) = store.record_audit(
        "local-cli",
        "embedding-generation-rebuild",
        None,
        None,
        "ok",
        Some(committed),
        0,
        config.auth.audit_max_events,
    ) {
        tracing::warn!(%error, "embedding generation rebuild audit write failed");
    }
    println!("embedding generation rebuilt");
    println!("  from: {current}");
    println!("  to: {target}");
    println!("  chunks: {committed}");
    println!("  verified backup: {}", backup.display());
    Ok(())
}

pub(crate) fn verify_database(path: &std::path::Path) -> Result<()> {
    Store::verify(path)?;
    println!("database verified: {}", path.display());
    Ok(())
}

pub(crate) fn restore_database(
    config: &Config,
    input: &std::path::Path,
    force: bool,
) -> Result<()> {
    // Restores must serialize with ingestion and other index mutations. The
    // SQLite online-backup API keeps the file consistent, but replacing the
    // index while a sync job holds the process-wide lock would mix restored
    // content with live sync cursors and revision state. Fail closed instead
    // of racing, exactly like `backup_database`.
    let _lock = SyncLock::acquire(&config.data_dir.join("sync.lock"))?;
    let database = config.database_path();
    anyhow::ensure!(
        force || !database.exists(),
        "restore would replace {}; rerun with --force after stopping Cortana",
        database.display()
    );
    let recovery = database.exists().then(|| {
        config.data_dir.join("backups").join(format!(
            "pre-restore-{}.sqlite3",
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        ))
    });
    Store::restore(&database, input, recovery.as_deref())?;
    println!("database restored from {}", input.display());
    if let Some(path) = recovery {
        println!("previous index retained at {}", path.display());
    }
    Ok(())
}

fn prune_backups(
    directory: &std::path::Path,
    keep: usize,
    protected: Option<&std::path::Path>,
) -> Result<()> {
    if keep == 0 || !directory.is_dir() {
        return Ok(());
    }
    let mut backups = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(timestamp) = name
            .to_str()
            .and_then(|name| name.strip_prefix("cortana-"))
            .and_then(|name| name.strip_suffix(".sqlite3"))
        else {
            continue;
        };
        // Only the exact automatically generated name belongs to this
        // retention series. Recovery and explicitly named backups are separate.
        if timestamp.len() != 15
            || !timestamp.bytes().enumerate().all(|(index, byte)| {
                if index == 8 {
                    byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            })
            || chrono::NaiveDateTime::parse_from_str(timestamp, "%Y%m%d-%H%M%S").is_err()
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let path = entry.path();
        if protected.is_none_or(|protected| path != protected) {
            backups.push(path);
        }
    }
    backups.sort();
    let remove = backups.len().saturating_sub(keep.saturating_sub(1));
    for path in backups.into_iter().take(remove) {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

pub(crate) fn init(
    path: Option<PathBuf>,
    connector_command: Option<&std::path::Path>,
    data_dir: Option<&std::path::Path>,
    offline: bool,
) -> Result<()> {
    let path = path.unwrap_or_else(default_config_path);
    if path.exists() {
        println!("configuration already exists: {}", path.display());
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut config = Config::default();
    if offline {
        // Keep the generated config aligned with the deterministic embedder
        // used by every --offline command.
        config.embedding.dimension = 256;
    }
    if let Some(data_dir) = data_dir {
        config.data_dir = data_dir.to_path_buf();
    }
    if let Some(command) = connector_command {
        config.connectors.command = vec![command.display().to_string()];
    }
    std::fs::create_dir_all(&config.data_dir)?;
    let body = toml::to_string_pretty(&config)?;
    std::fs::write(&path, body)?;
    cortana_core::auth::ensure_default_owner_auth(&path, &config)?;
    println!("created {}", path.display());
    Ok(())
}

/// Time for one health check: a cold local model may need several seconds, a
/// provider that is not running must not hold the command for minutes.
const DOCTOR_EMBEDDING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub(crate) async fn doctor(store: &Store, embedder: &dyn Embedder) -> Result<()> {
    // `probe` goes to the provider; `embed` would answer from the cache.
    tokio::time::timeout(DOCTOR_EMBEDDING_TIMEOUT, embedder.probe())
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "no usable answer within {} seconds",
                DOCTOR_EMBEDDING_TIMEOUT.as_secs()
            )
        })
        .and_then(|probe| probe)
        .context("embedding provider is not healthy")?;
    let expected_dimension = embedder.expected_dimension();
    let sampled_chunks = store.doctor_check(expected_dimension)?;
    println!(
        "cortana: healthy (embedding={}, dimension={}, sampled_chunks={})",
        embedder.fingerprint(),
        expected_dimension.map_or_else(|| "unknown".to_owned(), |dimension| dimension.to_string()),
        sampled_chunks
    );
    Ok(())
}
