use super::*;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn search(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    tuning: retrieval::RetrievalTuning,
    reranker: Option<&dyn cortana::rerank::Reranker>,
) -> Result<()> {
    let retrieved = retrieval::retrieve_scoped_with_reranker(
        store,
        embedder,
        query,
        project,
        source,
        limit,
        &["*".into()],
        tuning,
        reranker,
    )
    .await?;
    if let Some(warning) = &retrieved.warning {
        tracing::warn!(%warning, "CLI search uses degraded retrieval");
    }
    let evidence = retrieved.evidence;
    let mut stdout = std::io::BufWriter::new(std::io::stdout());
    serde_json::to_writer_pretty(&mut stdout, &evidence)?;
    writeln!(stdout)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn context_bundle(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    max_tokens: usize,
    tuning: retrieval::RetrievalTuning,
    reranker: Option<&dyn cortana::rerank::Reranker>,
) -> Result<ContextBundle> {
    let retrieved = retrieval::retrieve_scoped_with_reranker(
        store,
        embedder,
        query,
        project,
        source,
        limit,
        &["*".into()],
        tuning,
        reranker,
    )
    .await?;
    let memories = store
        .recall_memories(
            query,
            project,
            None,
            limit.min(cortana::memory::MAX_MEMORY_RECALL_LIMIT),
            &["*".into()],
        )
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "native memory recall unavailable while building CLI context");
            Vec::new()
        });
    Ok(context::build_with_score_floor(
        query,
        &retrieved.evidence,
        &memories,
        max_tokens,
        retrieved.mode.as_str(),
        retrieved.warning.as_deref(),
        tuning.minimum_fused_score,
    )
    .with_metadata(context::metadata(context::ContextMetadataInput {
        token_budget: max_tokens,
        corpus_revision: store.corpus_revision()?,
        memory_revision: Some(store.memory_revision()?),
        embedding_fingerprint: Some(embedder.fingerprint()),
        project,
        source,
        acl: &["*".into()],
        retrieval_warning: retrieved.warning.as_deref(),
    })))
}

/// Metadata-only audit trail for CLI context requests. The query text and
/// evidence content are never written, and an unavailable audit store never
/// fails the command.
pub(crate) fn record_cli_context_audit(
    store: &Store,
    max_events: usize,
    project: Option<&str>,
    source: Option<&str>,
    outcome: &str,
    result_count: Option<usize>,
    started: Instant,
) {
    if let Err(error) = store.record_audit(
        "local-cli",
        "local-cli/context",
        project,
        source,
        outcome,
        result_count,
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        max_events,
    ) {
        tracing::warn!(%error, "CLI context audit write failed");
    }
}
