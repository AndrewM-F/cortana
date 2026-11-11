use super::*;

pub(super) async fn remember_memory(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<MemoryRememberRequest>,
) -> Result<Json<crate::memory::MemoryRecord>, ApiError> {
    let started = Instant::now();
    if request.project.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "project must not be empty".into(),
        ));
    }
    let requested_acl = request.acl.unwrap_or_default();
    let visible_acl = principal.visible_acl();
    let acl = if principal.is_owner() {
        requested_acl
    } else if requested_acl.is_empty() {
        visible_acl.clone()
    } else if requested_acl
        .iter()
        .all(|label| visible_acl.iter().any(|visible| visible == label))
    {
        requested_acl
    } else {
        record_audit(
            &state,
            &principal,
            "memory.remember",
            Some(&request.project),
            None,
            "forbidden",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "memory ACL exceeds principal visibility".into(),
        ));
    };
    let axes = crate::memory::MemoryAxes::with_overrides(
        &request.kind,
        request.content_type.as_deref(),
        request.retention_tier.as_deref(),
        request.scope.as_deref(),
    )
    .map_err(|error| (StatusCode::UNPROCESSABLE_ENTITY, error.to_string()))?;
    let input = MemoryInput {
        kind: request.kind,
        project: request.project.clone(),
        title: request.title,
        content: request.content,
        source: request.source.unwrap_or_else(|| "agent".into()),
        source_id: request.source_id.unwrap_or_default(),
        dedupe_key: request.dedupe_key,
        confidence: request
            .confidence
            .unwrap_or(state.memory_defaults.confidence),
        importance: request
            .importance
            .unwrap_or(state.memory_defaults.importance),
        acl,
        provenance: request.provenance.unwrap_or_else(|| {
            serde_json::json!({
                "principal": principal.name,
                "interface": "http"
            })
        }),
        supersedes_id: request.supersedes_id,
        valid_until: request.valid_until,
    };
    match state
        .store
        .remember_scoped_with_axes(&input, &visible_acl, principal.is_owner(), axes)
    {
        Ok(memory) => {
            record_audit(
                &state,
                &principal,
                "memory.remember",
                Some(&memory.project),
                Some(&memory.source),
                "succeeded",
                Some(1),
                started,
            );
            Ok(Json(memory))
        }
        Err(error) if crate::memory::is_authorization_error(&error) => {
            record_audit(
                &state,
                &principal,
                "memory.remember",
                Some(&input.project),
                Some(&input.source),
                "forbidden",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "memory ACL denied".into(),
            ))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.remember",
                Some(&input.project),
                Some(&input.source),
                "invalid",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.to_string(),
            ))
        }
    }
}

pub(super) async fn recall_memories(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<MemoryRecallRequest>,
) -> Result<Json<Vec<crate::memory::MemorySearchResult>>, ApiError> {
    if !principal.has_scope(MEMORY_SCOPE) {
        record_audit(
            &state,
            &principal,
            "memory.recall",
            request.project.as_deref(),
            None,
            "forbidden",
            None,
            Instant::now(),
        );
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "memory scope required".into(),
        ));
    }
    validate_query(&request.query)?;
    validate_retrieval_scope(request.project.as_deref(), None)?;
    let started = Instant::now();
    let recalled = if principal.is_owner() {
        state.store.recall_memories_with_axes_as_owner(
            &request.query,
            request.project.as_deref(),
            request.kind.as_deref(),
            request.content_type.as_deref(),
            request.retention_tier.as_deref(),
            request.scope.as_deref(),
            request
                .limit
                .clamp(1, crate::memory::MAX_MEMORY_RECALL_LIMIT),
        )
    } else {
        state.store.recall_memories_with_axes(
            &request.query,
            request.project.as_deref(),
            request.kind.as_deref(),
            request.content_type.as_deref(),
            request.retention_tier.as_deref(),
            request.scope.as_deref(),
            request
                .limit
                .clamp(1, crate::memory::MAX_MEMORY_RECALL_LIMIT),
            &principal.visible_acl(),
        )
    };
    match recalled {
        Ok(memories) => {
            record_audit(
                &state,
                &principal,
                "memory.recall",
                request.project.as_deref(),
                None,
                "succeeded",
                Some(memories.len()),
                started,
            );
            Ok(Json(memories))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.recall",
                request.project.as_deref(),
                None,
                "failed",
                None,
                started,
            );
            Err(internal_error(error).into())
        }
    }
}

pub(super) async fn propose_memory_candidate(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<MemoryCandidateRequest>,
) -> Result<Json<crate::observation::ObservationCandidate>, ApiError> {
    let started = Instant::now();
    let requested_acl = request.acl.unwrap_or_default();
    let visible_acl = principal.visible_acl();
    let acl = if principal.is_owner() {
        requested_acl
    } else if requested_acl.is_empty() {
        visible_acl.clone()
    } else if requested_acl
        .iter()
        .all(|label| visible_acl.iter().any(|visible| visible == label))
    {
        requested_acl
    } else {
        record_audit(
            &state,
            &principal,
            "memory.candidate.create",
            Some(&request.project),
            Some(&request.source),
            "forbidden",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "candidate ACL exceeds principal visibility".into(),
        ));
    };
    let input = ObservationCandidateInput {
        observation_kind: request.observation_kind,
        content_type: request.content_type,
        retention_tier: request.retention_tier,
        scope: request.scope,
        project: request.project.clone(),
        title: request.title,
        content: request.content,
        source: request.source,
        source_id: request.source_id,
        dedupe_key: request.dedupe_key,
        confidence: request.confidence,
        importance: request.importance,
        sensitivity: request.sensitivity,
        acl,
        provenance: request.provenance,
        expires_at: request.expires_at,
    };
    let result = state.store.propose_memory_candidate(
        &input,
        &principal.name,
        &visible_acl,
        principal.is_owner(),
    );
    match result {
        Ok(candidate) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.create",
                Some(&candidate.project),
                Some(&candidate.source),
                "succeeded",
                Some(1),
                started,
            );
            Ok(Json(candidate))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.create",
                Some(&input.project),
                Some(&input.source),
                "rejected",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.to_string(),
            ))
        }
    }
}

pub(super) async fn list_memory_candidates(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<MemoryCandidateListParams>,
) -> Result<
    Json<crate::store::BoundedMemoryCandidates<crate::store::MemoryCandidateReview>>,
    ApiError,
> {
    let started = Instant::now();
    match state.store.list_memory_candidate_reviews(
        params.project.as_deref(),
        params.observation_kind.as_deref(),
        params.scope.as_deref(),
        params.limit,
        &principal.name,
        &principal.visible_acl(),
        principal.is_owner(),
        params.query.as_deref(),
        params.status.as_deref(),
    ) {
        Ok(page) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.list",
                params.project.as_deref(),
                None,
                "succeeded",
                Some(page.candidates.len()),
                started,
            );
            Ok(Json(page))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.list",
                params.project.as_deref(),
                None,
                "failed",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.to_string(),
            ))
        }
    }
}

pub(super) async fn export_memory_candidates(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<MemoryCandidateListParams>,
) -> Result<
    Json<crate::store::BoundedMemoryCandidates<crate::observation::ObservationCandidate>>,
    ApiError,
> {
    let started = Instant::now();
    match state.store.export_memory_candidates_page(
        params.project.as_deref(),
        params.observation_kind.as_deref(),
        params.scope.as_deref(),
        params.limit,
        &principal.name,
        &principal.visible_acl(),
        principal.is_owner(),
    ) {
        Ok(page) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.export",
                params.project.as_deref(),
                None,
                "succeeded",
                Some(page.candidates.len()),
                started,
            );
            Ok(Json(page))
        }
        Err(error) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            error.to_string(),
        )),
    }
}

pub(super) async fn reflect_memory(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<crate::reflection::ReflectRequest>,
) -> Result<Json<crate::reflection::ReflectResponse>, ApiError> {
    let started = Instant::now();
    if !principal.has_scope(MEMORY_SCOPE) {
        record_audit(
            &state,
            &principal,
            "memory.reflect",
            request.project.as_deref(),
            request.source.as_deref(),
            "forbidden",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "memory scope required".into(),
        ));
    }
    match crate::reflection::reflect_authorized(
        &state.store,
        &state.embedder,
        &request,
        &principal.visible_acl(),
        principal.is_owner(),
    )
    .await
    {
        Ok(response) => {
            record_audit(
                &state,
                &principal,
                "memory.reflect",
                request.project.as_deref(),
                request.source.as_deref(),
                "succeeded",
                Some(response.metrics.memories_included),
                started,
            );
            Ok(Json(response))
        }
        Err(error) if crate::memory::is_authorization_error(&error) => {
            record_audit(
                &state,
                &principal,
                "memory.reflect",
                request.project.as_deref(),
                request.source.as_deref(),
                "forbidden",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "reflection scope denied".into(),
            ))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.reflect",
                request.project.as_deref(),
                request.source.as_deref(),
                "failed",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.to_string(),
            ))
        }
    }
}

pub(super) async fn cancel_memory_candidate(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    update_memory_candidate(&state, &principal, &id, false).await
}

pub(super) async fn redact_memory_candidate(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    update_memory_candidate(&state, &principal, &id, true).await
}

pub(super) async fn edit_memory_candidate(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<MemoryCandidateEditRequest>,
) -> Result<Json<crate::observation::ObservationCandidate>, ApiError> {
    let started = Instant::now();
    match state.store.edit_memory_candidate_scoped(
        &id,
        &request.title,
        &request.content,
        &principal.name,
        &principal.visible_acl(),
        principal.is_owner(),
    ) {
        Ok(Some(candidate)) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.edit",
                Some(&candidate.project),
                Some(&candidate.source),
                "succeeded",
                Some(1),
                started,
            );
            Ok(Json(candidate))
        }
        Ok(None) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.edit",
                None,
                None,
                "not_found",
                Some(0),
                started,
            );
            Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "pending candidate not found".into(),
            ))
        }
        Err(error)
            if crate::memory::is_authorization_error(&error)
                || error.to_string() == "candidate ACL denied" =>
        {
            record_audit(
                &state,
                &principal,
                "memory.candidate.edit",
                None,
                None,
                "forbidden",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "candidate ACL denied".into(),
            ))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.edit",
                None,
                None,
                "failed",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.to_string(),
            ))
        }
    }
}

pub(super) async fn mark_memory_candidate_working(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<crate::observation::ObservationCandidate>, ApiError> {
    let started = Instant::now();
    match state.store.set_memory_candidate_working_scoped(
        &id,
        &principal.name,
        &principal.visible_acl(),
        principal.is_owner(),
    ) {
        Ok(Some(candidate)) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.working",
                Some(&candidate.project),
                Some(&candidate.source),
                "succeeded",
                Some(1),
                started,
            );
            Ok(Json(candidate))
        }
        Ok(None) => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "pending candidate not found".into(),
        )),
        Err(error)
            if crate::memory::is_authorization_error(&error)
                || error.to_string() == "candidate ACL denied" =>
        {
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "candidate ACL denied".into(),
            ))
        }
        Err(error) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            error.to_string(),
        )),
    }
}

pub(super) async fn retry_memory_candidate(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let started = Instant::now();
    match state.store.retry_memory_candidate_scoped(
        &id,
        &principal.name,
        &principal.visible_acl(),
        principal.is_owner(),
    ) {
        Ok(true) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.retry",
                None,
                None,
                "queued",
                Some(1),
                started,
            );
            Ok(Json(
                serde_json::json!({ "id": id, "status": "queued", "updated": true }),
            ))
        }
        Ok(false) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "candidate has no dead-letter job to retry".into(),
        )),
        Err(error)
            if crate::memory::is_authorization_error(&error)
                || error.to_string() == "candidate ACL denied" =>
        {
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "candidate ACL denied".into(),
            ))
        }
        Err(error) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            error.to_string(),
        )),
    }
}

pub(super) async fn pause_memory_consolidation(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<serde_json::Value>, ApiError> {
    update_memory_consolidation_control(&state, &principal, true)
}

pub(super) async fn memory_consolidation_status(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let paused = state
        .store
        .memory_consolidation_paused()
        .map_err(internal_error)?;
    Ok(Json(serde_json::json!({
        "paused": paused,
        "can_control": principal.is_owner()
    })))
}

pub(super) async fn resume_memory_consolidation(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<serde_json::Value>, ApiError> {
    update_memory_consolidation_control(&state, &principal, false)
}

fn update_memory_consolidation_control(
    state: &AppState,
    principal: &Principal,
    pause: bool,
) -> Result<Json<serde_json::Value>, ApiError> {
    let started = Instant::now();
    if !principal.is_owner() {
        record_audit(
            state,
            principal,
            if pause {
                "memory.consolidation.pause"
            } else {
                "memory.consolidation.resume"
            },
            None,
            None,
            "forbidden",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "consolidation control requires owner authorization".into(),
        ));
    }
    let changed = if pause {
        state.store.pause_memory_consolidation()
    } else {
        state.store.resume_memory_consolidation()
    }
    .map_err(internal_error)?;
    record_audit(
        state,
        principal,
        if pause {
            "memory.consolidation.pause"
        } else {
            "memory.consolidation.resume"
        },
        None,
        None,
        "succeeded",
        Some(changed),
        started,
    );
    Ok(Json(serde_json::json!({
        "status": if pause { "paused" } else { "resumed" },
        "changed": changed
    })))
}

pub(super) async fn classify_memory_candidate(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<crate::classification::CandidateClassification>, ApiError> {
    let started = Instant::now();
    if !principal.has_scope(MEMORY_SCOPE) {
        record_audit(
            &state,
            &principal,
            "memory.candidate.classify",
            None,
            None,
            "forbidden",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "memory scope required".into(),
        ));
    }
    match state.store.classify_memory_candidate(
        &id,
        &principal.name,
        &principal.visible_acl(),
        principal.is_owner(),
    ) {
        Ok(result) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.classify",
                None,
                None,
                "succeeded",
                Some(1),
                started,
            );
            Ok(Json(result))
        }
        Err(error)
            if crate::memory::is_authorization_error(&error)
                || error.to_string() == "candidate ACL denied" =>
        {
            record_audit(
                &state,
                &principal,
                "memory.candidate.classify",
                None,
                None,
                "forbidden",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "candidate ACL denied".into(),
            ))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.classify",
                None,
                None,
                "failed",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.to_string(),
            ))
        }
    }
}

pub(super) async fn consolidate_memory_candidate(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<MemoryConsolidationRequest>,
) -> Result<Json<crate::consolidation::ConsolidationOutcome>, ApiError> {
    let started = Instant::now();
    if !principal.has_scope(MEMORY_SCOPE) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "memory scope required".into(),
        ));
    }
    let result = if request.action.as_deref() == Some("supersede") {
        if !request.explicit_approval {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "explicit approval is required for supersession".into(),
            ));
        }
        state.store.supersede_memory_candidate(
            &id,
            &request.policy,
            &principal.name,
            &principal.visible_acl(),
            principal.is_owner(),
        )
    } else if request.action.is_some() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "unsupported consolidation action".into(),
        ));
    } else {
        state.store.consolidate_memory_candidate(
            &id,
            &request.policy,
            &principal.name,
            &principal.visible_acl(),
            principal.is_owner(),
            request.explicit_approval,
        )
    };
    match result {
        Ok(outcome) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.consolidate",
                None,
                None,
                &outcome.status,
                Some(1),
                started,
            );
            if principal.is_owner() && request.policy.enabled {
                let store = state.store.clone();
                let policy = request.policy.clone();
                let principal_name = principal.name.clone();
                let principal_acl = principal.visible_acl();
                tokio::task::spawn_blocking(move || {
                    if let Err(error) = store.process_pending_memory_consolidation(
                        &policy,
                        &principal_name,
                        &principal_acl,
                        true,
                        policy.max_queue,
                    ) {
                        tracing::warn!(%error, "memory consolidation recovery worker failed");
                        let _ = store.record_audit(
                            &principal_name,
                            "memory.consolidation.recovery",
                            None,
                            Some("candidate"),
                            "failed",
                            None,
                            0,
                            10_000,
                        );
                    }
                });
            }
            Ok(Json(outcome))
        }
        Err(error) if crate::memory::is_authorization_error(&error) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.consolidate",
                None,
                None,
                "denied",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "candidate consolidation denied".into(),
            ))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.candidate.consolidate",
                None,
                None,
                "failed",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.to_string(),
            ))
        }
    }
}
async fn update_memory_candidate(
    state: &AppState,
    principal: &Principal,
    id: &str,
    redact: bool,
) -> Result<Json<serde_json::Value>, ApiError> {
    let started = Instant::now();
    let action = if redact {
        "memory.candidate.redact"
    } else {
        "memory.candidate.cancel"
    };
    let result = if redact {
        state.store.redact_memory_candidate_scoped(
            id,
            &principal.name,
            &principal.visible_acl(),
            principal.is_owner(),
        )
    } else {
        state.store.cancel_memory_candidate_scoped(
            id,
            &principal.name,
            &principal.visible_acl(),
            principal.is_owner(),
        )
    };
    match result {
        Ok(true) => {
            record_audit(
                state,
                principal,
                action,
                None,
                None,
                "succeeded",
                Some(1),
                started,
            );
            Ok(Json(
                serde_json::json!({"id": id, "updated": true, "status": if redact { "redacted" } else { "cancelled" }}),
            ))
        }
        Ok(false) => {
            record_audit(
                state,
                principal,
                action,
                None,
                None,
                "not_found",
                Some(0),
                started,
            );
            Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "pending candidate not found".into(),
            ))
        }
        Err(error)
            if crate::memory::is_authorization_error(&error)
                || error.to_string() == "candidate ACL denied" =>
        {
            record_audit(
                state,
                principal,
                action,
                None,
                None,
                "forbidden",
                None,
                started,
            );
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "candidate ACL denied".into(),
            ))
        }
        Err(error) => {
            record_audit(
                state, principal, action, None, None, "failed", None, started,
            );
            Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                error.to_string(),
            ))
        }
    }
}

pub(super) async fn forget_memory(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<MemoryForgetRequest>,
) -> Result<Json<MemoryForgetResponse>, ApiError> {
    let started = Instant::now();
    let memory = state
        .store
        .memory(&request.id)
        .map_err(internal_error)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "memory not found".into()))?;
    if !principal.is_owner() && !acl_allows(&memory.acl, &principal.visible_acl()) {
        record_audit(
            &state,
            &principal,
            "memory.forget",
            Some(&memory.project),
            Some(&memory.source),
            "forbidden",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "memory ACL denied".into(),
        ));
    }
    let forgotten = match state.store.forget_memory_scoped(
        &request.id,
        &principal.visible_acl(),
        principal.is_owner(),
    ) {
        Ok(forgotten) => forgotten,
        Err(error) if crate::memory::is_authorization_error(&error) => {
            record_audit(
                &state,
                &principal,
                "memory.forget",
                Some(&memory.project),
                Some(&memory.source),
                "forbidden",
                None,
                started,
            );
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "memory ACL denied".into(),
            ));
        }
        Err(error) => return Err(internal_error(error).into()),
    };
    record_audit(
        &state,
        &principal,
        "memory.forget",
        Some(&memory.project),
        Some(&memory.source),
        "succeeded",
        Some(usize::from(forgotten)),
        started,
    );
    Ok(Json(MemoryForgetResponse {
        id: request.id,
        forgotten,
    }))
}

pub(super) async fn export_memories(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<MemoryExportParams>,
) -> Result<Json<Vec<crate::memory::MemoryRecord>>, ApiError> {
    validate_retrieval_scope(params.project.as_deref(), None)?;
    let started = Instant::now();
    let exported = if principal.is_owner() {
        state.store.export_memories_with_axes_as_owner(
            params.project.as_deref(),
            params.kind.as_deref(),
            params.content_type.as_deref(),
            params.retention_tier.as_deref(),
            params.scope.as_deref(),
            params.limit,
        )
    } else {
        state.store.export_memories_with_axes(
            params.project.as_deref(),
            params.kind.as_deref(),
            params.content_type.as_deref(),
            params.retention_tier.as_deref(),
            params.scope.as_deref(),
            params.limit,
            &principal.visible_acl(),
        )
    };
    match exported {
        Ok(memories) => {
            record_audit(
                &state,
                &principal,
                "memory.export",
                params.project.as_deref(),
                None,
                "succeeded",
                Some(memories.len()),
                started,
            );
            Ok(Json(memories))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.export",
                params.project.as_deref(),
                None,
                "failed",
                None,
                started,
            );
            Err(internal_error(error).into())
        }
    }
}

pub(super) fn derive_authorized_memories(
    state: &AppState,
    principal: &Principal,
    project: Option<&str>,
    limit: usize,
) -> Result<DerivedMemoryResponse> {
    derive_authorized_memory(
        &state.store,
        project,
        limit,
        &principal.visible_acl(),
        principal.is_owner(),
    )
}

pub(super) async fn derived_memories(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<DerivedMemoryParams>,
) -> Result<Json<DerivedMemoryResponse>, ApiError> {
    validate_retrieval_scope(params.project.as_deref(), None)?;
    let started = Instant::now();
    match derive_authorized_memories(&state, &principal, params.project.as_deref(), params.limit) {
        Ok(response) => {
            record_audit(
                &state,
                &principal,
                "memory.derived.read",
                params.project.as_deref(),
                None,
                "succeeded",
                Some(response.representations.len() + response.relations.len()),
                started,
            );
            Ok(Json(response))
        }
        Err(error) => {
            record_audit(
                &state,
                &principal,
                "memory.derived.read",
                params.project.as_deref(),
                None,
                "failed",
                None,
                started,
            );
            Err(internal_error(error).into())
        }
    }
}
