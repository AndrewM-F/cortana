use super::*;

pub(super) async fn ready(State(state): State<AppState>) -> impl IntoResponse {
    ready_with_probe_timeout(state, READY_EMBEDDING_PROBE_TIMEOUT).await
}

pub(super) async fn runtime_status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<RuntimeStatusParams>,
) -> Result<Json<crate::supervisor::RuntimeStatus>, ApiError> {
    if !principal.is_owner() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "administrator scope required".into(),
        ));
    }
    let Some(path) = state.runtime_status_path else {
        if params.after == Some(0) {
            tokio::time::sleep(RUNTIME_STATUS_WAIT).await;
        }
        return Ok(Json(crate::supervisor::RuntimeStatus::default()));
    };
    let deadline = tokio::time::Instant::now() + RUNTIME_STATUS_WAIT;
    loop {
        let snapshot = read_runtime_status(path.clone()).await?;
        if params.after != Some(snapshot.updated_at_unix_seconds)
            || tokio::time::Instant::now() >= deadline
        {
            return Ok(Json(snapshot));
        }
        tokio::time::sleep_until(
            (tokio::time::Instant::now() + Duration::from_secs(3)).min(deadline),
        )
        .await;
    }
}

const RUNTIME_STATUS_WAIT: Duration = Duration::from_secs(24);

#[derive(Deserialize)]
pub(super) struct RuntimeStatusParams {
    after: Option<u64>,
}

async fn read_runtime_status(
    path: std::path::PathBuf,
) -> Result<crate::supervisor::RuntimeStatus, ApiError> {
    tokio::task::spawn_blocking(move || supervisor::read_status(&path))
        .await
        .map_err(|error| {
            tracing::warn!(%error, "runtime status reader failed");
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "runtime status unavailable".into(),
            )
        })?
        .map_err(|error| {
            tracing::warn!(%error, "runtime status could not be read");
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "runtime status unavailable".into(),
            )
        })
}

pub(super) async fn ready_with_probe_timeout(
    state: AppState,
    probe_timeout: Duration,
) -> impl IntoResponse {
    ready_with_probe_timeouts(state, READY_STORE_STATS_TIMEOUT, probe_timeout).await
}

async fn ready_with_probe_timeouts(
    state: AppState,
    store_timeout: Duration,
    probe_timeout: Duration,
) -> impl IntoResponse {
    let result = match store_probe_with_timeout(state.store.clone(), store_timeout).await {
        Ok(_) => probe_with_timeout(state.embedder.as_ref(), probe_timeout).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => (StatusCode::OK, Json(Health { status: "ready" })),
        Err(error) => {
            tracing::error!(%error, "readiness check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(Health {
                    status: "unavailable",
                }),
            )
        }
    }
}

async fn store_probe_with_timeout(store: Store, timeout: Duration) -> Result<()> {
    blocking_stats_with_timeout(move || store.probe(), timeout).await
}

async fn store_stats_with_timeout(store: Store, timeout: Duration) -> Result<StoreStats> {
    blocking_stats_with_timeout(move || store.stats(), timeout).await
}

async fn store_stats_scoped_with_timeout(
    store: Store,
    acl: Vec<String>,
    source_keys: HashSet<(String, String)>,
    timeout: Duration,
) -> Result<StoreStats> {
    blocking_stats_with_timeout(move || store.stats_scoped(&acl, &source_keys), timeout).await
}

async fn memory_stats_with_timeout(
    store: Store,
    principal_acl: Option<Vec<String>>,
    timeout: Duration,
) -> Result<crate::memory::MemoryStats> {
    blocking_stats_with_timeout(
        move || match principal_acl {
            Some(acl) => store.memory_stats_scoped(&acl),
            None => store.memory_stats(),
        },
        timeout,
    )
    .await
}

pub(super) async fn blocking_stats_with_timeout<F, T>(stats: F, timeout: Duration) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    let task = tokio::task::spawn_blocking(stats);
    match tokio::time::timeout(timeout, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(anyhow!("readiness stats probe worker failed: {error}")),
        Err(_) => Err(anyhow!("readiness stats probe timed out after {timeout:?}")),
    }
}

async fn probe_with_timeout(embedder: &dyn Embedder, timeout: Duration) -> Result<()> {
    match tokio::time::timeout(timeout, embedder.probe()).await {
        Ok(result) => result,
        Err(_) => Err(anyhow!(
            "embedding provider probe timed out after {timeout:?}"
        )),
    }
}

const MEMORY_STATS_UNAVAILABLE: &str =
    "memory statistics are temporarily unavailable; memory counts are not current";
const STATS_AND_MEMORY_STATS_DEGRADED: &str = "database statistics are temporarily stale and \
     memory statistics are unavailable; counts are not current";

pub(super) async fn status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Status>, ApiError> {
    let acl = principal.acl_labels();
    let owner = principal.is_owner();
    // Memory statistics do not depend on the ingestion snapshot, so they start
    // at once; a scoped principal's main statistics need the visible sync
    // sources, which come from the validation-state refresh. Main and memory
    // statistics use separate read-only connections, so the request waits for
    // the slower path, not the sum. (Core already reuses a snapshot until the database's
    // data_version changes, so a quiet store does not recompute either
    // aggregate.)
    let memory_stats = memory_stats_with_timeout(
        state.store.clone(),
        (!owner).then(|| principal.visible_acl()),
        READY_STORE_STATS_TIMEOUT,
    );
    // Refreshing reads the validation state files from disk.
    let ingestion = {
        let ingestion = state.ingestion.clone();
        run_store(move || ingestion.refreshed())
    };
    let main_stats = async {
        if owner {
            // The owner's statistics do not depend on the visible sources,
            // so they do not wait for the validation refresh either.
            let (ingestion, stats) = tokio::join!(
                ingestion,
                store_stats_with_timeout(state.store.clone(), READY_STORE_STATS_TIMEOUT)
            );
            return (ingestion, "owner".to_string(), stats);
        }
        let ingestion = ingestion.await.visible_to(&principal);
        let visible_sync_sources = ingestion.visible_sync_source_keys();
        let cache_key = {
            let mut source_keys = visible_sync_sources.iter().cloned().collect::<Vec<_>>();
            source_keys.sort();
            let fallback_key = format!("scoped:{acl:?}:{source_keys:?}");
            serde_json::to_string(&(acl.clone(), source_keys)).unwrap_or(fallback_key)
        };
        let stats = store_stats_scoped_with_timeout(
            state.store.clone(),
            acl,
            visible_sync_sources,
            READY_STORE_STATS_TIMEOUT,
        )
        .await;
        (ingestion, cache_key, stats)
    };
    let ((ingestion, cache_key, fresh_stats), memory) = tokio::join!(main_stats, memory_stats);
    let (stats, stats_stale, stats_age_seconds, mut stats_warning) = match fresh_stats {
        Ok(stats) => {
            state.cache_status_stats(cache_key.clone(), stats.clone());
            (stats, false, None, None)
        }
        Err(error) => match state.cached_status_stats(&cache_key) {
            Some(cached) => (
                cached.stats,
                true,
                Some(cached.captured_at.elapsed().as_secs()),
                Some(
                    "database statistics are temporarily stale; showing the last successful snapshot",
                ),
            ),
            None => return Err(status_stats_error(error).into()),
        },
    };
    let source_projects = if owner {
        stats
            .sources
            .iter()
            .map(|source| source.project.clone())
            .collect::<Vec<_>>()
    } else {
        let mut projects = ingestion
            .configured_sources
            .iter()
            .map(|source| source.project.clone())
            .collect::<Vec<_>>();
        projects.extend(stats.sources.iter().map(|source| source.project.clone()));
        projects
    };
    let visible_workspaces = if owner {
        state.workspaces.as_ref().clone()
    } else {
        let projects = source_projects
            .iter()
            .map(|project| project.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        state
            .workspaces
            .iter()
            .filter(|workspace| projects.contains(&workspace.id.to_ascii_lowercase()))
            .cloned()
            .collect()
    };
    let workspaces = fallback_workspaces(&visible_workspaces, source_projects);
    let counters = state.metrics.counters_for(&principal, owner);
    // Zero memory counts would read as "no memories"; say they are missing.
    let memory = memory.unwrap_or_else(|error| {
        tracing::warn!(%error, "memory statistics are unavailable for status");
        stats_warning = Some(stats_warning.map_or(MEMORY_STATS_UNAVAILABLE, |_| {
            STATS_AND_MEMORY_STATS_DEGRADED
        }));
        crate::memory::MemoryStats::default()
    });
    Ok(Json(Status {
        status: "ok",
        stats_stale,
        stats_age_seconds,
        stats_warning,
        uptime_seconds: state.metrics.uptime_seconds(),
        searches_total: counters.searches,
        contexts_total: counters.contexts,
        answers_total: counters.answers,
        errors_total: counters.errors,
        retrieval_fallbacks_total: counters.retrieval_fallbacks,
        index_generation: stats.embedding_generation_id(),
        query: state.answer.status(),
        ingestion,
        workspaces,
        memory,
        stats,
    }))
}

pub(super) fn fallback_workspaces(
    configured: &[WorkspaceConfig],
    source_projects: impl IntoIterator<Item = String>,
) -> Vec<WorkspaceConfig> {
    if !configured.is_empty() {
        // Explicit configuration is authoritative. Never silently hide a
        // workspace (and its source assignment) from the operator UI.
        return configured.to_vec();
    }
    // The id is sent back as the project filter, which is exact, so it keeps
    // the spelling the documents are stored under.
    let mut project_ids: BTreeSet<String> = source_projects
        .into_iter()
        .filter(|project| !project.is_empty())
        .collect();
    let spellings = project_ids.clone();
    // "notes" is shown as "Notes", unless that is another project.
    let name = |project: &str| {
        let name = title_case(project);
        if spellings.contains(&name) {
            project.to_string()
        } else {
            name
        }
    };
    let mut workspaces = Vec::new();

    for core in ["work", "personal", "special"] {
        let (matching, other): (BTreeSet<_>, _) = project_ids
            .into_iter()
            .partition(|project| project.eq_ignore_ascii_case(core));
        project_ids = other;
        for project in matching {
            workspaces.push(WorkspaceConfig {
                name: name(&project),
                id: project,
                account_label: None,
                color: None,
            });
        }
    }
    for project in project_ids {
        if workspaces.len() >= MAX_VISIBLE_WORKSPACES {
            break;
        }
        workspaces.push(WorkspaceConfig {
            id: project.clone(),
            name: name(&project),
            account_label: None,
            color: None,
        });
    }

    if !workspaces.is_empty() {
        return workspaces;
    }

    ["work", "personal", "special"]
        .into_iter()
        .map(|id| WorkspaceConfig {
            id: id.to_string(),
            name: title_case(id),
            account_label: None,
            color: None,
        })
        .collect()
}

fn title_case(value: &str) -> String {
    let mut characters = value.chars();
    characters
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + characters.as_str())
        .unwrap_or_default()
}

pub(super) async fn metrics(
    State(state): State<AppState>,
    Extension(_principal): Extension<Principal>,
) -> Result<impl IntoResponse, ApiError> {
    let stats = store_stats_with_timeout(state.store.clone(), READY_STORE_STATS_TIMEOUT)
        .await
        .map_err(internal_error)?;
    let body = format!(
        "# HELP cortana_uptime_seconds Process uptime in seconds.\n\
         # TYPE cortana_uptime_seconds gauge\n\
         cortana_uptime_seconds {}\n\
         # HELP cortana_documents Indexed canonical documents.\n\
         # TYPE cortana_documents gauge\n\
         cortana_documents {}\n\
         # HELP cortana_chunks Indexed evidence chunks.\n\
         # TYPE cortana_chunks gauge\n\
         cortana_chunks {}\n\
         # HELP cortana_embedding_cache_entries Persisted embedding cache entries.\n\
         # TYPE cortana_embedding_cache_entries gauge\n\
         cortana_embedding_cache_entries {}\n\
         # HELP cortana_embedding_cache_hits_total Persisted embedding cache hits.\n\
         # TYPE cortana_embedding_cache_hits_total counter\n\
         cortana_embedding_cache_hits_total {}\n\
         # HELP cortana_query_cache_entries Persisted planned-answer cache entries.\n\
         # TYPE cortana_query_cache_entries gauge\n\
         cortana_query_cache_entries {}\n\
         # HELP cortana_query_cache_hits_total Persisted planned-answer cache hits.\n\
         # TYPE cortana_query_cache_hits_total counter\n\
         cortana_query_cache_hits_total {}\n\
         # HELP cortana_search_requests_total Raw evidence search requests.\n\
         # TYPE cortana_search_requests_total counter\n\
         cortana_search_requests_total {}\n\
         # HELP cortana_context_requests_total Context bundle requests.\n\
         # TYPE cortana_context_requests_total counter\n\
         cortana_context_requests_total {}\n\
         # HELP cortana_answer_requests_total Planned answer requests.\n\
         # TYPE cortana_answer_requests_total counter\n\
         cortana_answer_requests_total {}\n\
         # HELP cortana_query_errors_total Query pipeline errors.\n\
         # TYPE cortana_query_errors_total counter\n\
         cortana_query_errors_total {}\n\
         # HELP cortana_retrieval_fallbacks_total Queries that used lexical retrieval because the embedding provider was unavailable or timed out.\n\
         # TYPE cortana_retrieval_fallbacks_total counter\n\
         cortana_retrieval_fallbacks_total {}\n",
        state.metrics.uptime_seconds(),
        stats.documents,
        stats.chunks,
        stats.embedding_cache_entries,
        stats.embedding_cache_hits,
        stats.query_cache_entries,
        stats.query_cache_hits,
        state.metrics.searches.load(Ordering::Relaxed),
        state.metrics.contexts.load(Ordering::Relaxed),
        state.metrics.answers.load(Ordering::Relaxed),
        state.metrics.errors.load(Ordering::Relaxed),
        state.metrics.retrieval_fallbacks.load(Ordering::Relaxed),
    );
    Ok(([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body))
}
