use super::*;

pub(super) async fn sync_status(
    State(state): State<AppState>,
    Extension(_principal): Extension<Principal>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .store
        .sync_status()
        .map(Json)
        .map_err(|e| ApiError::from(internal_error(e)))
}

#[derive(Debug, Deserialize)]
pub(super) struct SyncConflictsParams {
    limit: Option<usize>,
}

pub(super) async fn sync_conflicts(
    State(state): State<AppState>,
    Extension(_principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<SyncConflictsParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let conflicts = state
        .store
        .sync_list_conflicts(params.limit.unwrap_or(50).clamp(1, 500))
        .map_err(internal_error)?;
    Ok(Json(serde_json::json!({
        "contract_version": API_CONTRACT_VERSION,
        "conflicts": conflicts,
    })))
}

#[derive(Debug, Deserialize)]
pub(super) struct SyncConflictResolveRequest {
    accept_remote: bool,
}

pub(super) async fn resolve_sync_conflict(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    axum::extract::Path(conflict_id): axum::extract::Path<i64>,
    Json(request): Json<SyncConflictResolveRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let started = Instant::now();
    state
        .store
        .sync_resolve_conflict(conflict_id, request.accept_remote)
        .map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                "unknown or already-resolved conflict".into(),
            )
        })?;
    record_audit(
        &state,
        &principal,
        "sync.resolve",
        None,
        None,
        "ok",
        None,
        started,
    );
    Ok(Json(serde_json::json!({
        "resolved": true,
        "conflict_id": conflict_id,
        "accepted_remote": request.accept_remote,
    })))
}
