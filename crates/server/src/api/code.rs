use super::*;

/// Marks a response whose outcome the code handler already audited, so the
/// `authorize` middleware passes it through unchanged instead of auditing it a
/// second time and replacing its error body.
#[derive(Clone, Copy)]
pub(super) struct CodeRequestAudited;

fn audited(result: Result<Response, ApiError>) -> Response {
    let mut response = result.unwrap_or_else(IntoResponse::into_response);
    response.extensions_mut().insert(CodeRequestAudited);
    response
}

pub(super) async fn code_symbols(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    audited(run_store(move || code_symbols_blocking(&state, &principal, &body)).await)
}

fn code_symbols_blocking(
    state: &AppState,
    principal: &Principal,
    body: &[u8],
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let request: CodeSymbolRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => {
            record_audit(
                state,
                principal,
                "code.symbols",
                None,
                None,
                "invalid",
                None,
                started,
            );
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid code symbol request JSON".into(),
            ));
        }
    };
    if let Err(error) =
        validate_retrieval_scope(request.project.as_deref(), request.source.as_deref())
    {
        record_audit(
            state,
            principal,
            "code.symbols",
            request.project.as_deref(),
            request.source.as_deref(),
            "invalid",
            None,
            started,
        );
        return Err(error);
    }
    if let Err(error) = validate_query(&request.query) {
        record_audit(
            state,
            principal,
            "code.symbols",
            request.project.as_deref(),
            request.source.as_deref(),
            "invalid",
            None,
            started,
        );
        return Err(error);
    }
    for (name, value, max) in [
        ("repository_id", request.repository_id.as_deref(), 128),
        ("revision", request.revision.as_deref(), 256),
        ("branch", request.branch.as_deref(), 256),
        ("file", request.file.as_deref(), 1_024),
        ("qualified_name", request.qualified_name.as_deref(), 1_024),
    ] {
        if let Err(error) = validate_code_filter(name, value, max) {
            record_audit(
                state,
                principal,
                "code.symbols",
                request.project.as_deref(),
                request.source.as_deref(),
                "invalid",
                None,
                started,
            );
            return Err(error);
        }
    }
    let language = request.language.as_deref().and_then(Language::from_filter);
    if request.language.is_some() && language.is_none() {
        record_audit(
            state,
            principal,
            "code.symbols",
            request.project.as_deref(),
            request.source.as_deref(),
            "invalid",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "language is unsupported".into(),
        ));
    }
    let filters = CodeSymbolFilters {
        repository_id: request.repository_id.clone(),
        revision: request.revision.clone(),
        language,
        file: request.file.clone(),
        qualified_name: request.qualified_name.clone(),
    };
    let acl = principal.visible_acl();
    let store = state.store.for_code_branch(request.branch.as_deref());
    match store.search_code_symbols(
        &request.query,
        request.project.as_deref(),
        request.source.as_deref(),
        &filters,
        &acl,
        request.limit.min(retrieval::MAX_RESULT_LIMIT),
    ) {
        Ok(results) => {
            let corpus_revision = match state.store.corpus_revision() {
                Ok(revision) => revision,
                Err(error) => {
                    record_audit(
                        state,
                        principal,
                        "code.symbols",
                        request.project.as_deref(),
                        request.source.as_deref(),
                        "failed",
                        None,
                        started,
                    );
                    return Err(internal_error(error).into());
                }
            };
            let response = CodeSymbolResponse {
                contract_version: API_CONTRACT_VERSION,
                corpus_revision,
                embedding_fingerprint: state.embedder.fingerprint(),
                correlation_id: Uuid::new_v4().to_string(),
                results,
            };
            let encoded = match encode_code_response(&response) {
                Ok(encoded) => encoded,
                Err(error) => {
                    record_audit(
                        state,
                        principal,
                        "code.symbols",
                        request.project.as_deref(),
                        request.source.as_deref(),
                        if error.status == StatusCode::UNPROCESSABLE_ENTITY {
                            "too_large"
                        } else {
                            "failed"
                        },
                        None,
                        started,
                    );
                    return Err(error);
                }
            };
            record_audit(
                state,
                principal,
                "code.symbols",
                request.project.as_deref(),
                request.source.as_deref(),
                "succeeded",
                Some(response.results.len()),
                started,
            );
            Ok(code_json_response(encoded, &response.correlation_id))
        }
        Err(error) => {
            record_audit(
                state,
                principal,
                "code.symbols",
                request.project.as_deref(),
                request.source.as_deref(),
                "failed",
                None,
                started,
            );
            Err(internal_error(error).into())
        }
    }
}

pub(super) async fn code_relations(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    uri: Uri,
) -> Response {
    audited(run_store(move || code_relations_blocking(&state, &principal, &uri)).await)
}

fn code_relations_blocking(
    state: &AppState,
    principal: &Principal,
    uri: &Uri,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let request = match AxumQuery::<CodeRelationQuery>::try_from_uri(uri) {
        Ok(AxumQuery(request)) => request,
        Err(_) => {
            record_audit(
                state,
                principal,
                "code.relations",
                None,
                None,
                "invalid",
                None,
                started,
            );
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid code relation query".into(),
            ));
        }
    };
    if let Err(error) = validate_retrieval_scope(request.project.as_deref(), None) {
        record_audit(
            state,
            principal,
            "code.relations",
            request.project.as_deref(),
            None,
            "invalid",
            None,
            started,
        );
        return Err(error);
    }
    if request.symbol_id.trim().is_empty() || request.symbol_id.len() > 256 {
        record_audit(
            state,
            principal,
            "code.relations",
            request.project.as_deref(),
            None,
            "invalid",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "symbol_id must contain 1 to 256 bytes".into(),
        ));
    }
    if let Err(error) = validate_code_filter("branch", request.branch.as_deref(), 256) {
        record_audit(
            state,
            principal,
            "code.relations",
            request.project.as_deref(),
            None,
            "invalid",
            None,
            started,
        );
        return Err(error);
    }
    let corpus_revision = match state.store.corpus_revision() {
        Ok(revision) => revision,
        Err(error) => {
            record_audit(
                state,
                principal,
                "code.relations",
                request.project.as_deref(),
                None,
                "failed",
                None,
                started,
            );
            return Err(internal_error(error).into());
        }
    };
    let acl = principal.visible_acl();
    let cursor = match request.cursor.as_deref() {
        Some(cursor) => match decode_relation_cursor(
            cursor,
            corpus_revision,
            &request.symbol_id,
            request.project.as_deref(),
            &acl,
            request.query,
            request.depth,
            request.branch.as_deref(),
        ) {
            Ok(cursor) => cursor,
            Err(error) => {
                record_audit(
                    state,
                    principal,
                    "code.relations",
                    request.project.as_deref(),
                    None,
                    "invalid",
                    None,
                    started,
                );
                return Err(ApiError::new(StatusCode::BAD_REQUEST, error.to_string()));
            }
        },
        None => None,
    };
    let store = state.store.for_code_branch(request.branch.as_deref());
    match store.code_relations(
        &request.symbol_id,
        request.project.as_deref(),
        &acl,
        request.query,
        request.depth,
        cursor.as_deref(),
        request.limit.min(retrieval::MAX_RESULT_LIMIT),
    ) {
        Ok(mut page) => {
            if let Some(after_id) = page.next_cursor.take() {
                page.next_cursor = match encode_relation_cursor(
                    Some(after_id),
                    corpus_revision,
                    &request.symbol_id,
                    request.project.as_deref(),
                    &acl,
                    request.query,
                    request.depth,
                    request.branch.as_deref(),
                ) {
                    Ok(cursor) => Some(cursor),
                    Err(error) => {
                        record_audit(
                            state,
                            principal,
                            "code.relations",
                            request.project.as_deref(),
                            None,
                            "failed",
                            None,
                            started,
                        );
                        return Err(internal_error(error).into());
                    }
                };
            }
            let result_count = page.relations.len();
            let response = CodeRelationResponse {
                contract_version: API_CONTRACT_VERSION,
                corpus_revision,
                embedding_fingerprint: state.embedder.fingerprint(),
                correlation_id: Uuid::new_v4().to_string(),
                page,
            };
            let encoded = match encode_code_response(&response) {
                Ok(encoded) => encoded,
                Err(error) => {
                    record_audit(
                        state,
                        principal,
                        "code.relations",
                        request.project.as_deref(),
                        None,
                        if error.status == StatusCode::UNPROCESSABLE_ENTITY {
                            "too_large"
                        } else {
                            "failed"
                        },
                        None,
                        started,
                    );
                    return Err(error);
                }
            };
            record_audit(
                state,
                principal,
                "code.relations",
                request.project.as_deref(),
                None,
                "succeeded",
                Some(result_count),
                started,
            );
            Ok(code_json_response(encoded, &response.correlation_id))
        }
        Err(error) => {
            record_audit(
                state,
                principal,
                "code.relations",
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

fn validate_code_filter(name: &str, value: Option<&str>, max: usize) -> Result<(), ApiError> {
    if value.is_some_and(|value| {
        value.is_empty() || value.len() > max || value.chars().any(char::is_control)
    }) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("{name} must contain 1 to {max} bytes"),
        ));
    }
    Ok(())
}

pub(super) const MAX_CODE_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Serializes a code response once, enforcing the response budget. An
/// oversized result is the query's fault (too broad), not a transient
/// failure, so it is a non-retryable 422 rather than a 500.
pub(super) fn encode_code_response(value: &impl Serialize) -> Result<Vec<u8>, ApiError> {
    let encoded =
        serde_json::to_vec(value).map_err(|error| ApiError::from(internal_error(error.into())))?;
    if encoded.len() > MAX_CODE_RESPONSE_BYTES {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "code query result exceeds the response budget; narrow the query or lower the limit"
                .into(),
        ));
    }
    Ok(encoded)
}

fn code_json_response(encoded: Vec<u8>, correlation_id: &str) -> Response {
    let mut response = (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        encoded,
    )
        .into_response();
    if let Ok(value) = HeaderValue::try_from(correlation_id) {
        response
            .headers_mut()
            .insert("x-cortana-correlation-id", value);
    }
    response
}
