use super::*;
use cortana::{
    config::{GITLAB_ACL_PREFIX, GitLabProjectBinding},
    store::{GitLabMembershipSnapshot, SnapshotOutcome},
};

pub(crate) fn mcp_source_groups(config: &Config) -> (Vec<String>, Vec<String>) {
    let mut code = Vec::new();
    let mut messages = Vec::new();
    for source in config.sources.iter().filter(|source| source.enabled) {
        let stored_source = source.source.clone().unwrap_or_else(|| source.name.clone());
        match source.kind.as_str() {
            "filesystem" | "github" | "gitlab" => code.push(stored_source),
            "buzz" | "gmail" | "slack" | "discord" | "gitlab-activity" => {
                messages.push(stored_source);
            }
            _ => {}
        }
    }
    (code, messages)
}

pub(crate) struct SyncLock {
    _file: std::fs::File,
}

impl Drop for SyncLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self._file);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SyncOverrides {
    pub(crate) max_documents: Option<usize>,
    pub(crate) max_bytes: Option<u64>,
    pub(crate) max_seconds: Option<u64>,
}

/// What a completed sync may delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reconcile {
    /// Nothing: records absent from the snapshot stay.
    Off,
    /// Records absent from the snapshot, unless it found no documents at all.
    KeepEmptied,
    /// Also every record of a source that is still empty (`--remove-emptied`).
    RemoveEmptied,
}

pub(crate) fn validation_overrides(
    max_documents: Option<usize>,
    max_bytes: Option<u64>,
    max_seconds: Option<u64>,
) -> SyncOverrides {
    SyncOverrides {
        max_documents: Some(max_documents.unwrap_or(VALIDATION_MAX_DOCUMENTS)),
        max_bytes: Some(max_bytes.unwrap_or(VALIDATION_MAX_BYTES)),
        max_seconds: Some(max_seconds.unwrap_or(VALIDATION_MAX_SECONDS)),
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct SourceLimits {
    pub(crate) max_documents: usize,
    pub(crate) max_bytes: u64,
    pub(crate) max_seconds: u64,
    pub(super) document_batch_size: usize,
    pub(super) request_concurrency: usize,
}

impl SourceLimits {
    // Safe preallocation bound for an ingestion batch. A bounded run can never
    // hold more than `max_documents` documents in flight, so an arbitrarily
    // large configured `document_batch_size` must not turn into an oversized
    // `Vec::with_capacity` allocation. Capacity is only an allocation hint;
    // flushing still follows `document_batch_size`.
    pub(super) fn batch_capacity(&self) -> usize {
        self.document_batch_size.min(self.max_documents).max(1)
    }

    pub(crate) fn resolve(
        config: &Config,
        source: &SourceConfig,
        overrides: SyncOverrides,
    ) -> Result<Self> {
        let limits = Self {
            max_documents: overrides
                .max_documents
                .or(source.max_documents)
                .unwrap_or(config.ingestion.max_documents_per_source),
            max_bytes: overrides
                .max_bytes
                .or(source.max_bytes)
                .unwrap_or(config.ingestion.max_bytes_per_source),
            max_seconds: overrides
                .max_seconds
                .or(source.max_duration_seconds)
                .unwrap_or(config.ingestion.max_duration_seconds),
            document_batch_size: config.ingestion.document_batch_size,
            request_concurrency: config
                .ingestion
                .request_concurrency
                .min(config.embedding.request_concurrency),
        };
        anyhow::ensure!(
            limits.max_documents > 0,
            "source {} requires a positive document budget",
            source.name
        );
        anyhow::ensure!(
            limits.max_bytes > 0,
            "source {} requires a positive byte budget",
            source.name
        );
        anyhow::ensure!(
            limits.max_seconds > 0,
            "source {} requires a positive duration budget",
            source.name
        );
        anyhow::ensure!(
            limits.document_batch_size > 0,
            "ingestion document_batch_size must be positive"
        );
        anyhow::ensure!(
            limits.request_concurrency > 0,
            "ingestion request_concurrency and embedding request_concurrency must be positive"
        );
        Ok(limits)
    }
}

pub(crate) struct Cancellation {
    pub(crate) requested: Arc<AtomicBool>,
    listener: tokio::task::JoinHandle<()>,
}

impl Cancellation {
    pub(crate) fn install() -> Self {
        let requested = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&requested);
        let listener = tokio::spawn(async move {
            wait_for_shutdown_signal().await;
            signal.store(true, Ordering::Release);
            tracing::warn!("ingestion cancellation requested");
        });
        Self {
            requested,
            listener,
        }
    }

    pub(super) fn inert() -> Self {
        Self {
            requested: Arc::new(AtomicBool::new(false)),
            listener: tokio::spawn(std::future::pending()),
        }
    }

    pub(super) fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    pub(crate) fn stop(self) {
        self.listener.abort();
    }
}

#[derive(Clone)]
pub(crate) struct SyncProgress {
    pub(crate) store: Store,
    pub(crate) run_id: String,
}

pub(crate) struct SourceControl<'a> {
    pub(crate) limits: SourceLimits,
    pub(crate) started: Instant,
    pub(crate) cancellation: &'a Cancellation,
    pub(crate) progress: Option<SyncProgress>,
}

impl SourceControl<'_> {
    pub(super) fn check(&self, source: &str) -> Result<()> {
        anyhow::ensure!(
            !self.cancellation.is_requested(),
            "source {source} cancelled before reconciliation"
        );
        anyhow::ensure!(
            self.started.elapsed() <= Duration::from_secs(self.limits.max_seconds),
            "source {source} exceeded the {} second budget before reconciliation",
            self.limits.max_seconds
        );
        Ok(())
    }

    pub(super) fn remaining(&self, source: &str) -> Result<Duration> {
        self.check(source)?;
        Ok(Duration::from_secs(self.limits.max_seconds).saturating_sub(self.started.elapsed()))
    }

    pub(super) fn record_progress(&self, documents: usize, bytes: u64) -> Result<()> {
        if let Some(progress) = &self.progress {
            progress
                .store
                .update_sync_progress(&progress.run_id, documents, bytes)?;
        }
        Ok(())
    }
}

pub(crate) fn plan_configured_sources(
    config: &Config,
    selected: Option<&str>,
    overrides: SyncOverrides,
) -> Result<()> {
    let sources = config
        .sources
        .iter()
        .filter(|source| selected.map_or(source.enabled, |name| source.name == name))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        !sources.is_empty(),
        "no configured sources matched the selection"
    );
    for source in sources {
        let limits = SourceLimits::resolve(config, source, overrides)?;
        let scope = if source.kind == "filesystem" {
            let root = source
                .root
                .as_ref()
                .with_context(|| format!("source {} requires root", source.name))?;
            serde_json::to_value(connectors::filesystem_plan(
                root,
                &source.exclude,
                limits.max_documents,
                limits.max_bytes,
                Duration::from_secs(limits.max_seconds),
                false,
            )?)?
        } else {
            serde_json::json!({
                "inspection": "deferred",
                "reason": "plan mode never calls external connectors"
            })
        };
        println!(
            "{}",
            serde_json::json!({
                "source": source.name,
                "kind": source.kind,
                "enabled": source.enabled,
                "project": source.project,
                "limits": limits,
                "scope": scope,
            })
        );
    }
    Ok(())
}

impl SyncLock {
    pub(crate) fn acquire(path: &std::path::Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        configure_no_follow(&mut options);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(path)
            .with_context(|| format!("failed to open sync lock {}", path.display()))?;
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file(),
            "sync lock is not a regular file: {}",
            path.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            anyhow::ensure!(
                metadata.uid() == unsafe { libc::geteuid() },
                "sync lock is not owned by the current user: {}",
                path.display()
            );
            anyhow::ensure!(
                metadata.nlink() == 1,
                "sync lock has multiple hard links: {}",
                path.display()
            );
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        FileExt::try_lock_exclusive(&file).with_context(|| {
            format!(
                "another Cortana sync is already active (lock: {})",
                path.display()
            )
        })?;
        Ok(Self { _file: file })
    }
}

pub(crate) async fn sync_configured_sources(
    config: &Config,
    store: &Store,
    embedder: &dyn Embedder,
    selected: Option<&str>,
    reconcile: Reconcile,
    overrides: SyncOverrides,
    cancellation: &Cancellation,
) -> Result<()> {
    cleanup_connector_spools(&config.data_dir)?;
    let sources = config
        .sources
        .iter()
        .filter(|source| source.enabled && selected.is_none_or(|name| source.name == name))
        .collect::<Vec<_>>();
    if sources.is_empty() {
        anyhow::bail!("no enabled configured sources matched the selection");
    }
    let mut failures = Vec::new();
    for source in sources {
        let limits = SourceLimits::resolve(config, source, overrides)?;
        let canonical_source = canonical_source(source);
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
            cancellation,
            progress: Some(SyncProgress {
                store: store.clone(),
                run_id: run_id.clone(),
            }),
        };
        let result = async {
            let membership = if let Some(binding) = config.gitlab_projects.get(&source.name) {
                let refresh = store.begin_gitlab_permission_refresh(binding)?;
                store.validate_gitlab_sources(config)?;
                Some((
                    refresh,
                    read_gitlab_membership(config, source, binding, &control).await?,
                ))
            } else {
                None
            };
            let scope = sync_source_documents(
                config,
                store,
                embedder,
                source,
                &control,
                reconcile != Reconcile::Off,
            )
            .await?;
            control.check(&source.name)?;
            let outcome = if reconcile == Reconcile::Off {
                if !scope.seen.is_empty() {
                    store.clear_emptied_source(&canonical_source, &source.project)?;
                }
                SnapshotOutcome {
                    deleted: 0,
                    kept: 0,
                }
            } else {
                store.reconcile_snapshot(
                    &canonical_source,
                    &source.project,
                    &scope.seen,
                    reconcile == Reconcile::RemoveEmptied,
                )?
            };
            if let Some((refresh, snapshot)) = membership {
                control.check(&source.name)?;
                store.install_gitlab_membership(refresh, snapshot)?;
            }
            Ok::<_, anyhow::Error>((scope, outcome))
        }
        .await;
        let result = result.and_then(|(scope, outcome)| {
            store.finish_sync(
                &run_id,
                SyncRunStatus::Succeeded,
                Some(scope.documents),
                Some(scope.bytes),
                Some(outcome.deleted),
            )?;
            Ok((scope, outcome))
        });
        match result {
            Ok((scope, SnapshotOutcome { deleted, kept })) => {
                let kept_field = if kept > 0 {
                    format!(" kept={kept}")
                } else {
                    String::new()
                };
                println!(
                    "synced source={} deleted={deleted}{kept_field} secret_paths_skipped={}",
                    source.name, scope.secret_paths_skipped
                );
                if kept > 0 {
                    eprintln!(
                        "source {name} came back empty; its indexed documents were kept ({kept}). If it really is empty, remove them with: cortana sync --source {name:?} --remove-emptied",
                        name = source.name
                    );
                }
            }
            Err(error) => {
                let status = record_failed_sync(store, &run_id, &error);
                eprintln!(
                    "source sync failed: source={} status={} error={error:#}",
                    source.name,
                    status.as_str()
                );
                failures.push(source.name.clone());
            }
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "source sync failed for: {}",
        failures.join(", ")
    );
    Ok(())
}

async fn read_gitlab_membership(
    config: &Config,
    source: &SourceConfig,
    binding: &GitLabProjectBinding,
    control: &SourceControl<'_>,
) -> Result<GitLabMembershipSnapshot> {
    use std::io::Read;
    const MAX_MEMBERSHIP_BYTES: u64 = 2 * 1024 * 1024;
    let repository = source
        .repositories
        .first()
        .context("GitLab permission source has no project")?;
    let mut command = config.connectors.command.clone();
    anyhow::ensure!(
        !command.is_empty(),
        "GitLab membership requires a connector command"
    );
    command.extend([
        "gitlab-membership".into(),
        "--repo".into(),
        repository.clone(),
        "--project-id".into(),
        binding.project_id.to_string(),
    ]);
    if let Some(token_path) = &source.token {
        command.extend(["--token".into(), token_path.display().to_string()]);
    }
    if let Some(token_env) = &source.token_env {
        command.extend(["--token-env".into(), token_env.clone()]);
    }
    let (spool, diagnostics) = run_spooled_command(config, source, control, command).await?;
    let result = (|| {
        let mut payload = Vec::new();
        std::fs::File::open(&spool)?
            .take(MAX_MEMBERSHIP_BYTES + 1)
            .read_to_end(&mut payload)?;
        anyhow::ensure!(
            payload.len() as u64 <= MAX_MEMBERSHIP_BYTES,
            "GitLab membership response exceeds its byte limit"
        );
        serde_json::from_slice(&payload).context("connector emitted invalid GitLab membership JSON")
    })();
    let _ = std::fs::remove_file(&spool);
    let _ = std::fs::remove_file(&diagnostics);
    result
}

/// Record why a run ended. If the store cannot take that either, as on a full
/// disk, say so and leave the cause of the failure to the caller to report.
pub(crate) fn record_failed_sync(
    store: &Store,
    run_id: &str,
    error: &anyhow::Error,
) -> SyncRunStatus {
    let status = failure_status(error);
    if let Err(record) = store.finish_sync(run_id, status, None, None, None) {
        eprintln!("source sync status was not recorded: {record:#}");
    }
    status
}

pub(crate) fn failure_status(error: &anyhow::Error) -> SyncRunStatus {
    let message = format!("{error:#}").to_lowercase();
    if is_cancelled_status(&message) {
        SyncRunStatus::Cancelled
    } else if is_budget_exceeded(&message) {
        SyncRunStatus::BudgetExceeded
    } else {
        SyncRunStatus::Failed
    }
}

fn is_cancelled_status(message: &str) -> bool {
    message.contains("cancel")
}

pub(super) fn is_budget_exceeded(message: &str) -> bool {
    const BUDGET_EXCEEDED_MARKERS: [&str; 6] = [
        "budget",
        "safety bound",
        "timed out after",
        "timed out before",
        "exceeded duration budget",
        "connector timed out",
    ];

    BUDGET_EXCEEDED_MARKERS
        .into_iter()
        .any(|marker| message.contains(marker))
}
pub(crate) async fn sync_source_documents(
    config: &Config,
    store: &Store,
    embedder: &dyn Embedder,
    source: &SourceConfig,
    control: &SourceControl<'_>,
    reconcile: bool,
) -> Result<SyncScope> {
    if source.kind == "filesystem" {
        let root = source
            .root
            .as_ref()
            .with_context(|| format!("source {} requires root", source.name))?;
        let plan = connectors::filesystem_plan_with_options(
            root,
            &source.exclude,
            source.exclude_sensitive_files,
            control.limits.max_documents,
            control.limits.max_bytes,
            control.remaining(&source.name)?,
            !reconcile,
        )?;
        if source.exclude_sensitive_files {
            let source_identity = source.source.as_deref().unwrap_or(&source.name);
            let removed =
                store.delete_sensitive_source_documents(source_identity, &source.project)?;
            if removed > 0 {
                tracing::info!(
                    source = source.name,
                    removed,
                    "removed previously indexed sensitive-path documents"
                );
            }
        }
        tracing::info!(
            source = source.name,
            documents = plan.documents,
            bytes = plan.bytes,
            complete = plan.complete,
            "filesystem source passed ingestion preflight"
        );
        control.check(&source.name)?;
        let documents = connectors::filesystem_document_iter_with_options(
            root,
            source.source.as_deref().unwrap_or(&source.name),
            &source.project,
            &source.exclude,
            source.exclude_sensitive_files,
        )?;
        let mut seen = Vec::new();
        let mut batch = Vec::with_capacity(control.limits.batch_capacity());
        let mut content_bytes = 0_u64;
        for document in documents {
            control.check(&source.name)?;
            let mut document = document?;
            normalize_documents(std::slice::from_mut(&mut document), source);
            let document_bytes = u64::try_from(document.content.len()).unwrap_or(u64::MAX);
            if reconcile {
                content_bytes = content_bytes.saturating_add(document_bytes);
                anyhow::ensure!(
                    seen.len() < control.limits.max_documents,
                    "source {} exceeds the {} document budget",
                    source.name,
                    control.limits.max_documents
                );
                anyhow::ensure!(
                    content_bytes <= control.limits.max_bytes,
                    "source {} exceeds the {} byte budget",
                    source.name,
                    control.limits.max_bytes
                );
            } else if seen.len() >= control.limits.max_documents
                || content_bytes.saturating_add(document_bytes) > control.limits.max_bytes
            {
                // A bounded non-reconciling run stops at its budgets instead
                // of failing, mirroring the capped connector snapshot below:
                // the partial snapshot never deletes records absent from it.
                break;
            } else {
                content_bytes = content_bytes.saturating_add(document_bytes);
            }
            seen.push(document.source_id.clone());
            batch.push(document);
            if batch.len() >= control.limits.document_batch_size {
                ingest_documents_controlled(
                    store,
                    embedder,
                    std::mem::take(&mut batch),
                    &source.name,
                    source.secret_policy,
                    control,
                )
                .await?;
            }
        }
        if !batch.is_empty() {
            ingest_documents_controlled(
                store,
                embedder,
                batch,
                &source.name,
                source.secret_policy,
                control,
            )
            .await?;
        }
        return Ok(SyncScope {
            documents: seen.len(),
            bytes: content_bytes,
            secret_paths_skipped: plan.secret_paths_skipped,
            seen,
        });
    }

    // A capped connector snapshot is partial by definition, so upstream
    // document limiting is only ever applied to runs that will not reconcile.
    // Reconciliation runs keep the uncapped full snapshot so the fail-closed
    // validation below still rejects a source that exceeds its budget instead
    // of silently truncating and deleting the remainder of the index.
    let document_cap = (!reconcile).then_some(control.limits.max_documents);
    let (spool, diagnostics) =
        run_connector_to_spool(config, source, control, document_cap, false).await?;
    let binding = config.gitlab_projects.get(&source.name);
    let protected_acl = binding.map(|binding| vec![binding.acl()]);
    let result = async {
        let scope = validate_connector_spool(&spool, source, control)?;
        let reader = std::io::BufReader::new(
            std::fs::File::open(&spool)
                .with_context(|| format!("failed to open {}", spool.display()))?,
        );
        let mut seen = Vec::new();
        let mut batch = Vec::with_capacity(control.limits.batch_capacity());
        for line in reader.lines() {
            control.check(&source.name)?;
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let mut document: Document = serde_json::from_str(&line).with_context(|| {
                format!("connector {} emitted invalid Document JSONL", source.name)
            })?;
            normalize_documents(std::slice::from_mut(&mut document), source);
            if let Some((binding, acl)) = binding.zip(protected_acl.as_ref()) {
                anyhow::ensure!(
                    document
                        .source_id
                        .split_once(':')
                        .and_then(|(project_id, _)| project_id.parse::<i64>().ok())
                        == Some(binding.project_id),
                    "GitLab connector emitted a document from an unregistered project"
                );
                document.acl.clone_from(acl);
            } else {
                anyhow::ensure!(
                    document
                        .acl
                        .iter()
                        .all(|label| !label.starts_with(GITLAB_ACL_PREFIX)),
                    "connector emitted a reserved GitLab project ACL"
                );
            }
            seen.push(document.source_id.clone());
            batch.push(document);
            if batch.len() >= control.limits.document_batch_size {
                ingest_documents_controlled(
                    store,
                    embedder,
                    std::mem::take(&mut batch),
                    &source.name,
                    source.secret_policy,
                    control,
                )
                .await?;
            }
        }
        if !batch.is_empty() {
            ingest_documents_controlled(
                store,
                embedder,
                batch,
                &source.name,
                source.secret_policy,
                control,
            )
            .await?;
        }
        Ok(SyncScope {
            seen,
            secret_paths_skipped: 0,
            ..scope
        })
    }
    .await;
    let _ = std::fs::remove_file(&spool);
    let _ = std::fs::remove_file(&diagnostics);
    result
}

pub(crate) struct SyncScope {
    pub(super) seen: Vec<String>,
    pub(crate) documents: usize,
    pub(crate) bytes: u64,
    pub(crate) secret_paths_skipped: usize,
}

#[cfg(all(test, unix))]
mod lock_tests {
    use super::SyncLock;

    #[test]
    fn dropping_a_sync_guard_unlocks_even_with_a_duplicate_descriptor() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sync.lock");
        let first = SyncLock::acquire(&path).unwrap();
        let duplicate = first._file.try_clone().unwrap();
        drop(first);
        SyncLock::acquire(&path).expect("the completed operation must release its lock");
        drop(duplicate);
    }
}

#[cfg(test)]
mod configured_source_tests {
    use super::*;
    use cortana::embed::DeterministicEmbedder;

    #[tokio::test]
    async fn a_source_whose_failure_cannot_be_recorded_does_not_stop_the_others() {
        let directory = tempfile::tempdir().expect("temp directory");
        let notes = directory.path().join("notes");
        std::fs::create_dir(&notes).expect("source root");
        std::fs::write(notes.join("guide.md"), "synthetic guidance").expect("source file");
        let config = Config {
            data_dir: directory.path().join("data"),
            sources: vec![
                ad_hoc_filesystem_source(
                    directory.path().join("missing"),
                    "broken".into(),
                    "work".into(),
                    &[],
                ),
                ad_hoc_filesystem_source(notes, "notes".into(), "work".into(), &[]),
            ],
            ..Config::default()
        };
        let path = directory.path().join("store.sqlite3");
        let store = Store::open(&path).expect("store");
        rusqlite::Connection::open(&path)
            .and_then(|connection| {
                connection.execute_batch(
                    "CREATE TRIGGER full_disk BEFORE UPDATE OF status ON sync_runs
                     WHEN new.source = 'broken' AND new.status <> 'running'
                     BEGIN SELECT RAISE(FAIL, 'disk is full'); END",
                )
            })
            .expect("trigger");

        let error = sync_configured_sources(
            &config,
            &store,
            &DeterministicEmbedder::new(16),
            None,
            Reconcile::KeepEmptied,
            SyncOverrides::default(),
            &Cancellation::inert(),
        )
        .await
        .expect_err("one source failed");

        assert_eq!(error.to_string(), "source sync failed for: broken");
        let runs = store.stats().expect("stats").sync_runs;
        let notes = runs.iter().find(|run| run.source == "notes");
        assert_eq!(notes.map(|run| run.status.as_str()), Some("succeeded"));
    }
}
