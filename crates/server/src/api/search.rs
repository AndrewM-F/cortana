use super::*;

pub(super) async fn answer(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<AnswerRequest>,
) -> Result<Json<AnswerResponse>, ApiError> {
    validate_retrieval_scope(request.project.as_deref(), request.source.as_deref())?;
    validate_query(&request.query)?;
    let started = Instant::now();
    let project = request.project.clone();
    let source = request.source.clone();
    state.metrics.record(&principal, PrincipalMetric::Answer);
    let visible_acl = principal.visible_acl();
    let memory_acl = principal
        .has_scope(MEMORY_SCOPE)
        .then_some(visible_acl.as_slice());
    let result = if principal.is_owner() && memory_acl.is_some() {
        state
            .answer
            .answer_scoped_with_memory_as_owner(request, &visible_acl)
            .await
    } else {
        state
            .answer
            .answer_scoped_with_memory(request, &visible_acl, memory_acl)
            .await
    };
    let (outcome, count) = match &result {
        Ok(response) => {
            if response.retrieval_degraded {
                state
                    .metrics
                    .record(&principal, PrincipalMetric::RetrievalFallback);
            }
            (
                if response.retrieval_degraded {
                    "degraded"
                } else {
                    "succeeded"
                },
                Some(
                    response
                        .evidence
                        .len()
                        .saturating_add(response.memories.len()),
                ),
            )
        }
        Err(_) => ("failed", None),
    };
    record_audit(
        &state,
        &principal,
        "answer",
        project.as_deref(),
        source.as_deref(),
        outcome,
        count,
        started,
    );
    result.map(Json).map_err(|error| {
        state.metrics.record(&principal, PrincipalMetric::Error);
        ApiError::from(internal_error(error))
    })
}

pub(super) async fn search(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<SearchRequest>,
) -> Result<Response, ApiError> {
    validate_retrieval_scope(request.project.as_deref(), request.source.as_deref())?;
    validate_query(&request.query)?;
    let started = Instant::now();
    state.metrics.record(&principal, PrincipalMetric::Search);
    let acl = principal.visible_acl();
    match retrieval::retrieve_scoped_with_reranker(
        &state.store,
        &state.embedder,
        &request.query,
        request.project.as_deref(),
        request.source.as_deref(),
        request.limit.min(50),
        &acl,
        state.retrieval_tuning,
        state.reranker.as_deref(),
    )
    .await
    {
        Ok(retrieval) => {
            if retrieval.degraded() {
                state
                    .metrics
                    .record(&principal, PrincipalMetric::RetrievalFallback);
            }
            let mut response = Json(&retrieval.evidence).into_response();
            response.headers_mut().insert(
                "x-cortana-retrieval-mode",
                HeaderValue::from_static(retrieval.mode.as_str()),
            );
            response.headers_mut().insert(
                "x-cortana-retrieval-degraded",
                HeaderValue::from_static(if retrieval.degraded() {
                    "true"
                } else {
                    "false"
                }),
            );
            response.headers_mut().insert(
                "x-cortana-retrieval-ranking",
                HeaderValue::from_static(retrieval.diagnostics.contract_version),
            );
            for (name, value) in [
                (
                    "x-cortana-retrieval-candidates",
                    retrieval.diagnostics.fused_candidates,
                ),
                (
                    "x-cortana-retrieval-deduplicated",
                    retrieval.diagnostics.deduplicated_candidates,
                ),
                (
                    "x-cortana-retrieval-returned",
                    retrieval.diagnostics.returned,
                ),
            ] {
                if let Ok(value) = HeaderValue::try_from(value.to_string()) {
                    response.headers_mut().insert(name, value);
                }
            }
            record_audit(
                &state,
                &principal,
                "search",
                request.project.as_deref(),
                request.source.as_deref(),
                if retrieval.degraded() {
                    "degraded"
                } else {
                    "succeeded"
                },
                Some(retrieval.evidence.len()),
                started,
            );
            Ok(response)
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "search",
                request.project.as_deref(),
                request.source.as_deref(),
                "failed",
                None,
                started,
            );
            state.metrics.record(&principal, PrincipalMetric::Error);
            Err(internal_error(error).into())
        }
    }
}

pub(super) async fn context(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<ContextRequest>,
) -> Result<Json<ContextBundle>, ApiError> {
    validate_retrieval_scope(request.project.as_deref(), request.source.as_deref())?;
    validate_query(&request.query)?;
    let started = Instant::now();
    state.metrics.record(&principal, PrincipalMetric::Context);
    let acl = principal.visible_acl();
    // Memory recall and the revision reads are synchronous SQLite work that
    // does not depend on retrieval: run them on the blocking pool while
    // retrieval embeds the query and ranks evidence.
    let include_memory = principal.has_scope(MEMORY_SCOPE);
    let memory_work = {
        let store = state.store.clone();
        let query = request.query.clone();
        let project = request.project.clone();
        let limit = request.limit.min(crate::memory::MAX_MEMORY_RECALL_LIMIT);
        let owner = principal.is_owner();
        let acl = acl.clone();
        run_store(move || {
            let memories = if !include_memory {
                Vec::new()
            } else {
                let recalled = if owner {
                    store.recall_memories_as_owner(&query, project.as_deref(), None, limit)
                } else {
                    store.recall_memories(&query, project.as_deref(), None, limit, &acl)
                };
                recalled.unwrap_or_else(|error| {
                    tracing::warn!(
                        %error,
                        "native memory recall unavailable while building context"
                    );
                    Vec::new()
                })
            };
            let memory_revision = include_memory.then(|| store.memory_revision()).transpose();
            (memories, memory_revision, store.corpus_revision())
        })
    };
    let retrieval_work = retrieval::retrieve_scoped_with_reranker(
        &state.store,
        &state.embedder,
        &request.query,
        request.project.as_deref(),
        request.source.as_deref(),
        request.limit.min(50),
        &acl,
        state.retrieval_tuning,
        state.reranker.as_deref(),
    );
    let (retrieval, (memories, memory_revision, corpus_revision)) =
        tokio::join!(retrieval_work, memory_work);
    let retrieval = match retrieval {
        Ok(retrieval) => retrieval,
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "context",
                request.project.as_deref(),
                request.source.as_deref(),
                "failed",
                None,
                started,
            );
            state.metrics.record(&principal, PrincipalMetric::Error);
            return Err(internal_error(error).into());
        }
    };
    if retrieval.degraded() {
        state
            .metrics
            .record(&principal, PrincipalMetric::RetrievalFallback);
    }
    record_audit(
        &state,
        &principal,
        "context",
        request.project.as_deref(),
        request.source.as_deref(),
        if retrieval.degraded() {
            "degraded"
        } else {
            "succeeded"
        },
        Some(retrieval.evidence.len().saturating_add(memories.len())),
        started,
    );
    let memory_revision = memory_revision.map_err(internal_error)?;
    let corpus_revision = corpus_revision.map_err(internal_error)?;
    let max_tokens = request.max_tokens.unwrap_or(state.context_tokens);
    let bundle = context_bundle::build_with_score_floor(
        &request.query,
        &retrieval.evidence,
        &memories,
        max_tokens,
        retrieval.mode.as_str(),
        retrieval.warning.as_deref(),
        state.retrieval_tuning.minimum_fused_score,
    )
    .with_metadata(context_bundle::metadata(
        context_bundle::ContextMetadataInput {
            token_budget: max_tokens,
            corpus_revision,
            memory_revision,
            embedding_fingerprint: Some(state.embedder.fingerprint()),
            project: request.project.as_deref(),
            source: request.source.as_deref(),
            acl: &acl,
            retrieval_warning: retrieval.warning.as_deref(),
        },
    ));
    Ok(Json(bundle))
}
