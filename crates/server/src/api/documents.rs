use super::*;

/// Runs on the blocking pool: the store calls below are synchronous SQLite
/// reads and an audit write that must not stall Tokio's async workers.
pub(super) async fn list_documents(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<DocumentListParams>,
) -> Result<Json<DocumentListResponse>, ApiError> {
    run_store(move || list_documents_blocking(&state, &principal, params)).await
}

fn list_documents_blocking(
    state: &AppState,
    principal: &Principal,
    params: DocumentListParams,
) -> Result<Json<DocumentListResponse>, ApiError> {
    validate_document_scope("project", params.project.as_deref())?;
    validate_document_scope("source", params.source.as_deref())?;
    validate_document_query(params.query.as_deref())?;
    let cursor = params
        .cursor
        .as_deref()
        .map(decode_document_cursor)
        .transpose()?;
    let started = Instant::now();
    let acl = principal.visible_acl();
    let result = state.store.list_documents_scoped(
        params.project.as_deref(),
        params.source.as_deref(),
        params.query.as_deref(),
        cursor.as_ref(),
        params.limit.clamp(1, 100),
        &acl,
    );
    match result {
        Ok(page) => {
            let next_cursor = if page.has_more {
                page.documents
                    .last()
                    .map(encode_document_cursor)
                    .transpose()?
            } else {
                None
            };
            record_audit(
                state,
                principal,
                "documents.list",
                params.project.as_deref(),
                params.source.as_deref(),
                "succeeded",
                Some(page.documents.len()),
                started,
            );
            Ok(Json(DocumentListResponse {
                documents: page.documents,
                next_cursor,
            }))
        }
        Err(error) => {
            record_audit(
                state,
                principal,
                "documents.list",
                params.project.as_deref(),
                params.source.as_deref(),
                "failed",
                None,
                started,
            );
            state.metrics.record(principal, PrincipalMetric::Error);
            Err(internal_error(error).into())
        }
    }
}

/// Runs on the blocking pool: the store calls below are synchronous SQLite
/// reads and an audit write that must not stall Tokio's async workers.
pub(super) async fn document(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<crate::store::DocumentDetail>, ApiError> {
    run_store(move || document_blocking(&state, &principal, id)).await
}

#[derive(Deserialize)]
pub(super) struct DocumentChunksParams {
    after: Option<usize>,
    focus: Option<String>,
}

pub(super) async fn document_chunks(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
    AxumQuery(params): AxumQuery<DocumentChunksParams>,
) -> Result<Json<crate::store::DocumentChunkPage>, ApiError> {
    validate_document_id(&id)?;
    if let Some(focus) = &params.focus {
        let suffix = focus
            .strip_prefix(&id)
            .and_then(|value| value.strip_prefix(':'));
        validate_document_id(suffix.unwrap_or_default())?;
    }
    run_store(move || {
        let started = Instant::now();
        let page = state.store.document_chunks_scoped(
            &id,
            params.after,
            params.focus.as_deref(),
            &principal.visible_acl(),
        );
        let (outcome, count) = match &page {
            Ok(Some(page)) => ("succeeded", Some(page.chunks.len())),
            Ok(None) => ("not_found", Some(0)),
            Err(_) => ("failed", None),
        };
        record_audit(
            &state,
            &principal,
            "documents.chunks",
            None,
            None,
            outcome,
            count,
            started,
        );
        page.map_err(internal_error)?
            .map(Json)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "document not found".into()))
    })
    .await
}

fn document_blocking(
    state: &AppState,
    principal: &Principal,
    id: String,
) -> Result<Json<crate::store::DocumentDetail>, ApiError> {
    validate_document_id(&id)?;
    let started = Instant::now();
    let acl = principal.visible_acl();
    match state
        .store
        .document_scoped(&id, &acl, MAX_DOCUMENT_CONTENT_BYTES)
    {
        Ok(Some(mut document)) => {
            document.metadata = retrieval::sanitize_evidence_metadata(&document.metadata);
            record_audit(
                state,
                principal,
                "documents.read",
                Some(&document.summary.project),
                Some(&document.summary.source),
                "succeeded",
                Some(1),
                started,
            );
            Ok(Json(document))
        }
        Ok(None) => {
            record_audit(
                state,
                principal,
                "documents.read",
                None,
                None,
                "not_found",
                Some(0),
                started,
            );
            Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "document not found".into(),
            ))
        }
        Err(error) => {
            record_audit(
                state,
                principal,
                "documents.read",
                None,
                None,
                "failed",
                None,
                started,
            );
            state.metrics.record(principal, PrincipalMetric::Error);
            Err(internal_error(error).into())
        }
    }
}

pub(super) fn validate_document_scope(name: &str, value: Option<&str>) -> Result<(), ApiError> {
    if value.is_some_and(|value| {
        value.is_empty()
            || value.len() > MAX_DOCUMENT_SCOPE_LENGTH
            || value.chars().any(|character| character.is_control())
    }) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("{name} must contain 1 to {MAX_DOCUMENT_SCOPE_LENGTH} bytes"),
        ));
    }
    Ok(())
}

pub(super) fn validate_document_query(value: Option<&str>) -> Result<(), ApiError> {
    if value.is_some_and(|value| {
        value.len() > MAX_DOCUMENT_QUERY_LENGTH
            || value.trim().is_empty()
            || value.chars().any(|character| character.is_control())
    }) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("query must contain 1 to {MAX_DOCUMENT_QUERY_LENGTH} bytes"),
        ));
    }
    Ok(())
}

pub(super) fn validate_document_id(id: &str) -> Result<(), ApiError> {
    if id.is_empty()
        || id.len() > MAX_DOCUMENT_ID_LENGTH
        || !id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid document id".into(),
        ));
    }
    Ok(())
}

pub(super) fn decode_document_cursor(value: &str) -> Result<DocumentCursor, ApiError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid document cursor".into()))?;
    if bytes.len() > 512 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid document cursor".into(),
        ));
    }
    let cursor: EncodedDocumentCursor = serde_json::from_slice(&bytes)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid document cursor".into()))?;
    if cursor.id.is_empty()
        || cursor.id.len() > MAX_DOCUMENT_ID_LENGTH
        || !cursor.id.bytes().all(|byte| byte.is_ascii_hexdigit())
        || cursor.updated_at.len() > 64
        || chrono::DateTime::parse_from_rfc3339(&cursor.updated_at).is_err()
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid document cursor".into(),
        ));
    }
    Ok(DocumentCursor {
        updated_at: cursor.updated_at,
        id: cursor.id,
    })
}

fn encode_document_cursor(document: &DocumentSummary) -> Result<String, ApiError> {
    serde_json::to_vec(&EncodedDocumentCursor {
        updated_at: document.updated_at.clone(),
        id: document.id.clone(),
    })
    .map(|value| URL_SAFE_NO_PAD.encode(value))
    .map_err(|error| ApiError::from(internal_error(error.into())))
}
