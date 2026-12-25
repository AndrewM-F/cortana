//! Commands that proxy the local Cortana runtime (`brain_*`). The runtime
//! listens on the fixed loopback [`BACKEND_ORIGIN`]; every request is bounded
//! and validated here before it leaves the desktop shell.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use reqwest::{Client, Method, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};

use crate::{info::BACKEND_ORIGIN, settings};

const MAX_QUERY_LENGTH: usize = 16_384;
const MAX_SCOPE_LENGTH: usize = 256;
const MAX_DOCUMENT_CURSOR_LENGTH: usize = 1024;
const MAX_DOCUMENT_ID_LENGTH: usize = 128;
const MAX_BACKEND_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const STATUS_WARMUP_MESSAGE: &str = "Cortana is warming up; live status will be available shortly";
/// Room for the runtime's JSON error envelope around the warm-up message.
const MAX_WARMUP_BODY_BYTES: u64 = 1024;

/// Whether a 503 body is the runtime's warm-up reply: the JSON error envelope
/// current runtimes send (`{"message": ...}`), or the bare text of older ones.
fn is_warmup_body(body: &str) -> bool {
    let body = body.trim();
    body == STATUS_WARMUP_MESSAGE
        || serde_json::from_str::<Value>(body).is_ok_and(|envelope| {
            envelope.get("message").and_then(Value::as_str) == Some(STATUS_WARMUP_MESSAGE)
        })
}

/// HTTP client for the fixed loopback Cortana runtime. Requests carry the
/// narrowest desktop credential for their route and never follow redirects.
#[derive(Debug, Clone)]
pub struct BackendClient {
    http: Client,
    /// The Cortana config whose auth principals supply the bearer tokens.
    config_path: Arc<Path>,
}

impl BackendClient {
    pub fn new(config_path: impl Into<PathBuf>) -> Result<Self, reqwest::Error> {
        Ok(Self {
            config_path: Arc::from(config_path.into()),
            http: Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(65))
                // The backend is fixed to loopback. Never follow a redirect
                // that could forward scoped bearer credentials to another
                // origin if a local service is compromised or misconfigured.
                .redirect(Policy::none())
                .build()?,
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Box<RawValue>, String> {
        let url = Url::parse(&format!("{BACKEND_ORIGIN}{path}"))
            .map_err(|error| format!("invalid fixed Cortana runtime URL: {error}"))?;
        self.request_url(method, url, body).await
    }

    async fn request_url(
        &self,
        method: Method,
        url: Url,
        body: Option<Value>,
    ) -> Result<Box<RawValue>, String> {
        self.request_url_with_headers(method, url, body)
            .await
            .map(|(_, body)| body)
    }

    /// [`Self::request_url`], also returning the response headers for routes
    /// that report metadata there.
    async fn request_url_with_headers(
        &self,
        method: Method,
        url: Url,
        body: Option<Value>,
    ) -> Result<(reqwest::header::HeaderMap, Box<RawValue>), String> {
        let scope = required_scope_for_path(url.path());
        // The lookup reads the config, the secret file and possibly the OS
        // credential store, so it runs on the blocking pool.
        let config_path = Arc::clone(&self.config_path);
        let token =
            tokio::task::spawn_blocking(move || settings::desktop_bearer_at(&config_path, scope))
                .await
                .map_err(|error| format!("resolve Cortana runtime credential: {error}"))??;
        let mut request = self.http.request(method, url);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|error| format!("Cortana runtime is unavailable: {error}"))?;
        let status = response.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                && response
                    .content_length()
                    .is_some_and(|length| length <= MAX_WARMUP_BODY_BYTES)
            {
                let body = response.text().await.unwrap_or_default();
                if is_warmup_body(&body) {
                    return Err(STATUS_WARMUP_MESSAGE.into());
                }
            }
            return Err(format!(
                "Cortana runtime request failed with status {}",
                status.as_u16()
            ));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_BACKEND_RESPONSE_BYTES as u64)
        {
            return Err(format!(
                "Cortana runtime response exceeded the {MAX_BACKEND_RESPONSE_BYTES} byte Desktop safety limit"
            ));
        }
        let headers = std::mem::take(response.headers_mut());
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("read Cortana runtime response: {error}"))?
        {
            if body.len().saturating_add(chunk.len()) > MAX_BACKEND_RESPONSE_BYTES {
                return Err(format!(
                    "Cortana runtime response exceeded the {MAX_BACKEND_RESPONSE_BYTES} byte Desktop safety limit"
                ));
            }
            body.extend_from_slice(&chunk);
        }
        // Validate the JSON but keep it as text: the bridge passes it to the
        // host verbatim instead of parsing up to 8 MB into a tree and
        // re-encoding it.
        let body = serde_json::from_slice::<Box<RawValue>>(&body)
            .map_err(|error| format!("Cortana runtime returned an invalid response: {error}"))?;
        Ok((headers, body))
    }
    pub async fn status(&self) -> Result<Box<RawValue>, String> {
        self.request(Method::GET, "/v1/status", None).await
    }

    pub async fn runtime_status(&self, after: Option<u64>) -> Result<Box<RawValue>, String> {
        let path = after.map_or_else(
            || "/v1/runtime".into(),
            |after| format!("/v1/runtime?after={after}"),
        );
        self.request(Method::GET, &path, None).await
    }

    pub async fn document_chunks(
        &self,
        id: String,
        after: Option<usize>,
        focus: Option<String>,
    ) -> Result<Box<RawValue>, String> {
        validate_document_id(&id)?;
        let mut url = Url::parse(&format!("{BACKEND_ORIGIN}/v1/documents/{id}/chunks"))
            .map_err(|error| error.to_string())?;
        if let Some(after) = after {
            url.query_pairs_mut()
                .append_pair("after", &after.to_string());
        }
        if let Some(focus) = focus {
            url.query_pairs_mut().append_pair("focus", &focus);
        }
        self.request_url(Method::GET, url, None).await
    }

    pub async fn managed_principals(&self) -> Result<Box<RawValue>, String> {
        self.request(Method::GET, "/v1/auth/principals", None).await
    }

    pub async fn edit_managed_principal(&self, edit: Value) -> Result<Box<RawValue>, String> {
        self.request(Method::POST, "/v1/auth/principals", Some(edit))
            .await
    }

    pub async fn answer(&self, request: RetrievalRequest) -> Result<Box<RawValue>, String> {
        validate_retrieval_request(&request)?;
        self.request(
            Method::POST,
            "/v1/answer",
            Some(serde_json::to_value(request).map_err(|error| error.to_string())?),
        )
        .await
    }

    pub async fn context(&self, request: RetrievalRequest) -> Result<Box<RawValue>, String> {
        validate_retrieval_request(&request)?;
        self.request(Method::POST, "/v1/context", Some(context_body(request)?))
            .await
    }

    pub async fn reflect(&self, request: Value) -> Result<Box<RawValue>, String> {
        self.request(Method::POST, "/v1/memory/reflect", Some(request))
            .await
    }

    async fn memory_list(
        &self,
        path: &str,
        request: MemoryListRequest,
    ) -> Result<Box<RawValue>, String> {
        let url = memory_list_url(path, request)?;
        self.request_url(Method::GET, url, None).await
    }

    pub async fn memory_candidates(
        &self,
        request: MemoryListRequest,
    ) -> Result<Box<RawValue>, String> {
        self.memory_list("/v1/memory/candidates", request).await
    }

    pub async fn memory_derived(
        &self,
        request: MemoryListRequest,
    ) -> Result<Box<RawValue>, String> {
        self.memory_list("/v1/memory/derived", request).await
    }

    /// Canonical memories as `{"memories": [...], "truncated": bool}`. The
    /// runtime keeps the export body a bare array for older clients and
    /// reports a response-budget cut only in `x-cortana-truncated`, so the
    /// flag is carried into the reply here, where the renderer can see it.
    pub async fn memory_export(&self, request: MemoryListRequest) -> Result<Box<RawValue>, String> {
        let url = memory_list_url("/v1/memory/export", request)?;
        let (headers, memories) = self
            .request_url_with_headers(Method::GET, url, None)
            .await?;
        memory_export_reply(&headers, &memories)
    }

    pub async fn memory_forget(&self, id: String) -> Result<Box<RawValue>, String> {
        if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
            return Err("invalid memory id".into());
        }
        self.request(
            Method::POST,
            "/v1/memory/forget",
            Some(serde_json::json!({ "id": id })),
        )
        .await
    }

    pub async fn memory_candidate_action(
        &self,
        id: String,
        action: String,
        request: Option<Value>,
    ) -> Result<Box<RawValue>, String> {
        validate_memory_candidate_id(&id)?;
        let base = format!("/v1/memory/candidates/{id}");
        match action.as_str() {
            "classify" => {
                self.request(Method::POST, &format!("{base}/classify"), None)
                    .await
            }
            "reject" => {
                self.request(Method::POST, &format!("{base}/cancel"), None)
                    .await
            }
            "redact" => {
                self.request(Method::POST, &format!("{base}/redact"), None)
                    .await
            }
            "approve" | "working" | "supersede" | "retry" | "edit-approve" => {
                let mut request =
                    request.ok_or_else(|| "candidate action request required".to_string())?;
                let object = request
                    .as_object_mut()
                    .ok_or_else(|| "candidate action request must be an object".to_string())?;
                if action == "edit-approve" {
                    let edit = object
                        .remove("edit")
                        .filter(|value| !value.is_null())
                        .ok_or_else(|| "edit-approve requires an edit".to_string())?;
                    self.request(Method::POST, &format!("{base}/edit"), Some(edit))
                        .await?;
                } else {
                    object.remove("edit");
                }
                if action == "working" {
                    self.request(Method::POST, &format!("{base}/working"), None)
                        .await?;
                }
                if action == "retry" {
                    self.request(Method::POST, &format!("{base}/retry"), None)
                        .await?;
                }
                let policy = object
                    .remove("policy")
                    .ok_or_else(|| "candidate action policy required".to_string())?;
                self.request(
                    Method::POST,
                    &format!("{base}/consolidate"),
                    Some(serde_json::json!({
                        "policy": policy,
                        "explicit_approval": true,
                        "action": if action == "supersede" { Some("supersede") } else { None }
                    })),
                )
                .await
            }
            _ => Err("unsupported memory candidate action".into()),
        }
    }

    pub async fn memory_consolidation_control(
        &self,
        action: String,
    ) -> Result<Box<RawValue>, String> {
        let path = match action.as_str() {
            "pause" => "/v1/memory/consolidation/pause",
            "resume" => "/v1/memory/consolidation/resume",
            "status" => "/v1/memory/consolidation/status",
            _ => return Err("unsupported memory consolidation control".into()),
        };
        self.request(
            if action == "status" {
                Method::GET
            } else {
                Method::POST
            },
            path,
            None,
        )
        .await
    }

    pub async fn documents(&self, request: DocumentListRequest) -> Result<Box<RawValue>, String> {
        validate_document_list_request(&request)?;
        let mut url = Url::parse(BACKEND_ORIGIN)
            .map_err(|error| format!("invalid fixed Cortana runtime URL: {error}"))?;
        url.set_path("/v1/documents");
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &request.limit.to_string());
            if let Some(project) = request.project {
                query.append_pair("project", &project);
            }
            if let Some(source) = request.source {
                query.append_pair("source", &source);
            }
            if let Some(document_query) = request.query {
                query.append_pair("query", &document_query);
            }
            if let Some(cursor) = request.cursor {
                query.append_pair("cursor", &cursor);
            }
        }
        self.request_url(Method::GET, url, None).await
    }

    pub async fn graph(&self, request: GraphRequest) -> Result<Box<RawValue>, String> {
        validate_graph_request(&request)?;
        let mut url = Url::parse(BACKEND_ORIGIN)
            .map_err(|error| format!("invalid fixed Cortana runtime URL: {error}"))?;
        url.set_path("/v1/graph");
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &request.limit.to_string());
            if let Some(project) = request.project {
                query.append_pair("project", &project);
            }
            if let Some(source) = request.source {
                query.append_pair("source", &source);
            }
            if let Some(document_query) = request.query {
                query.append_pair("query", &document_query);
            }
            if let Some(cursor) = request.cursor {
                query.append_pair("cursor", &cursor);
            }
            if let Some(focus_document_id) = request.focus_document_id {
                query.append_pair("focus_document_id", &focus_document_id);
            }
            if let Some(edge_kind) = request.edge_kind {
                query.append_pair("edge_kind", &edge_kind);
            }
            if let Some(origin) = request.origin {
                query.append_pair("origin", &origin);
            }
            if let Some(min_confidence) = request.min_confidence {
                query.append_pair("min_confidence", &min_confidence.to_string());
            }
        }
        self.request_url(Method::GET, url, None).await
    }

    pub async fn document(&self, id: String) -> Result<Box<RawValue>, String> {
        validate_document_id(&id)?;
        self.request(Method::GET, &format!("/v1/documents/{id}"), None)
            .await
    }

    pub async fn audit(&self, limit: usize) -> Result<Box<RawValue>, String> {
        if !(1..=500).contains(&limit) {
            return Err("runtime audit limit must be between 1 and 500".into());
        }
        let mut url = Url::parse(BACKEND_ORIGIN)
            .map_err(|error| format!("invalid fixed Cortana runtime URL: {error}"))?;
        url.set_path("/v1/audit");
        url.query_pairs_mut()
            .append_pair("limit", &limit.to_string());
        self.request_url(Method::GET, url, None).await
    }
}

fn required_scope_for_path(path: &str) -> &'static str {
    match path {
        "/metrics" | "/v1/audit" | "/v1/auth/reload" | "/v1/auth/principals" | "/v1/runtime" => {
            "admin"
        }
        "/v1/status" => "status",
        "/v1/memory"
        | "/v1/memory/recall"
        | "/v1/memory/forget"
        | "/v1/memory/export"
        | "/v1/memory/derived"
        | "/v1/memory/reflect"
        | "/v1/memory/candidates"
        | "/v1/memory/consolidation/pause"
        | "/v1/memory/consolidation/resume"
        | "/v1/memory/consolidation/status" => "memory",
        path if path.starts_with("/v1/memory/candidates/") => "memory",
        _ => "query",
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalRequest {
    pub query: String,
    pub project: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentListRequest {
    pub project: Option<String>,
    pub source: Option<String>,
    pub query: Option<String>,
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphRequest {
    pub project: Option<String>,
    pub source: Option<String>,
    pub query: Option<String>,
    pub cursor: Option<String>,
    pub focus_document_id: Option<String>,
    pub edge_kind: Option<String>,
    pub origin: Option<String>,
    pub min_confidence: Option<f32>,
    pub limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryListRequest {
    pub project: Option<String>,
    pub limit: usize,
    pub query: Option<String>,
    pub status: Option<String>,
}

fn memory_list_url(path: &str, request: MemoryListRequest) -> Result<Url, String> {
    validate_memory_list_request(&request)?;
    let mut url = Url::parse(BACKEND_ORIGIN)
        .map_err(|error| format!("invalid fixed Cortana runtime URL: {error}"))?;
    url.set_path(path);
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("limit", &request.limit.to_string());
        if let Some(project) = request.project {
            query.append_pair("project", &project);
        }
        if let Some(search) = request.query {
            query.append_pair("query", &search);
        }
        if let Some(status) = request.status {
            query.append_pair("status", &status);
        }
    }
    Ok(url)
}

/// Wrap the export's bare array, verbatim, with the runtime's truncation
/// header.
fn memory_export_reply(
    headers: &reqwest::header::HeaderMap,
    memories: &RawValue,
) -> Result<Box<RawValue>, String> {
    let truncated = headers
        .get("x-cortana-truncated")
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"true"));
    RawValue::from_string(format!(
        "{{\"memories\":{},\"truncated\":{truncated}}}",
        memories.get()
    ))
    .map_err(|error| format!("encode canonical memory reply: {error}"))
}

fn validate_scopes(project: Option<&str>, source: Option<&str>) -> Result<(), String> {
    for (name, value) in [("project", project), ("source", source)] {
        if value.is_some_and(|value| {
            value.is_empty()
                || value.len() > MAX_SCOPE_LENGTH
                || value.chars().any(|character| character.is_control())
        }) {
            return Err(format!("{name} must contain 1 to {MAX_SCOPE_LENGTH} bytes"));
        }
    }
    Ok(())
}

fn validate_retrieval_request(request: &RetrievalRequest) -> Result<(), String> {
    let query = request.query.trim();
    if query.is_empty() {
        return Err("query must not be empty".into());
    }
    if query.len() > MAX_QUERY_LENGTH {
        return Err(format!(
            "query exceeds the {MAX_QUERY_LENGTH} byte desktop safety limit"
        ));
    }
    validate_scopes(request.project.as_deref(), request.source.as_deref())?;
    Ok(())
}

fn validate_document_list_request(request: &DocumentListRequest) -> Result<(), String> {
    if !(1..=100).contains(&request.limit) {
        return Err("document page limit must be between 1 and 100".into());
    }
    validate_scopes(request.project.as_deref(), request.source.as_deref())?;
    if request.query.as_ref().is_some_and(|query| {
        query.len() > MAX_SCOPE_LENGTH
            || query.trim().is_empty()
            || query.chars().any(|character| character.is_control())
    }) {
        return Err(format!("query must contain 1 to {MAX_SCOPE_LENGTH} bytes"));
    }
    if request
        .cursor
        .as_ref()
        .is_some_and(|cursor| cursor.is_empty() || cursor.len() > MAX_DOCUMENT_CURSOR_LENGTH)
    {
        return Err("invalid document cursor".into());
    }
    Ok(())
}

fn validate_graph_request(request: &GraphRequest) -> Result<(), String> {
    validate_document_list_request(&DocumentListRequest {
        project: request.project.clone(),
        source: request.source.clone(),
        query: request.query.clone(),
        cursor: request.cursor.clone(),
        limit: request.limit,
    })?;
    if let Some(id) = request.focus_document_id.as_deref() {
        validate_document_id(id)?;
        if request.cursor.is_some() || request.query.is_some() {
            return Err("graph focus cannot be combined with cursor or query".into());
        }
    }
    if request.edge_kind.as_deref().is_some_and(|kind| {
        !matches!(
            kind,
            "contains"
                | "references"
                | "backlink"
                | "nearby"
                | "same-thread"
                | "authored-by"
                | "mentions"
                | "temporal"
                | "semantically-related"
                | "supports"
                | "contradicts"
                | "reinforces"
                | "supersedes"
                | "observes"
                | "derives"
                | "depends-on"
                | "defines"
                | "calls"
                | "imports"
        )
    }) {
        return Err("unsupported graph edge kind".into());
    }
    if request
        .origin
        .as_deref()
        .is_some_and(|origin| !matches!(origin, "explicit" | "derived" | "inferred"))
    {
        return Err("unsupported graph relationship origin".into());
    }
    if request
        .min_confidence
        .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
    {
        return Err("minimum confidence must be between zero and one".into());
    }
    Ok(())
}

fn validate_memory_list_request(request: &MemoryListRequest) -> Result<(), String> {
    if !(1..=1000).contains(&request.limit) {
        return Err("memory list limit must be between 1 and 1000".into());
    }
    if request
        .query
        .as_ref()
        .is_some_and(|value| value.len() > 256 || value.chars().any(char::is_control))
    {
        return Err("memory candidate query exceeds its safe bound".into());
    }
    if request.status.as_ref().is_some_and(|value| {
        !matches!(
            value.as_str(),
            "pending"
                | "approved"
                | "auto-retained"
                | "rejected"
                | "expired"
                | "failed"
                | "dead-letter"
        )
    }) {
        return Err("invalid memory candidate status".into());
    }
    if request.project.as_ref().is_some_and(|value| {
        value.is_empty()
            || value.len() > MAX_SCOPE_LENGTH
            || value.chars().any(|character| character.is_control())
    }) {
        return Err(format!(
            "project must contain 1 to {MAX_SCOPE_LENGTH} bytes"
        ));
    }
    Ok(())
}

fn validate_memory_candidate_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > MAX_DOCUMENT_ID_LENGTH
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err("invalid memory candidate id".into());
    }
    Ok(())
}

fn validate_document_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > MAX_DOCUMENT_ID_LENGTH
        || !id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("invalid document id".into());
    }
    Ok(())
}

/// The body of a context request. It names no token budget, so the runtime
/// applies the configured `[query].context_tokens`.
fn context_body(request: RetrievalRequest) -> Result<Value, String> {
    let mut value = serde_json::to_value(request).map_err(|error| error.to_string())?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| "invalid context request".to_string())?;
    object.insert("limit".into(), 20.into());
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_requests_leave_the_token_budget_to_the_configuration() {
        let request = serde_json::from_value(
            serde_json::json!({"query": "release", "project": null, "source": null}),
        )
        .expect("request");
        assert_eq!(
            context_body(request).expect("body"),
            serde_json::json!({"query": "release", "project": null, "source": null, "limit": 20})
        );
    }

    #[test]
    fn warmup_message_is_stable_and_bounded() {
        assert_eq!(
            STATUS_WARMUP_MESSAGE,
            "Cortana is warming up; live status will be available shortly"
        );
        assert!(STATUS_WARMUP_MESSAGE.len() < 256);
    }

    #[test]
    fn warmup_is_recognized_in_the_error_envelope_and_as_bare_text() {
        let envelope = serde_json::json!({
            "code": "internal_error",
            "message": STATUS_WARMUP_MESSAGE,
            "retryable": true,
            "contract_version": "cortana.api.v1",
            "correlation_id": "00000000-0000-4000-8000-000000000000",
        })
        .to_string();
        assert!(envelope.len() as u64 <= MAX_WARMUP_BODY_BYTES);
        assert!(is_warmup_body(&envelope));
        assert!(is_warmup_body(&format!("{STATUS_WARMUP_MESSAGE}\n")));
        assert!(!is_warmup_body(
            &serde_json::json!({"message": "Cortana could not complete the request"}).to_string()
        ));
        assert!(!is_warmup_body("service unavailable"));
    }

    #[test]
    fn memory_export_reply_carries_the_truncation_header_into_the_body() {
        let memories = RawValue::from_string(r#"[{"id":"m1"}]"#.into()).expect("raw");
        let mut headers = reqwest::header::HeaderMap::new();
        let reply = |headers: &reqwest::header::HeaderMap| -> Value {
            serde_json::from_str(
                memory_export_reply(headers, &memories)
                    .expect("reply")
                    .get(),
            )
            .expect("JSON")
        };
        assert_eq!(
            reply(&headers),
            serde_json::json!({"memories": [{"id": "m1"}], "truncated": false})
        );
        headers.insert("x-cortana-truncated", "true".parse().expect("header"));
        assert_eq!(reply(&headers)["truncated"], true);
        assert_eq!(reply(&headers)["memories"][0]["id"], "m1");
    }

    #[test]
    fn memory_routes_request_memory_scoped_desktop_credentials() {
        assert_eq!(required_scope_for_path("/v1/memory/reflect"), "memory");
        assert_eq!(required_scope_for_path("/v1/memory/derived"), "memory");
        assert_eq!(
            required_scope_for_path("/v1/memory/consolidation/pause"),
            "memory"
        );
        assert_eq!(
            required_scope_for_path("/v1/memory/consolidation/status"),
            "memory"
        );
        assert_eq!(
            required_scope_for_path("/v1/memory/candidates/id/consolidate"),
            "memory"
        );
        assert_eq!(required_scope_for_path("/v1/search"), "query");
    }

    #[test]
    fn memory_review_inputs_are_bounded_before_loopback_requests() {
        validate_memory_list_request(&MemoryListRequest {
            project: Some("work".into()),
            limit: 100,
            query: None,
            status: None,
        })
        .expect("bounded list");
        assert!(
            validate_memory_list_request(&MemoryListRequest {
                project: Some("work".into()),
                limit: 1001,
                query: None,
                status: None,
            })
            .is_err()
        );
        validate_memory_candidate_id("8bfe64fb-e8c9-4d49-84ae-144434c432ee")
            .expect("uuid candidate id");
        assert!(validate_memory_candidate_id("../audit").is_err());
        assert!(validate_memory_candidate_id("candidate/id").is_err());
    }

    #[test]
    fn retrieval_request_enforces_bounded_non_empty_inputs() {
        let valid = RetrievalRequest {
            query: "bounded ingestion".into(),
            project: Some("work".into()),
            source: None,
        };
        assert!(validate_retrieval_request(&valid).is_ok());

        let empty = RetrievalRequest {
            query: "   ".into(),
            project: None,
            source: None,
        };
        assert_eq!(
            validate_retrieval_request(&empty).unwrap_err(),
            "query must not be empty"
        );

        let oversized = RetrievalRequest {
            query: "q".repeat(MAX_QUERY_LENGTH + 1),
            project: None,
            source: None,
        };
        assert!(
            validate_retrieval_request(&oversized)
                .unwrap_err()
                .contains("desktop safety limit")
        );
    }

    #[test]
    fn document_requests_enforce_fixed_bounded_identifiers() {
        let valid = DocumentListRequest {
            project: Some("work".into()),
            source: None,
            query: Some("release".into()),
            cursor: Some("opaque-cursor".into()),
            limit: 50,
        };
        assert!(validate_document_list_request(&valid).is_ok());
        assert!(
            validate_document_list_request(&DocumentListRequest { limit: 0, ..valid }).is_err()
        );
        let invalid_query = DocumentListRequest {
            project: None,
            source: None,
            query: Some("x".repeat(MAX_SCOPE_LENGTH + 1)),
            cursor: None,
            limit: 50,
        };
        assert!(validate_document_list_request(&invalid_query).is_err());
        let padded_query = DocumentListRequest {
            project: None,
            source: None,
            query: Some(format!(" {} ", "x".repeat(MAX_SCOPE_LENGTH))),
            cursor: None,
            limit: 50,
        };
        assert!(validate_document_list_request(&padded_query).is_err());
        let control_query = DocumentListRequest {
            project: None,
            source: None,
            query: Some("\u{0000}".into()),
            cursor: None,
            limit: 50,
        };
        assert!(validate_document_list_request(&control_query).is_err());
        let whitespace_query = DocumentListRequest {
            project: None,
            source: None,
            query: Some("   ".into()),
            cursor: None,
            limit: 50,
        };
        assert!(validate_document_list_request(&whitespace_query).is_err());
        let invalid_scope = DocumentListRequest {
            project: Some("work\u{0000}personal".into()),
            source: None,
            query: None,
            cursor: None,
            limit: 50,
        };
        assert!(validate_document_list_request(&invalid_scope).is_err());
        assert!(validate_document_id(&"a".repeat(64)).is_ok());
        assert!(validate_document_id("../store.sqlite3").is_err());

        let focused_graph = GraphRequest {
            project: Some("work".into()),
            source: None,
            query: None,
            cursor: None,
            focus_document_id: Some("a".repeat(64)),
            edge_kind: Some("references".into()),
            origin: Some("explicit".into()),
            min_confidence: None,
            limit: 100,
        };
        assert!(validate_graph_request(&focused_graph).is_ok());
        assert!(
            validate_graph_request(&GraphRequest {
                focus_document_id: Some("../store.sqlite3".into()),
                ..focused_graph
            })
            .is_err()
        );
    }
}
