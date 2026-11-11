use super::*;

pub(crate) async fn search(
    store: &Store,
    embedder: &dyn Embedder,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
) -> Result<()> {
    let embedding = embedder.embed(&[query.to_string()]).await?.remove(0);
    let evidence = retrieval::search(store, query, &embedding, project, source, limit)?;
    let mut stdout = std::io::BufWriter::new(std::io::stdout());
    serde_json::to_writer_pretty(&mut stdout, &evidence)?;
    writeln!(stdout)?;
    Ok(())
}

pub(crate) async fn context_bundle(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    max_tokens: usize,
) -> Result<ContextBundle> {
    let evidence = retrieval::retrieve(store, embedder, query, project, source, limit).await?;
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
    Ok(context::build_with_retrieval_and_memory(
        query, &evidence, &memories, max_tokens, "hybrid", None,
    )
    .with_metadata(context::metadata(context::ContextMetadataInput {
        token_budget: max_tokens,
        corpus_revision: store.corpus_revision()?,
        memory_revision: Some(store.memory_revision()?),
        embedding_fingerprint: Some(embedder.fingerprint()),
        project,
        source,
        acl: &["*".into()],
        retrieval_warning: None,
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
