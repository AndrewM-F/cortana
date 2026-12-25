use anyhow::anyhow;
use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use tempfile::tempdir;
use tower::ServiceExt;

use crate::config::{AuthTokenConfig, SourceConfig};
use crate::embed::{DeterministicEmbedder, Embedder};
use crate::model::Document;
use crate::source_status::{
    MAX_TOKEN_FILE_BYTES, SourceAuthorizationMethod, source_authorization_summary,
    validation_error_category,
};
use crate::source_validation::{self, SourceValidationStatus};
use crate::store::SyncRunStatus;

use super::*;

#[test]
fn internal_errors_do_not_expose_server_details() {
    let (status, message) = internal_error(anyhow!(
        "open /Users/private/.config/cortana/store.sqlite3: permission denied"
    ));
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(message, "Cortana could not complete the request");
    assert!(!message.contains("/Users/private"));
}

#[test]
fn status_stats_timeout_is_reported_as_retryable_warmup() {
    let (status, message) = status_stats_error(anyhow!("readiness stats probe timed out after 2s"));
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        message,
        "Cortana is warming up; live status will be available shortly"
    );
}

#[test]
fn status_stats_failures_remain_generic_and_do_not_expose_details() {
    let (status, message) = status_stats_error(anyhow!(
        "open /Users/private/.config/cortana/store.sqlite3: permission denied"
    ));
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(message, "Cortana could not complete the request");
    assert!(!message.contains("/Users/private"));
}

#[test]
fn validation_error_categories_are_safe_and_bounded() {
    assert_eq!(
        validation_error_category("Client error: 403 Forbidden"),
        Some("authorization")
    );
    assert_eq!(
        validation_error_category("connector timed out after 30 seconds"),
        Some("timeout")
    );
    assert_eq!(
        validation_error_category("No such file or directory"),
        Some("missing-credential-or-path")
    );
    assert_eq!(
        validation_error_category("filesystem source exceeds the 25 document budget"),
        Some("budget")
    );
    assert_eq!(
        validation_error_category("unclassified failure"),
        Some("connector")
    );
}

fn test_state() -> (tempfile::TempDir, AppState) {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .ensure_fingerprint("deterministic:16")
        .expect("fingerprint");
    let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
    (directory, AppState::new(store, embedder))
}

fn request_builder() -> axum::http::request::Builder {
    Request::builder().header(header::HOST, "127.0.0.1")
}

#[tokio::test]
async fn request_host_is_checked_before_bearer_authentication() {
    let (_directory, state) = test_state();
    let app = router(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/status")
                .header(header::HOST, "rebind.test:7331")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    let body = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("error body");
    let error: serde_json::Value = serde_json::from_slice(&body).expect("error JSON");
    assert_eq!(error["code"], "misdirected_request");

    let (_directory, state) = test_state();
    let response = router(state)
        .oneshot(
            Request::builder()
                .uri("/v1/status")
                .body(Body::empty())
                .expect("hostless request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn host_policy_uses_explicit_remote_mode_instead_of_bind_address() {
    let mut config = Config::default();
    config
        .environment
        .insert("OWNER_TOKEN".into(), "owner-secret".into());
    config.auth.tokens.push(AuthTokenConfig {
        principal: "owner".into(),
        token_env: "OWNER_TOKEN".into(),
        scopes: vec![ADMIN_SCOPE.into()],
        acl: Vec::new(),
    });
    config.auth.allowed_hosts = vec!["docs.example.test".into()];
    let policy = AuthPolicy::from_config(&config).expect("auth policy");

    let (_local_directory, local_state) = test_state();
    let local = router(local_state.with_auth_policy_for_listener(policy.clone(), false));
    let host_rejected = local
        .clone()
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .header(header::HOST, "docs.example.test")
                .header(header::AUTHORIZATION, "Bearer owner-secret")
                .body(Body::empty())
                .expect("loopback mode request"),
        )
        .await
        .expect("loopback mode response");
    assert_eq!(host_rejected.status(), StatusCode::MISDIRECTED_REQUEST);
    let local_alias = local
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .header(header::HOST, "localhost:7331")
                .body(Body::empty())
                .expect("loopback alias request"),
        )
        .await
        .expect("loopback alias response");
    assert_eq!(local_alias.status(), StatusCode::OK);

    let (_remote_directory, remote_state) = test_state();
    let remote = router(remote_state.with_auth_policy_for_listener(policy, true));
    let remote_alias = remote
        .clone()
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .header(header::HOST, "localhost")
                .header(header::AUTHORIZATION, "Bearer owner-secret")
                .body(Body::empty())
                .expect("remote mode alias request"),
        )
        .await
        .expect("remote mode alias response");
    assert_eq!(remote_alias.status(), StatusCode::MISDIRECTED_REQUEST);
    let allowed = remote
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .header(header::HOST, "docs.example.test")
                .header(header::AUTHORIZATION, "Bearer owner-secret")
                .body(Body::empty())
                .expect("allowlisted remote request"),
        )
        .await
        .expect("allowlisted remote response");
    assert_eq!(allowed.status(), StatusCode::OK);
}

#[tokio::test]
async fn http_rate_limit_returns_retry_after_and_retryable_contract_error() {
    let (_directory, state) = test_state();
    let mut config = Config::default();
    config
        .environment
        .insert("AGENT_TOKEN".into(), "secret".into());
    config.auth.tokens.push(AuthTokenConfig {
        principal: "query-agent".into(),
        token_env: "AGENT_TOKEN".into(),
        scopes: vec![QUERY_SCOPE.into(), STATUS_SCOPE.into()],
        acl: Vec::new(),
    });
    config.auth.rate_limit.burst = 1;
    config.auth.rate_limit.requests_per_minute = 60;
    let policy = AuthPolicy::from_config(&config).expect("policy");
    let app = router(state.with_auth_policy(policy));

    let request = || {
        request_builder()
            .uri("/v1/provider/capabilities")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::empty())
            .expect("request")
    };
    let first = app
        .clone()
        .oneshot(request())
        .await
        .expect("first response");
    assert_eq!(first.status(), StatusCode::OK);
    let second = app.oneshot(request()).await.expect("second response");
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(second.headers()[header::RETRY_AFTER], "1");
    let body = to_bytes(second.into_body(), 64 * 1024)
        .await
        .expect("rate-limit body");
    let error: serde_json::Value = serde_json::from_slice(&body).expect("error JSON");
    assert_eq!(error["code"], "rate_limited");
    assert_eq!(error["retryable"], true);
}

#[tokio::test]
async fn sync_endpoints_require_admin_and_surface_status() {
    let (_directory, state) = test_state();
    let mut config = Config::default();
    config
        .environment
        .insert("WORK_TOKEN".into(), "work-secret".into());
    config
        .environment
        .insert("ADMIN_TOKEN".into(), "admin-secret".into());
    config.auth.tokens = vec![
        AuthTokenConfig {
            principal: "work-agent".into(),
            token_env: "WORK_TOKEN".into(),
            scopes: vec![QUERY_SCOPE.into()],
            acl: vec!["work".into()],
        },
        AuthTokenConfig {
            principal: "owner".into(),
            token_env: "ADMIN_TOKEN".into(),
            scopes: vec![ADMIN_SCOPE.into()],
            acl: vec!["work".into()],
        },
    ];
    let app = router(state.with_auth_policy(AuthPolicy::from_config(&config).expect("policy")));

    let query_response = app
        .clone()
        .oneshot(
            request_builder()
                .method("GET")
                .uri("/v1/sync/status")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("query-scope response");
    assert_eq!(query_response.status(), StatusCode::FORBIDDEN);

    let status_response = app
        .clone()
        .oneshot(
            request_builder()
                .method("GET")
                .uri("/v1/sync/status")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("admin status response");
    assert_eq!(status_response.status(), StatusCode::OK);
    let body = to_bytes(status_response.into_body(), 64 * 1024)
        .await
        .expect("status body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("status JSON");
    assert_eq!(value["journal_entries"], 0);
    assert_eq!(value["open_conflicts"], 0);

    let conflicts_response = app
        .clone()
        .oneshot(
            request_builder()
                .method("GET")
                .uri("/v1/sync/conflicts")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("conflicts response");
    assert_eq!(conflicts_response.status(), StatusCode::OK);
    let body = to_bytes(conflicts_response.into_body(), 64 * 1024)
        .await
        .expect("conflicts body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("conflicts JSON");
    assert_eq!(value["contract_version"], API_CONTRACT_VERSION);
    assert_eq!(value["conflicts"], serde_json::json!([]));

    let resolve_response = app
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/sync/conflicts/999/resolve")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"accept_remote":true}"#))
                .expect("request"),
        )
        .await
        .expect("resolve response");
    assert_eq!(resolve_response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn runtime_status_and_logs_are_available_only_to_an_admin() {
    let (directory, state) = test_state();
    let status_path = crate::supervisor::status_path(directory.path());
    std::fs::create_dir_all(status_path.parent().expect("status parent"))
        .expect("create status directory");
    std::fs::write(
        &status_path,
        serde_json::to_vec(&crate::supervisor::RuntimeStatus {
            updated_at_unix_seconds: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock")
                .as_secs(),
            children: vec![crate::supervisor::RuntimeChildStatus {
                name: "embedding".into(),
                state: "running".into(),
                pid: Some(42),
                restarts: 1,
                restart_backoff_seconds: None,
                last_exit_code: Some(1),
                rss_mb: Some(256),
                gpu_memory_mb: None,
                last_error: None,
                log: "fixture log".into(),
                readiness_basis: "process_liveness".into(),
                rss_state: "unknown".into(),
                rss_reason: Some("fixture does not expose RSS".into()),
                ..crate::supervisor::RuntimeChildStatus::default()
            }],
        })
        .expect("serialize status"),
    )
    .expect("write status");

    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };
    config
        .environment
        .insert("STATUS_TOKEN".into(), "status-secret".into());
    config
        .environment
        .insert("ADMIN_TOKEN".into(), "admin-secret".into());
    config.auth.tokens = vec![
        AuthTokenConfig {
            principal: "status-agent".into(),
            token_env: "STATUS_TOKEN".into(),
            scopes: vec![STATUS_SCOPE.into()],
            acl: Vec::new(),
        },
        AuthTokenConfig {
            principal: "owner".into(),
            token_env: "ADMIN_TOKEN".into(),
            scopes: vec![ADMIN_SCOPE.into()],
            acl: Vec::new(),
        },
    ];
    let policy = AuthPolicy::from_config(&config).expect("auth policy");
    let app = router(state.with_config(&config, false).with_auth_policy(policy));
    let request = |token: &str| {
        request_builder()
            .uri("/v1/runtime")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request")
    };

    let denied = app
        .clone()
        .oneshot(request("status-secret"))
        .await
        .expect("status-scope response");
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let allowed = app
        .oneshot(request("admin-secret"))
        .await
        .expect("admin response");
    assert_eq!(allowed.status(), StatusCode::OK);
    let body = to_bytes(allowed.into_body(), 64 * 1024)
        .await
        .expect("runtime status body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("runtime status JSON");
    assert_eq!(value["children"][0]["rss_mb"], 256);
    assert_eq!(
        value["children"][0]["gpu_memory_mb"],
        serde_json::Value::Null
    );
    assert_eq!(value["children"][0]["log"], "fixture log");
    assert_eq!(value["children"][0]["readiness_basis"], "process_liveness");
    assert_eq!(value["children"][0]["rss_state"], "unknown");
    assert_eq!(
        value["children"][0]["rss_reason"],
        "fixture does not expose RSS"
    );
}

#[tokio::test]
async fn code_symbol_api_returns_revision_aware_exact_definitions() {
    let (_directory, state) = test_state();
    let store = state.store.clone();
    let document = crate::model::Document {
        source: "code".into(),
        source_id: "repo:src/lib.rs".into(),
        title: "src/lib.rs".into(),
        content: "use dependency;\npub fn target_symbol() { helper(); }\nfn helper() {}".into(),
        uri: Some("code://repository/repo/src/lib.rs".into()),
        updated_at: chrono::Utc::now(),
        project: "work".into(),
        acl: vec!["work".into()],
        metadata: serde_json::json!({"code": {"repository_id": "repo", "revision": "abc:main:committed"}}),
    };
    state
        .store
        .upsert(&document, &[(document.content.clone(), vec![1.0; 16])])
        .expect("index code document");
    let mut hidden = document.clone();
    hidden.source_id = "repo-private:src/lib.rs".into();
    hidden.acl = vec!["personal".into()];
    hidden.metadata["code"]["repository_id"] = serde_json::json!("repo-private");
    state
        .store
        .upsert(&hidden, &[(hidden.content.clone(), vec![1.0; 16])])
        .expect("index hidden code document");
    let mut feature = document.clone();
    feature.source_id = "repo:feature/a:src/lib.rs".into();
    feature.metadata["code"]["branch"] = serde_json::json!("feature/a");
    feature.metadata["code"]["default_branch"] = serde_json::json!("main");
    feature.metadata["code"]["revision"] = serde_json::json!("def:feature/a:committed");
    store
        .upsert(&feature, &[(feature.content.clone(), vec![1.0; 16])])
        .expect("index feature branch");
    let mut many = document.clone();
    many.source_id = "repo-many:src/lib.rs".into();
    many.content = (0..60)
        .map(|index| format!("pub fn api_symbol_{index}() {{}}"))
        .collect::<Vec<_>>()
        .join("\n");
    many.metadata["code"]["repository_id"] = serde_json::json!("repo-many");
    state
        .store
        .upsert(&many, &[(many.content.clone(), vec![1.0; 16])])
        .expect("index row-cap fixture");
    let mut config = Config::default();
    config
        .environment
        .insert("WORK_TOKEN".into(), "work-secret".into());
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "work-agent".into(),
        token_env: "WORK_TOKEN".into(),
        scopes: vec![QUERY_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let app =
        router(state.with_auth_policy(AuthPolicy::from_config(&config).expect("auth policy")));
    let response = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/code/symbols")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"target_symbol","project":"work","source":"code","repository_id":"repo","revision":"abc:main:committed","language":"rust","file":"repo:src/lib.rs","qualified_name":"target_symbol","limit":100}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("symbol response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("symbol body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("symbol JSON");
    assert_eq!(value["contract_version"], API_CONTRACT_VERSION);
    assert_eq!(value["results"][0]["exact"], true);
    assert_eq!(
        value["results"][0]["symbol"]["revision"],
        "abc:main:committed"
    );
    assert_eq!(value["results"][0]["symbol"]["span"]["start_byte"], 16);
    for (branch, revision) in [
        (None, "abc:main:committed"),
        (Some("feature/a"), "def:feature/a:committed"),
    ] {
        let mut request = serde_json::json!({"query": "target_symbol", "limit": 1});
        if let Some(branch) = branch {
            request["branch"] = serde_json::json!(branch);
        }
        let response = app
            .clone()
            .oneshot(
                request_builder()
                    .method("POST")
                    .uri("/v1/code/symbols")
                    .header(header::AUTHORIZATION, "Bearer work-secret")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request.to_string()))
                    .expect("request"),
            )
            .await
            .expect("branch response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("branch body");
        let value: serde_json::Value = serde_json::from_slice(&body).expect("branch JSON");
        assert_eq!(value["results"][0]["symbol"]["revision"], revision);
        assert_eq!(value["results"][0]["ambiguous"], false);
    }

    let response = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/code/symbols")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"target_symbol","project":"work","source":"code","repository_id":"repo-private","limit":10}"#,
                ))
                .expect("hidden repository request"),
        )
        .await
        .expect("hidden repository response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("hidden repository body");
    let hidden_results: serde_json::Value =
        serde_json::from_slice(&body).expect("hidden repository JSON");
    assert!(
        hidden_results["results"]
            .as_array()
            .expect("hidden results")
            .is_empty()
    );

    let response = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/code/symbols")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"target_symbol","project":"work","language":"brainfuck"}"#,
                ))
                .expect("invalid symbol request"),
        )
        .await
        .expect("invalid symbol response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    // The handler's specific message survives the middleware.
    let body = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("invalid symbol body");
    let error: serde_json::Value = serde_json::from_slice(&body).expect("invalid symbol JSON");
    assert_eq!(error["message"], "language is unsupported");

    let response = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/code/symbols")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{"))
                .expect("malformed symbol request"),
        )
        .await
        .expect("malformed symbol response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/code/symbols")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("x".repeat(2 * 1024 * 1024 + 1)))
                .expect("oversized symbol request"),
        )
        .await
        .expect("oversized symbol response");
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(response.headers().contains_key("x-cortana-correlation-id"));
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("oversized symbol body");
    let error: serde_json::Value =
        serde_json::from_slice(&body).expect("oversized symbol error JSON");
    assert_eq!(error["code"], "invalid_request");

    let response = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/code/symbols")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"query":"target_symbol"}"#))
                .expect("unauthorized symbol request"),
        )
        .await
        .expect("unauthorized symbol response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let symbol_id = value["results"][0]["symbol"]["id"]
        .as_str()
        .expect("symbol id");
    let response = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/code/relations?symbol_id={symbol_id}&project=work&limit=100"
                ))
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("relation request"),
        )
        .await
        .expect("relation response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("relation body");
    let relations: serde_json::Value = serde_json::from_slice(&body).expect("relation JSON");
    assert!(
        relations["page"]["relations"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    assert!(
        relations["page"]["relations"]
            .as_array()
            .expect("relations")
            .len()
            <= 50
    );

    let response = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/code/symbols")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"fn","project":"work","source":"code","limit":100}"#,
                ))
                .expect("capped symbol request"),
        )
        .await
        .expect("capped symbol response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("capped symbol body");
    let capped: serde_json::Value = serde_json::from_slice(&body).expect("capped symbol JSON");
    assert_eq!(
        capped["results"].as_array().expect("capped symbols").len(),
        50
    );

    let audit = store.audit_events(50).expect("code read audit");
    assert!(audit.iter().any(|event| event.action == "code.symbols"));
    assert!(
        audit
            .iter()
            .any(|event| event.action == "code.symbols" && event.outcome == "invalid")
    );
    assert!(
        audit
            .iter()
            .any(|event| event.action == "code.symbols" && event.outcome == "unauthorized")
    );
    // Each failed request is audited once: the handler's two rejections as
    // "invalid", only the body-limit rejection by the middleware.
    let outcomes = |outcome: &str| {
        audit
            .iter()
            .filter(|event| event.action == "code.symbols" && event.outcome == outcome)
            .count()
    };
    assert_eq!(outcomes("invalid"), 2);
    assert_eq!(outcomes("transport_invalid"), 1);
    assert!(audit.iter().any(|event| event.action == "code.relations"));
}

#[test]
fn status_snapshot_cache_is_bounded_and_returns_cloned_stats() {
    let (_directory, state) = test_state();
    let stats = state.store.stats().expect("empty stats");
    for index in 0..40 {
        state.cache_status_stats(format!("principal-{index}"), stats.clone());
    }

    let cache = state.status_stats_cache.lock().expect("status cache lock");
    assert_eq!(cache.len(), 32);
    drop(cache);
    let cached = state
        .cached_status_stats("principal-39")
        .expect("latest snapshot");
    assert_eq!(cached.stats.documents, stats.documents);
}

struct UnavailableEmbedder;

struct DelayedEmbedder {
    delay: Duration,
}

#[async_trait]
impl Embedder for UnavailableEmbedder {
    async fn embed(&self, _input: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        anyhow::bail!("embedding provider unavailable")
    }

    fn fingerprint(&self) -> String {
        "unavailable:test".into()
    }
}

#[async_trait]
impl Embedder for DelayedEmbedder {
    async fn embed(&self, _input: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        tokio::time::sleep(self.delay).await;
        Ok(vec![vec![1.0]])
    }

    fn fingerprint(&self) -> String {
        "delayed:test".into()
    }
}

fn write_private_fixture(path: &std::path::Path, body: &str) {
    std::fs::write(path, body).expect("write fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .expect("secure fixture");
    }
}

fn write_auth_reload_fixture(
    directory: &std::path::Path,
    token_env: &str,
    token: &str,
    tokens: &str,
) -> std::path::PathBuf {
    let env_path = directory.join("secrets.env");
    write_private_fixture(&env_path, &format!("{token_env}={token}\n"));
    let config_path = directory.join("config.toml");
    write_private_fixture(
        &config_path,
        &format!("[runtime]\nenv_file = \"secrets.env\"\n\n[auth]\n{tokens}\n"),
    );
    config_path
}

fn google_source(token: Option<std::path::PathBuf>) -> SourceConfig {
    SourceConfig {
        name: "personal-gmail".into(),
        kind: "gmail".into(),
        project: "personal".into(),
        token,
        ..SourceConfig::default()
    }
}

fn github_source(token: Option<std::path::PathBuf>) -> SourceConfig {
    SourceConfig {
        name: "work-github".into(),
        kind: "github".into(),
        project: "work".into(),
        repositories: vec!["owner/repository".into()],
        token,
        ..SourceConfig::default()
    }
}

#[test]
fn google_token_file_with_access_token_authorizes_google_source() {
    let directory = tempdir().expect("temporary directory");
    let token = directory.path().join("google-token.json");
    write_private_fixture(&token, "{\"token\":\"abc\",\"client_id\":\"unused\"}\n");
    let summary = source_authorization_summary(&Config::default(), &google_source(Some(token)));

    assert!(summary.authorized);
    assert!(!summary.setup_required);
    assert!(matches!(
        summary.method,
        SourceAuthorizationMethod::GoogleOauth
    ));
}

#[test]
fn github_token_file_authorizes_github_source() {
    let directory = tempdir().expect("temporary directory");
    let token = directory.path().join("github-token.json");
    write_private_fixture(
        &token,
        "{\"access_token\":\"gho_test\",\"token_type\":\"bearer\"}\n",
    );
    let summary = source_authorization_summary(&Config::default(), &github_source(Some(token)));

    assert!(summary.authorized);
    assert!(!summary.setup_required);
    assert!(matches!(
        summary.method,
        SourceAuthorizationMethod::GithubOauth
    ));
}

#[test]
fn github_token_environment_requires_a_bearer_shaped_value() {
    // Process variables take precedence over config.environment, so the
    // test names a variable no runner sets (an ambient GITHUB_TOKEN would
    // otherwise decide the outcome).
    const TOKEN_ENV: &str = "CORTANA_TEST_UNSET_GITHUB_TOKEN_7F3A";
    assert!(std::env::var_os(TOKEN_ENV).is_none());
    let mut source = github_source(None);
    source.token_env = Some(TOKEN_ENV.into());
    let mut config = Config::default();
    config
        .environment
        .insert(TOKEN_ENV.into(), "gho_test\n".into());
    assert!(!source_authorization_summary(&config, &source).authorized);

    config
        .environment
        .insert(TOKEN_ENV.into(), "gho_test".into());
    let summary = source_authorization_summary(&config, &source);
    assert!(summary.authorized);
    assert!(!summary.setup_required);
}

#[test]
fn google_token_file_with_refresh_token_and_client_id_authorizes_google_source() {
    let directory = tempdir().expect("temporary directory");
    let token = directory.path().join("google-token.json");
    write_private_fixture(
        &token,
        "{\"refresh_token\":\"refresh\",\"client_id\":\"client-id\"}\n",
    );
    let summary = source_authorization_summary(&Config::default(), &google_source(Some(token)));

    assert!(summary.authorized);
    assert!(!summary.setup_required);
}

#[test]
fn google_token_file_without_credentials_is_not_authorized() {
    let directory = tempdir().expect("temporary directory");
    let token = directory.path().join("google-token.json");
    write_private_fixture(&token, "{\"foo\": \"bar\"}\n");

    let summary = source_authorization_summary(&Config::default(), &google_source(Some(token)));
    assert!(!summary.authorized);
    assert!(summary.setup_required);
}

#[test]
fn google_token_file_rejects_malformed_json() {
    let directory = tempdir().expect("temporary directory");
    let token = directory.path().join("google-token.json");
    write_private_fixture(&token, "{token: [\"unclosed\"\n");
    let summary = source_authorization_summary(&Config::default(), &google_source(Some(token)));

    assert!(!summary.authorized);
    assert!(summary.setup_required);
}

#[test]
fn google_token_file_rejects_non_object_payloads() {
    let directory = tempdir().expect("temporary directory");
    let token = directory.path().join("google-token.json");
    write_private_fixture(&token, "[]\n");

    let summary = source_authorization_summary(&Config::default(), &google_source(Some(token)));
    assert!(!summary.authorized);
    assert!(summary.setup_required);
}

#[test]
fn google_token_file_rejects_oversized_payload() {
    let directory = tempdir().expect("temporary directory");
    let token = directory.path().join("google-token.json");
    std::fs::write(&token, vec![b'{'; MAX_TOKEN_FILE_BYTES + 1]).expect("oversized fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600))
            .expect("secure fixture");
    }

    let summary = source_authorization_summary(&Config::default(), &google_source(Some(token)));
    assert!(!summary.authorized);
    assert!(summary.setup_required);
}

#[cfg(unix)]
#[test]
fn google_token_environment_value_rejects_symlinked_parent() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().expect("temporary directory");
    let real = directory.path().join("real");
    std::fs::create_dir(&real).expect("real token directory");
    let token = real.join("google-token.json");
    write_private_fixture(&token, "{\"token\":\"abc\"}\n");
    let linked = directory.path().join("linked");
    symlink(&real, &linked).expect("symlink token directory");

    let mut source = google_source(None);
    source.token_env = Some("GOOGLE_TOKEN_PATH".into());
    let mut config = Config::default();
    config.environment.insert(
        "GOOGLE_TOKEN_PATH".into(),
        linked.join("google-token.json").display().to_string(),
    );

    let summary = source_authorization_summary(&config, &source);
    assert!(!summary.authorized);
}

#[test]
fn google_token_environment_value_requires_an_absolute_valid_authorization_payload() {
    let directory = tempdir().expect("temporary directory");
    let token = directory.path().join("google-token.json");
    let mut source = google_source(None);
    source.token_env = Some("GOOGLE_TOKEN_PATH".into());
    let mut config = Config::default();

    config
        .environment
        .insert("GOOGLE_TOKEN_PATH".into(), token.display().to_string());
    let missing = source_authorization_summary(&config, &source);
    assert!(!missing.authorized);
    assert!(missing.setup_required);

    config.environment.insert(
        "GOOGLE_TOKEN_PATH".into(),
        "relative/google-token.json".into(),
    );
    assert!(!source_authorization_summary(&config, &source).authorized);

    write_private_fixture(&token, "{\"access_token\":\"abc\"}\n");
    config
        .environment
        .insert("GOOGLE_TOKEN_PATH".into(), token.display().to_string());
    let ready = source_authorization_summary(&config, &source);
    assert!(ready.authorized);
    assert!(!ready.setup_required);
}

#[test]
fn google_oauth_requires_a_token_destination_before_authorize() {
    let directory = tempdir().expect("temporary directory");
    let client = directory.path().join("oauth-client.json");
    write_private_fixture(&client, "{}\n");
    let mut source = google_source(None);
    source.oauth_client = Some(client);
    let summary = source_authorization_summary(&Config::default(), &source);

    assert!(!summary.authorized);
    assert!(summary.setup_required);
}

#[test]
fn google_oauth_client_can_authorize_to_a_new_token_destination() {
    let directory = tempdir().expect("temporary directory");
    let client = directory.path().join("oauth-client.json");
    let token = directory.path().join("google-token.json");
    write_private_fixture(&client, "{}\n");
    let mut source = google_source(Some(token));
    source.oauth_client = Some(client);
    let summary = source_authorization_summary(&Config::default(), &source);

    assert!(!summary.authorized);
    assert!(!summary.setup_required);
}

#[test]
fn fallback_workspaces_prefer_core_scopes_without_hiding_other_projects() {
    let workspaces = fallback_workspaces(
        &[],
        ["community", "special", "agents", "work", "personal"]
            .into_iter()
            .map(String::from),
    );
    let ids: Vec<_> = workspaces
        .iter()
        .map(|workspace| workspace.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["work", "personal", "special", "agents", "community"]
    );
    assert_eq!(workspaces[0].name, "Work");

    let explicit = vec![WorkspaceConfig {
        id: "custom".into(),
        name: "Custom".into(),
        account_label: Some("owner@example.com".into()),
        color: Some("#123456".into()),
    }];
    let preserved = fallback_workspaces(&explicit, ["work".into()]);
    assert_eq!(preserved.len(), 1);
    assert_eq!(preserved[0].id, "custom");
    assert_eq!(
        preserved[0].account_label.as_deref(),
        Some("owner@example.com")
    );
    assert_eq!(preserved[0].color.as_deref(), Some("#123456"));

    let oversized = (0..4)
        .map(|index| WorkspaceConfig {
            id: format!("workspace-{index}"),
            name: format!("Workspace {index}"),
            account_label: None,
            color: None,
        })
        .collect::<Vec<_>>();
    assert_eq!(fallback_workspaces(&oversized, std::iter::empty()).len(), 4);
}

#[test]
fn fallback_workspaces_keep_the_spelling_their_documents_are_stored_under() {
    // The web app sends the id back as the project filter, which is exact.
    let workspaces = fallback_workspaces(
        &[],
        ["Atlas", "Work", "atlas", "notes"]
            .into_iter()
            .map(String::from),
    );
    let ids: Vec<_> = workspaces
        .iter()
        .map(|workspace| workspace.id.as_str())
        .collect();
    assert_eq!(ids, vec!["Work", "Atlas", "atlas", "notes"]);
    let names: Vec<_> = workspaces
        .iter()
        .map(|workspace| workspace.name.as_str())
        .collect();
    assert_eq!(names, vec!["Work", "Atlas", "atlas", "Notes"]);
}

#[test]
fn fallback_workspaces_leave_out_documents_without_a_project() {
    // A workspace with an empty id cannot be opened by the web app.
    let workspaces = fallback_workspaces(&[], ["", "notes"].into_iter().map(String::from));
    let ids: Vec<_> = workspaces
        .iter()
        .map(|workspace| workspace.id.as_str())
        .collect();
    assert_eq!(ids, vec!["notes"]);
}

#[tokio::test]
async fn health_is_public_but_api_and_metrics_require_configured_token() {
    let (_directory, state) = test_state();
    let mut config = Config::default();
    config
        .environment
        .insert("SHARED_TOKEN".into(), "secret".into());
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "shared-agent".into(),
        token_env: "SHARED_TOKEN".into(),
        scopes: vec![QUERY_SCOPE.into(), STATUS_SCOPE.into(), ADMIN_SCOPE.into()],
        acl: Vec::new(),
    }];
    let policy = AuthPolicy::from_config(&config).expect("auth policy");
    let app = router(state.clone().with_auth_policy(policy));
    let health = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/healthz")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("health response");
    assert_eq!(health.status(), StatusCode::OK);

    let denied = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("denied response");
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    let authorized = app
        .oneshot(
            request_builder()
                .uri("/metrics")
                .header(header::AUTHORIZATION, "Bearer secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("metrics response");
    assert_eq!(authorized.status(), StatusCode::OK);

    let memory_denied = router(
        state
            .clone()
            .with_auth_policy(AuthPolicy::from_config(&config).expect("policy")),
    )
    .oneshot(
        request_builder()
            .method("POST")
            .uri("/v1/memory/recall")
            .header(header::AUTHORIZATION, "Bearer secret")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"query":"release notes"}"#))
            .expect("memory request"),
    )
    .await
    .expect("memory denial response");
    assert_eq!(memory_denied.status(), StatusCode::FORBIDDEN);
    let consolidation_denied = router(
        state
            .clone()
            .with_auth_policy(AuthPolicy::from_config(&config).expect("policy")),
    )
    .oneshot(
        request_builder()
            .method("POST")
            .uri("/v1/memory/candidates/hidden/consolidate")
            .header(header::AUTHORIZATION, "Bearer secret")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"policy":{"enabled":false}}"#))
            .expect("consolidation request"),
    )
    .await
    .expect("consolidation denial response");
    assert_eq!(consolidation_denied.status(), StatusCode::FORBIDDEN);
    let events = state.store.audit_events(10).expect("audit events");
    assert!(events.iter().any(|event| {
        event.action == "memory.candidate.consolidate" && event.outcome == "forbidden"
    }));
}

#[tokio::test]
async fn reflection_route_accepts_a_memory_scoped_principal_without_query_scope() {
    let (_directory, state) = test_state();
    let mut config = Config::default();
    config
        .environment
        .insert("MEMORY_TOKEN".into(), "memory-secret".into());
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "memory-agent".into(),
        token_env: "MEMORY_TOKEN".into(),
        scopes: vec![MEMORY_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let app =
        router(state.with_auth_policy(AuthPolicy::from_config(&config).expect("auth policy")));

    let response = app
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/memory/reflect")
                .header(header::AUTHORIZATION, "Bearer memory-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"objective":"Review launch risk","project":"work"}"#,
                ))
                .expect("reflection request"),
        )
        .await
        .expect("reflection response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("reflection body");
    let parsed: serde_json::Value =
        serde_json::from_slice(&body).expect("reflection JSON response");
    assert_eq!(parsed["objective"], "Review launch risk");
    assert_eq!(parsed["metrics"]["canonical_memory_mutated"], false);
}

#[tokio::test]
async fn memory_scoped_principal_can_read_control_state_but_cannot_bypass_supersession_approval() {
    let (_directory, state) = test_state();
    for index in 0..2 {
        state
            .store
            .propose_memory_candidate(
                &ObservationCandidateInput {
                    observation_kind: "evidence-backed".into(),
                    content_type: "semantic".into(),
                    retention_tier: "working".into(),
                    scope: "workspace".into(),
                    project: "work".into(),
                    title: format!("Candidate {index}"),
                    content: "Bounded review candidate".into(),
                    source: "api-test".into(),
                    source_id: format!("candidate-{index}"),
                    dedupe_key: None,
                    confidence: 0.8,
                    importance: 0.5,
                    sensitivity: "normal".into(),
                    acl: vec!["work".into()],
                    provenance: serde_json::json!({"test": true}),
                    expires_at: (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                },
                "memory-agent",
                &["work".into()],
                false,
            )
            .expect("candidate");
    }
    let mut config = Config::default();
    config
        .environment
        .insert("MEMORY_TOKEN".into(), "memory-secret".into());
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "memory-agent".into(),
        token_env: "MEMORY_TOKEN".into(),
        scopes: vec![MEMORY_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let app =
        router(state.with_auth_policy(AuthPolicy::from_config(&config).expect("auth policy")));

    let status = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/memory/consolidation/status")
                .header(header::AUTHORIZATION, "Bearer memory-secret")
                .body(Body::empty())
                .expect("status request"),
        )
        .await
        .expect("status response");
    assert_eq!(status.status(), StatusCode::OK);
    let status_body = to_bytes(status.into_body(), 8 * 1024)
        .await
        .expect("status body");
    let status_json: serde_json::Value = serde_json::from_slice(&status_body).expect("status JSON");
    assert_eq!(status_json["paused"], false);
    assert_eq!(status_json["can_control"], false);

    for path in [
        "/v1/memory/candidates?project=work&limit=1",
        "/v1/memory/candidates/export?project=work&limit=1",
    ] {
        let response = app
            .clone()
            .oneshot(
                request_builder()
                    .uri(path)
                    .header(header::AUTHORIZATION, "Bearer memory-secret")
                    .body(Body::empty())
                    .expect("candidate page request"),
            )
            .await
            .expect("candidate page response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("candidate page body");
        let page: serde_json::Value = serde_json::from_slice(&body).expect("candidate page JSON");
        assert_eq!(page["candidates"].as_array().map(Vec::len), Some(1));
        assert_eq!(page["truncated"], true);
    }

    let supersede = app
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/memory/candidates/missing/consolidate")
                .header(header::AUTHORIZATION, "Bearer memory-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "policy": crate::consolidation::ConsolidationPolicy::default(),
                        "action": "supersede",
                        "explicit_approval": false
                    })
                    .to_string(),
                ))
                .expect("supersede request"),
        )
        .await
        .expect("supersede response");
    assert_eq!(supersede.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn derived_memory_is_acl_scoped_non_mutating_and_inspectable_from_graph_and_reflection() {
    let (_directory, state) = test_state();
    let work = state
        .store
        .remember(&MemoryInput {
            kind: "semantic".into(),
            project: "work".into(),
            title: "Release policy".into(),
            content: "Release checks are required because quality matters".into(),
            source: "agent".into(),
            source_id: "work-derived".into(),
            dedupe_key: None,
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test": true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("work memory");
    let personal = state
        .store
        .remember(&MemoryInput {
            kind: "semantic".into(),
            project: "personal".into(),
            title: "Private policy".into(),
            content: "Private personal phrase".into(),
            source: "agent".into(),
            source_id: "personal-derived".into(),
            dedupe_key: None,
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["personal".into()],
            provenance: serde_json::json!({"test": true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("personal memory");
    let revision = state.store.memory_revision().expect("revision");
    let mut config = Config::default();
    config
        .environment
        .insert("MEMORY_TOKEN".into(), "memory-secret".into());
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "memory-agent".into(),
        token_env: "MEMORY_TOKEN".into(),
        scopes: vec![MEMORY_SCOPE.into(), QUERY_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let app = router(
        state
            .clone()
            .with_auth_policy(AuthPolicy::from_config(&config).expect("auth policy")),
    );

    let derived = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/memory/derived?project=work&limit=20")
                .header(header::AUTHORIZATION, "Bearer memory-secret")
                .body(Body::empty())
                .expect("derived request"),
        )
        .await
        .expect("derived response");
    assert_eq!(derived.status(), StatusCode::OK);
    let derived_body = to_bytes(derived.into_body(), 128 * 1024)
        .await
        .expect("derived body");
    let derived_json: serde_json::Value =
        serde_json::from_slice(&derived_body).expect("derived JSON");
    assert_eq!(derived_json["canonical_memory_mutated"], false);
    assert_eq!(derived_json["memory_revision"], revision);
    let serialized = String::from_utf8(derived_body.to_vec()).expect("UTF-8");
    assert!(serialized.contains(&work.id));
    assert!(!serialized.contains(&personal.id));
    assert_eq!(
        state.store.memory_revision().expect("stable revision"),
        revision
    );

    let graph = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/graph?project=work&limit=20&include_derived=true")
                .header(header::AUTHORIZATION, "Bearer memory-secret")
                .body(Body::empty())
                .expect("graph request"),
        )
        .await
        .expect("graph response");
    assert_eq!(graph.status(), StatusCode::OK);
    let graph_body = to_bytes(graph.into_body(), 128 * 1024)
        .await
        .expect("graph body");
    let graph_json: serde_json::Value = serde_json::from_slice(&graph_body).expect("graph JSON");
    let observation = graph_json["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["kind"] == "observation"))
        .expect("derived observation node");
    assert_eq!(
        observation["contract_version"],
        crate::knowledge_graph::GraphContract::VERSION
    );
    assert_eq!(
        observation["representation_contract_version"],
        crate::derived::DERIVED_MEMORY_CONTRACT_VERSION
    );
    assert_eq!(
        observation["derivation_version"],
        crate::derived::DERIVATION_ENGINE_VERSION
    );
    assert_eq!(observation["memory_revision"], revision);
    assert_eq!(observation["citation_authority"], false);
    assert!(
        observation["supporting_memory_ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == &work.id))
    );

    let mut query_config = Config::default();
    query_config
        .environment
        .insert("QUERY_TOKEN".into(), "query-secret".into());
    query_config.auth.tokens = vec![AuthTokenConfig {
        principal: "query-agent".into(),
        token_env: "QUERY_TOKEN".into(),
        scopes: vec![QUERY_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let query_only_app = router(
        state
            .clone()
            .with_auth_policy(AuthPolicy::from_config(&query_config).expect("query policy")),
    );
    let denied_graph = query_only_app
        .oneshot(
            request_builder()
                .uri("/v1/graph?project=work&include_derived=true")
                .header(header::AUTHORIZATION, "Bearer query-secret")
                .body(Body::empty())
                .expect("query-only graph request"),
        )
        .await
        .expect("query-only graph response");
    assert_eq!(denied_graph.status(), StatusCode::FORBIDDEN);

    let reflection = app
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/memory/reflect")
                .header(header::AUTHORIZATION, "Bearer memory-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"objective":"Inspect release policy","project":"work","include_derived":true}"#,
                ))
                .expect("reflection request"),
        )
        .await
        .expect("reflection response");
    assert_eq!(reflection.status(), StatusCode::OK);
    let reflection_body = to_bytes(reflection.into_body(), 128 * 1024)
        .await
        .expect("reflection body");
    let reflection_json: serde_json::Value =
        serde_json::from_slice(&reflection_body).expect("reflection JSON");
    assert!(
        reflection_json["derived_representations"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    assert_eq!(
        state.store.memory_revision().expect("stable revision"),
        revision
    );
}

#[tokio::test]
async fn remote_readiness_requires_bearer_but_liveness_stays_public() {
    let (_directory, state) = test_state();
    let mut config = Config::default();
    config
        .environment
        .insert("REMOTE_TOKEN".into(), "remote-secret".into());
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "remote-agent".into(),
        token_env: "REMOTE_TOKEN".into(),
        scopes: vec![QUERY_SCOPE.into(), STATUS_SCOPE.into()],
        acl: Vec::new(),
    }];
    config.auth.allowed_hosts = vec!["127.0.0.1".into()];
    let policy = AuthPolicy::from_config(&config).expect("auth policy");
    let app = router(state.with_auth_policy_for_listener(policy, true));

    let health = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/healthz")
                .body(Body::empty())
                .expect("health request"),
        )
        .await
        .expect("health response");
    assert_eq!(health.status(), StatusCode::OK);

    let denied = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/readyz")
                .body(Body::empty())
                .expect("readiness request"),
        )
        .await
        .expect("readiness response");
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    let authorized = app
        .oneshot(
            request_builder()
                .uri("/readyz")
                .header(header::AUTHORIZATION, "Bearer remote-secret")
                .body(Body::empty())
                .expect("authorized readiness request"),
        )
        .await
        .expect("authorized readiness response");
    assert_ne!(authorized.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn auth_reload_rotates_http_tokens_and_revokes_the_old_value() {
    let (directory, state) = test_state();
    let config_path = write_auth_reload_fixture(
        directory.path(),
        "CORTANA_TOKEN",
        "old-secret",
        "[[auth.tokens]]\nprincipal = \"admin-agent\"\ntoken_env = \"CORTANA_TOKEN\"\nscopes = [\"query\", \"status\", \"admin\"]\n",
    );
    let mut config = Config::load(Some(&config_path)).expect("config");
    config.load_environment().expect("environment");
    let policy = AuthPolicy::from_config(&config).expect("policy");
    let state = state
        .with_auth_policy(policy)
        .with_auth_config_path(&config_path);
    let app = router(state.clone());

    let before = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer old-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(before.status(), StatusCode::OK);

    write_private_fixture(
        &directory.path().join("secrets.env"),
        "CORTANA_TOKEN=new-secret\n",
    );
    let reloaded = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/auth/reload")
                .header(header::AUTHORIZATION, "Bearer old-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("reload response");
    assert_eq!(reloaded.status(), StatusCode::OK);

    let revoked = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer old-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("revoked response");
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    let current = app
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer new-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("current response");
    assert_eq!(current.status(), StatusCode::OK);
}

#[tokio::test]
async fn auth_reload_does_not_reset_admin_principal_rate_limit_buckets() {
    let (directory, state) = test_state();
    let config_path = write_auth_reload_fixture(
        directory.path(),
        "CORTANA_TOKEN",
        "admin-secret",
        "rate_limit.requests_per_minute = 60\nrate_limit.burst = 1\n\n[[auth.tokens]]\nprincipal = \"admin-agent\"\ntoken_env = \"CORTANA_TOKEN\"\nscopes = [\"query\", \"status\", \"admin\"]\n",
    );
    let mut config = Config::load(Some(&config_path)).expect("config");
    config.load_environment().expect("environment");
    let policy = AuthPolicy::from_config(&config).expect("policy");
    let state = state
        .with_auth_policy(policy)
        .with_auth_config_path(&config_path);
    let app = router(state);

    let reload = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/auth/reload")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("reload request"),
        )
        .await
        .expect("reload response");
    assert_eq!(reload.status(), StatusCode::OK);

    let status = app
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("status request"),
        )
        .await
        .expect("status response");
    assert_eq!(status.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(status.headers()[header::RETRY_AFTER], "1");
}

#[tokio::test]
async fn auth_reload_preserves_last_good_policy_on_invalid_config() {
    let (directory, state) = test_state();
    let config_path = write_auth_reload_fixture(
        directory.path(),
        "CORTANA_TOKEN",
        "stable-secret",
        "[[auth.tokens]]\nprincipal = \"admin-agent\"\ntoken_env = \"CORTANA_TOKEN\"\nscopes = [\"query\", \"status\", \"admin\"]\n",
    );
    let mut config = Config::load(Some(&config_path)).expect("config");
    config.load_environment().expect("environment");
    let policy = AuthPolicy::from_config(&config).expect("policy");
    let state = state
        .with_auth_policy(policy)
        .with_auth_config_path(&config_path);
    let app = router(state.clone());

    write_private_fixture(&directory.path().join("secrets.env"), "CORTANA_TOKEN=\n");
    let failed = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/auth/reload")
                .header(header::AUTHORIZATION, "Bearer stable-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("reload response");
    assert_eq!(failed.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let still_valid = app
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer stable-secret")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("status response");
    assert_eq!(still_valid.status(), StatusCode::OK);
    let audit = state.store.audit_events(10).expect("audit events");
    assert!(audit.iter().any(|event| {
        event.action == "auth.reload"
            && event.outcome == "failed"
            && event.principal == "admin-agent"
            && event.project.is_none()
            && event.source.is_none()
    }));
}

#[test]
fn remote_listener_cannot_be_deauthenticated_by_reload() {
    let (_directory, state) = test_state();
    let mut config = Config::default();
    config
        .environment
        .insert("REMOTE_TOKEN".into(), "secret".into());
    config.auth.tokens.push(AuthTokenConfig {
        principal: "remote-admin".into(),
        token_env: "REMOTE_TOKEN".into(),
        scopes: vec![QUERY_SCOPE.into(), STATUS_SCOPE.into(), ADMIN_SCOPE.into()],
        acl: Vec::new(),
    });
    config.auth.allowed_hosts = vec!["127.0.0.1".into()];
    let policy = AuthPolicy::from_config(&config).expect("policy");
    let state = state.with_auth_policy_for_listener(policy, true);
    assert!(state.replace_auth_policy(AuthPolicy::default()).is_err());
    assert!(state.auth_policy().requires_token());
}

#[tokio::test]
async fn readiness_probe_fails_closed_when_embedding_provider_stalls() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let state = AppState::new(
        store,
        Arc::new(DelayedEmbedder {
            delay: Duration::from_secs(60),
        }),
    );
    let started = Instant::now();
    let response = ready_with_probe_timeout(state, Duration::from_millis(10))
        .await
        .into_response();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn readiness_stats_probe_fails_closed_when_store_stats_stall() {
    let started = Instant::now();
    let result = blocking_stats_with_timeout(
        || {
            std::thread::sleep(Duration::from_millis(25));
            Err::<StoreStats, _>(anyhow!("unexpected stats completion"))
        },
        Duration::from_millis(1),
    )
    .await;

    let error = result.expect_err("stalled stats probe must fail closed");
    assert!(
        error
            .to_string()
            .contains("readiness stats probe timed out")
    );
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn remote_bind_requires_a_configured_bearer_token() {
    let (_directory, state) = test_state();
    let error = serve(state, "0.0.0.0:0", None, ServeMode::PlaintextRemote)
        .await
        .expect_err("remote bind without configured auth must fail closed");
    assert!(
        error
            .to_string()
            .contains("--allow-remote requires a bearer token and auth.allowed_hosts")
    );
}

#[tokio::test]
async fn a_port_in_use_is_reported_with_its_address() {
    let (_directory, state) = test_state();
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = taken.local_addr().unwrap().to_string();
    let mut config = Config::default();
    config.auth.allow_unauthenticated_loopback = true;
    let state = state.with_auth_policy(AuthPolicy::from_config(&config).expect("policy"));
    let error = serve(state, &address, None, ServeMode::Local)
        .await
        .expect_err("the port is taken");
    assert!(format!("{error:#}").contains(&address), "{error:#}");
}

#[tokio::test]
async fn context_uses_the_configured_token_budget_unless_the_request_names_one() {
    let (_directory, state) = test_state();
    let mut config = Config::default();
    config.query.context_tokens = 4_096;
    let app = router(state.with_config(&config, false));
    for (body, expected) in [
        (serde_json::json!({"query": "budget"}), 4_096),
        (
            serde_json::json!({"query": "budget", "max_tokens": 1_024}),
            1_024,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                request_builder()
                    .method("POST")
                    .uri("/v1/context")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("context body");
        let bundle: serde_json::Value = serde_json::from_slice(&bytes).expect("context JSON");
        assert_eq!(bundle["metrics"]["max_tokens"], expected);
    }
}

#[tokio::test]
async fn context_rejects_oversized_bodies() {
    let (_directory, state) = test_state();
    let response = router(state)
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/context")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("x".repeat(1024 * 1024 + 1)))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn search_rejects_oversized_queries_before_embedding() {
    let (_directory, state) = test_state();
    let body = serde_json::to_vec(&serde_json::json!({
        "query": "x".repeat(retrieval::MAX_QUERY_BYTES + 1)
    }))
    .expect("request JSON");
    let response = router(state)
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn retrieval_rejects_oversized_scope_filters() {
    let (_directory, state) = test_state();
    let body = serde_json::to_vec(&serde_json::json!({
        "query": "release",
        "project": "x".repeat(MAX_DOCUMENT_SCOPE_LENGTH + 1)
    }))
    .expect("request JSON");
    let response = router(state)
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn retrieval_rejects_control_characters_in_scope_filters() {
    let (_directory, state) = test_state();
    let body = serde_json::to_vec(&serde_json::json!({
        "query": "release",
        "source": "slack\u{0000}work"
    }))
    .expect("request JSON");
    let response = router(state)
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn document_errors_render_the_contract_envelope() {
    let (_directory, state) = test_state();
    let response = router(state)
        .oneshot(
            request_builder()
                .uri("/v1/documents/deadbeefdeadbeefdeadbeefdeadbeef")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(
        !response
            .headers()
            .get("x-cortana-correlation-id")
            .expect("correlation id header")
            .is_empty()
    );
    let body = serde_json::from_slice::<serde_json::Value>(
        &to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("error body"),
    )
    .expect("error envelope JSON");
    assert_eq!(body["code"], "not_found");
    assert_eq!(body["retryable"], false);
    assert_eq!(body["contract_version"], API_CONTRACT_VERSION);
    assert_eq!(body["message"], "document not found");
    assert!(body["correlation_id"].as_str().is_some());
}

#[tokio::test]
async fn status_reports_safe_ingestion_mode_and_configured_sources() {
    let (directory, state) = test_state();
    let mut config: Config = toml::from_str(
        r##"
            [ingestion]
            max_documents_per_source = 25
            max_bytes_per_source = 4096
            max_duration_seconds = 45
            request_concurrency = 1

            [[workspaces]]
            id = "work"
            name = "Work"
            account_label = "team@example.com"
            color = "#5A9BD5"

            [[sources]]
            name = "code"
            kind = "filesystem"
            enabled = false
            project = "work"
            source = "work-code"
            acl = ["work", "admin"]
            root = "/tmp/code"
            "##,
    )
    .expect("configuration");
    config.data_dir = directory.path().to_path_buf();
    let state = state.with_config(&config, false);
    let validation_fingerprint = source_validation::configuration_fingerprint(
        config.sources.first().expect("configured source"),
    )
    .expect("validation fingerprint");
    source_validation::record(
        &config.data_dir,
        SourceValidationStatus {
            source: "code".into(),
            project: "work".into(),
            kind: "filesystem".into(),
            status: "succeeded".into(),
            validated_at: chrono::Utc::now(),
            documents: Some(7),
            bytes: Some(512),
            secret_paths_skipped: None,
            max_documents: 25,
            max_bytes: 4096,
            max_seconds: 45,
            configuration_fingerprint: Some(validation_fingerprint),
            complete: None,
            error: None,
        },
    )
    .expect("validation state");
    let response = router(state)
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("status response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("status body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("status JSON");
    assert_eq!(value["ingestion"]["mode"], "manual");
    assert_eq!(value["ingestion"]["scheduled"], false);
    assert_eq!(
        value["ingestion"]["configured_sources"][0]["source"],
        "work-code"
    );
    assert_eq!(
        value["ingestion"]["configured_sources"][0]["enabled"],
        false
    );
    assert_eq!(
        value["ingestion"]["configured_sources"][0]["validation"]["status"],
        "succeeded"
    );
    assert!(
        value["ingestion"]["configured_sources"][0]["validation"]
            .get("configuration_fingerprint")
            .is_none()
    );
    assert_eq!(
        value["ingestion"]["configured_sources"][0]["acl"],
        serde_json::json!(["work", "admin"])
    );
    assert_eq!(
        value["ingestion"]["configured_sources"][0]["authorization"]["method"],
        "none"
    );
    assert_eq!(
        value["ingestion"]["configured_sources"][0]["authorization"]["setup_required"],
        false
    );
    assert_eq!(
        value["ingestion"]["configured_sources"][0]["authorization"]["authorized"],
        true
    );
    assert_eq!(value["ingestion"]["max_documents_per_source"], 25);
    assert_eq!(value["ingestion"]["validation_max_age_hours"], 168);
    assert_eq!(value["ingestion"]["sync_freshness_hours"], 48);
    assert!(
        value["ingestion"]["configured_sources"][0]["validation"]["fresh"]
            .as_bool()
            .is_some_and(|fresh| fresh)
    );
    assert!(
        value["ingestion"]["configured_sources"][0]["validation"]["age_seconds"]
            .as_u64()
            .is_some_and(|age| age <= 3_600)
    );
    assert_eq!(value["query"]["mode"], "extractive");
    assert_eq!(value["query"]["max_planned_queries"], 4);
    assert_eq!(value["query_cache_entries"], 0);
    assert_eq!(value["sync_runs"], serde_json::json!([]));
    assert_eq!(value["workspaces"][0]["id"], "work");
    assert_eq!(value["workspaces"][0]["account_label"], "team@example.com");
}

#[test]
fn scoped_status_source_inventory_follows_principal_acl() {
    let directory = tempdir().expect("temporary directory");
    let mut config: Config = toml::from_str(
        r#"
            [[sources]]
            name = "work-drive"
            kind = "google-drive"
            project = "work"
            acl = ["work"]

            [[sources]]
            name = "personal-notes"
            kind = "apple-notes"
            project = "personal"
            acl = ["personal"]

            [[sources]]
            name = "public-reference"
            kind = "filesystem"
            project = "reference"
            "#,
    )
    .expect("configuration");
    config.data_dir = directory.path().to_path_buf();

    let mut auth_config = Config::default();
    auth_config
        .environment
        .insert("WORK_TOKEN".into(), "work-secret".into());
    auth_config.auth.tokens = vec![AuthTokenConfig {
        principal: "work-agent".into(),
        token_env: "WORK_TOKEN".into(),
        scopes: vec![STATUS_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let principal = AuthPolicy::from_config(&auth_config)
        .expect("policy")
        .authenticate("work-secret")
        .expect("principal");

    let status = IngestionStatus::from_config(&config, false).visible_to(&principal);
    let names = status
        .configured_sources
        .iter()
        .map(|source| source.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["work-drive"]);

    let mut admin_config = auth_config;
    admin_config.auth.tokens[0].scopes = vec![ADMIN_SCOPE.into()];
    let admin = AuthPolicy::from_config(&admin_config)
        .expect("admin policy")
        .authenticate("work-secret")
        .expect("admin principal");
    let admin_status = IngestionStatus::from_config(&config, false).visible_to(&admin);
    let admin_names = admin_status
        .configured_sources
        .iter()
        .map(|source| source.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        admin_names,
        vec!["work-drive", "personal-notes", "public-reference"]
    );
}

#[tokio::test]
async fn scoped_status_includes_sync_runs_for_acl_visible_sources_without_documents() {
    let (_directory, state) = test_state();
    let failed = state
        .store
        .begin_sync("work-drive", "work", 100, 2_048, 30)
        .expect("begin failed sync");
    state
        .store
        .finish_sync(&failed, SyncRunStatus::Failed, None, None, None)
        .expect("finish failed sync");
    let running = state
        .store
        .begin_sync("personal-notes", "personal", 50, 1_024, 60)
        .expect("begin running sync");
    for (project, acl, source_id) in [
        ("work", "work", "work-status-memory"),
        ("personal", "personal", "personal-status-memory"),
    ] {
        state
            .store
            .remember(&MemoryInput {
                kind: "semantic".into(),
                project: project.into(),
                title: format!("{project} status memory"),
                content: format!("{project} status context."),
                source: "agent".into(),
                source_id: source_id.into(),
                dedupe_key: None,
                confidence: 0.8,
                importance: 0.7,
                acl: vec![acl.into()],
                provenance: serde_json::json!({"test":true}),
                supersedes_id: None,
                valid_until: None,
            })
            .expect("memory");
    }
    let store = state.store.clone();

    let mut config: Config = toml::from_str(
        r#"
            [[sources]]
            name = "work-drive"
            kind = "google-drive"
            project = "work"
            acl = ["work"]

            [[sources]]
            name = "personal-notes"
            kind = "apple-notes"
            project = "personal"
            acl = ["personal"]
            "#,
    )
    .expect("configuration");
    config.data_dir = _directory.path().to_path_buf();
    config.auth.tokens = vec![
        AuthTokenConfig {
            principal: "work-agent".into(),
            token_env: "WORK_TOKEN".into(),
            scopes: vec![STATUS_SCOPE.into()],
            acl: vec!["work".into()],
        },
        AuthTokenConfig {
            principal: "personal-agent".into(),
            token_env: "PERSONAL_TOKEN".into(),
            scopes: vec![STATUS_SCOPE.into()],
            acl: vec!["personal".into()],
        },
        AuthTokenConfig {
            principal: "auditor".into(),
            token_env: "ADMIN_TOKEN".into(),
            scopes: vec![ADMIN_SCOPE.into(), STATUS_SCOPE.into()],
            acl: Vec::new(),
        },
    ];
    config
        .environment
        .insert("WORK_TOKEN".into(), "work-secret".into());
    config
        .environment
        .insert("PERSONAL_TOKEN".into(), "personal-secret".into());
    config
        .environment
        .insert("ADMIN_TOKEN".into(), "admin-secret".into());
    let policy = AuthPolicy::from_config(&config).expect("auth policy");
    let app = router(state.with_config(&config, false).with_auth_policy(policy));

    let work_status = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("status request"),
        )
        .await
        .expect("status response");
    assert_eq!(work_status.status(), StatusCode::OK);
    let work_body = to_bytes(work_status.into_body(), 1024 * 1024)
        .await
        .expect("status body");
    let work_value: serde_json::Value = serde_json::from_slice(&work_body).expect("status JSON");
    assert_eq!(work_value["documents"], 0);
    assert_eq!(work_value["sources"], serde_json::json!([]));
    assert_eq!(work_value["memory"]["active"], 1);
    assert_eq!(work_value["memory"]["total"], 1);
    let work_runs = work_value["sync_runs"].as_array().expect("sync runs");
    assert_eq!(work_runs.len(), 1);
    assert_eq!(work_runs[0]["source"], "work-drive");
    assert_eq!(work_runs[0]["project"], "work");
    assert_eq!(work_runs[0]["status"], "failed");
    assert!(work_runs[0]["completed_at"].is_string());
    assert_eq!(work_runs[0]["budget_documents"], 100);

    let personal_status = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer personal-secret")
                .body(Body::empty())
                .expect("status request"),
        )
        .await
        .expect("status response");
    assert_eq!(personal_status.status(), StatusCode::OK);
    let personal_body = to_bytes(personal_status.into_body(), 1024 * 1024)
        .await
        .expect("status body");
    let personal_value: serde_json::Value =
        serde_json::from_slice(&personal_body).expect("status JSON");
    assert_eq!(personal_value["memory"]["active"], 1);
    assert_eq!(personal_value["memory"]["total"], 1);
    let personal_runs = personal_value["sync_runs"].as_array().expect("sync runs");
    assert_eq!(personal_runs.len(), 1);
    assert_eq!(personal_runs[0]["source"], "personal-notes");
    assert_eq!(personal_runs[0]["status"], "running");
    assert!(personal_runs[0]["completed_at"].is_null());

    let admin_status = app
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("status request"),
        )
        .await
        .expect("status response");
    assert_eq!(admin_status.status(), StatusCode::OK);
    let admin_body = to_bytes(admin_status.into_body(), 1024 * 1024)
        .await
        .expect("status body");
    let admin_value: serde_json::Value = serde_json::from_slice(&admin_body).expect("status JSON");
    assert_eq!(admin_value["memory"]["active"], 2);
    assert_eq!(admin_value["memory"]["total"], 2);
    let admin_runs = admin_value["sync_runs"].as_array().expect("sync runs");
    assert_eq!(admin_runs.len(), 2, "owner view keeps every run");

    store
        .finish_sync(&running, SyncRunStatus::Cancelled, None, None, None)
        .expect("finish running sync");
}

#[test]
fn status_marks_a_current_validation_fresh_with_a_bounded_age() {
    let directory = tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        sources: vec![google_source(None)],
        ..Config::default()
    };
    config.ingestion.validation_max_age_hours = 24;
    let source = config.sources.first().expect("configured source");
    let fingerprint =
        source_validation::configuration_fingerprint(source).expect("validation fingerprint");
    source_validation::record(
        &config.data_dir,
        SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "succeeded".into(),
            validated_at: chrono::Utc::now() - chrono::Duration::hours(2),
            documents: Some(1),
            bytes: Some(1),
            secret_paths_skipped: None,
            max_documents: 25,
            max_bytes: 1024,
            max_seconds: 60,
            configuration_fingerprint: Some(fingerprint),
            complete: None,
            error: None,
        },
    )
    .expect("validation state");

    let status = IngestionStatus::from_config(&config, false);
    let validation = status.configured_sources[0]
        .validation
        .as_ref()
        .expect("current validation");
    assert!(validation.fresh);
    // The age only grows between recording and inspection, so a lower bound
    // of the fixture age (minus sub-second recording skew) is stable.
    assert!(validation.age_seconds >= 2 * 3_600 - 5);
    assert_eq!(status.validation_max_age_hours, 24);
}

#[test]
fn status_marks_a_lapsed_validation_expired_and_honors_an_unlimited_bound() {
    let directory = tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        sources: vec![google_source(None)],
        ..Config::default()
    };
    config.ingestion.validation_max_age_hours = 24;
    let source = config.sources.first().expect("configured source");
    let fingerprint =
        source_validation::configuration_fingerprint(source).expect("validation fingerprint");
    source_validation::record(
        &config.data_dir,
        SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "succeeded".into(),
            validated_at: chrono::Utc::now() - chrono::Duration::hours(200),
            documents: Some(1),
            bytes: Some(1),
            secret_paths_skipped: None,
            max_documents: 25,
            max_bytes: 1024,
            max_seconds: 60,
            configuration_fingerprint: Some(fingerprint),
            complete: None,
            error: None,
        },
    )
    .expect("validation state");

    let status = IngestionStatus::from_config(&config, false);
    let validation = status.configured_sources[0]
        .validation
        .as_ref()
        .expect("persisted validation");
    assert!(!validation.fresh);
    assert!(validation.age_seconds >= 200 * 3_600);

    // `0` disables the freshness bound: the same lapsed record stays fresh.
    config.ingestion.validation_max_age_hours = 0;
    let status = IngestionStatus::from_config(&config, false);
    let validation = status.configured_sources[0]
        .validation
        .as_ref()
        .expect("persisted validation");
    assert!(validation.fresh);
}

#[test]
fn status_marks_a_future_validation_stale_but_keeps_zero_age() {
    let directory = tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        sources: vec![google_source(None)],
        ..Config::default()
    };
    config.ingestion.validation_max_age_hours = 24;
    let source = config.sources.first().expect("configured source");
    let fingerprint =
        source_validation::configuration_fingerprint(source).expect("validation fingerprint");
    source_validation::record(
        &config.data_dir,
        SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "succeeded".into(),
            validated_at: chrono::Utc::now() + chrono::Duration::hours(2),
            documents: Some(1),
            bytes: Some(1),
            secret_paths_skipped: None,
            max_documents: 25,
            max_bytes: 1024,
            max_seconds: 60,
            configuration_fingerprint: Some(fingerprint),
            complete: None,
            error: None,
        },
    )
    .expect("validation state");

    let status = IngestionStatus::from_config(&config, false);
    let validation = status.configured_sources[0]
        .validation
        .as_ref()
        .expect("persisted validation");
    assert!(!validation.fresh);
    assert_eq!(validation.age_seconds, 0);

    // `0` disables the freshness bound: the same future record stays fresh.
    config.ingestion.validation_max_age_hours = 0;
    let status = IngestionStatus::from_config(&config, false);
    let validation = status.configured_sources[0]
        .validation
        .as_ref()
        .expect("persisted validation");
    assert!(validation.fresh);
    assert_eq!(validation.age_seconds, 0);
}

#[test]
fn stale_source_validation_is_hidden_from_status() {
    let directory = tempdir().expect("temporary directory");
    let mut config = Config {
        data_dir: directory.path().to_path_buf(),
        sources: vec![google_source(None)],
        ..Config::default()
    };
    let source = config.sources.first().expect("configured source");
    let fingerprint =
        source_validation::configuration_fingerprint(source).expect("validation fingerprint");
    source_validation::record(
        &config.data_dir,
        SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "succeeded".into(),
            validated_at: chrono::Utc::now(),
            documents: Some(1),
            bytes: Some(1),
            secret_paths_skipped: None,
            max_documents: 25,
            max_bytes: 1024,
            max_seconds: 60,
            configuration_fingerprint: Some(fingerprint),
            complete: None,
            error: None,
        },
    )
    .expect("validation state");

    config.sources[0].query = Some("from:changed".into());
    let status = IngestionStatus::from_config(&config, false);
    assert!(status.configured_sources[0].validation.is_none());
}

#[test]
fn source_validation_diagnostics_are_generic_in_public_status() {
    let directory = tempdir().expect("temporary directory");
    let config = Config {
        data_dir: directory.path().to_path_buf(),
        sources: vec![google_source(None)],
        ..Config::default()
    };
    let source = config.sources.first().expect("configured source");
    let fingerprint =
        source_validation::configuration_fingerprint(source).expect("validation fingerprint");
    source_validation::record(
        &config.data_dir,
        SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "failed".into(),
            validated_at: chrono::Utc::now(),
            documents: None,
            bytes: None,
            secret_paths_skipped: None,
            max_documents: 25,
            max_bytes: 1024,
            max_seconds: 60,
            configuration_fingerprint: Some(fingerprint),
            complete: None,
            error: Some("Bearer top-secret /Users/amf/private".into()),
        },
    )
    .expect("validation state");

    let status = IngestionStatus::from_config(&config, false);
    let validation = status.configured_sources[0]
        .validation
        .as_ref()
        .expect("failed validation");
    assert_eq!(
        validation.error.as_deref(),
        Some("source validation failed")
    );
    assert!(
        !serde_json::to_string(validation)
            .expect("validation JSON")
            .contains("top-secret")
    );
}

#[test]
fn source_validation_exposes_google_connector_reason() {
    let directory = tempdir().expect("temporary directory");
    let config = Config {
        data_dir: directory.path().to_path_buf(),
        sources: vec![google_source(None)],
        ..Config::default()
    };
    let source = config.sources.first().expect("configured source");
    let fingerprint =
        source_validation::configuration_fingerprint(source).expect("validation fingerprint");
    source_validation::record(
        &config.data_dir,
        SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "failed".into(),
            validated_at: chrono::Utc::now(),
            documents: None,
            bytes: None,
            secret_paths_skipped: None,
            max_documents: 25,
            max_bytes: 1024,
            max_seconds: 60,
            configuration_fingerprint: Some(fingerprint),
            complete: None,
            error: Some("Drive listing is incomplete; refusing partial snapshot".into()),
        },
    )
    .expect("validation state");

    let status = IngestionStatus::from_config(&config, false);
    let validation = status.configured_sources[0]
        .validation
        .as_ref()
        .expect("failed validation");
    assert_eq!(
        validation.error.as_deref(),
        Some("google source snapshot was incomplete")
    );
    assert_eq!(validation.error_category, Some("connector"));
}

#[test]
fn validation_state_errors_are_generic_to_callers() {
    let directory = tempdir().expect("temporary directory");
    write_private_fixture(
        &directory.path().join("source-validations.json"),
        "{\"sources\": invalid}",
    );
    let config = Config {
        data_dir: directory.path().to_path_buf(),
        ..Config::default()
    };

    let status = IngestionStatus::from_config(&config, false);
    assert_eq!(
        status.validation_state_error.as_deref(),
        Some("source validation state unavailable")
    );
    assert!(
        !status
            .validation_state_error
            .as_deref()
            .unwrap_or_default()
            .contains(directory.path().to_string_lossy().as_ref())
    );
}

#[tokio::test]
async fn status_reports_source_authorization_readiness_for_google_and_token_backed_sources() {
    let (directory, state) = test_state();
    let token_path = directory.path().join("google-token.json");
    let oauth_client_path = directory.path().join("google-oauth-client.json");
    let incomplete_oauth_client_path = directory.path().join("missing-google-oauth-client.json");
    write_private_fixture(&token_path, "{\"refresh_token\":\"token\"}");
    write_private_fixture(
        &oauth_client_path,
        "{\"installed\":{\"client_id\":\"id\",\"client_secret\":\"secret\",\"auth_uri\":\"https://example.com/auth\",\"token_uri\":\"https://example.com/token\",\"auth_provider_x509_cert_url\":\"https://example.com/x509\",\"redirect_uris\":[\"http://127.0.0.1\"]}}",
    );

    let mut config: Config = toml::from_str(&format!(
        r##"
            [ingestion]
            request_concurrency = 1

            [[sources]]
            name = "slack"
            kind = "slack"
            enabled = true
            project = "work"
            token_env = "SLACK_TOKEN"
            acl = ["work"]

            [[sources]]
            name = "gmail"
            kind = "google-drive"
            enabled = true
            project = "work"
            oauth_client = {oauth_client_path_display}
            token = {token_path_display}
            acl = ["work"]

            [[sources]]
            name = "calendar"
            kind = "google-calendar"
            enabled = true
            project = "work"
            oauth_client = {incomplete_oauth_client_path_display}
            acl = ["work"]
            "##,
        oauth_client_path_display = toml::Value::String(
            oauth_client_path
                .to_str()
                .expect("UTF-8 fixture path")
                .into()
        ),
        token_path_display =
            toml::Value::String(token_path.to_str().expect("UTF-8 fixture path").into()),
        incomplete_oauth_client_path_display = toml::Value::String(
            incomplete_oauth_client_path
                .to_str()
                .expect("UTF-8 fixture path")
                .into()
        ),
    ))
    .expect("configuration");
    config.data_dir = directory.path().to_path_buf();
    config
        .environment
        .insert("SLACK_TOKEN".into(), "present".into());
    let state = state.with_config(&config, false);

    let response = router(state)
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("status response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("status body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("status JSON");

    let configured = &value["ingestion"]["configured_sources"];
    let slack = configured
        .as_array()
        .and_then(|list| list.iter().find(|item| item["name"] == "slack"))
        .expect("slack status");
    assert_eq!(slack["authorization"]["method"], "token");
    assert_eq!(slack["authorization"]["setup_required"], false);
    assert_eq!(slack["authorization"]["authorized"], true);

    let gmail = configured
        .as_array()
        .and_then(|list| list.iter().find(|item| item["name"] == "gmail"))
        .expect("gmail status");
    assert_eq!(gmail["authorization"]["method"], "google_oauth");
    assert_eq!(gmail["authorization"]["setup_required"], false);
    assert_eq!(gmail["authorization"]["authorized"], false);

    let calendar = configured
        .as_array()
        .and_then(|list| list.iter().find(|item| item["name"] == "calendar"))
        .expect("calendar status");
    assert_eq!(calendar["authorization"]["method"], "google_oauth");
    assert_eq!(calendar["authorization"]["setup_required"], true);
    assert_eq!(calendar["authorization"]["authorized"], false);
}

#[tokio::test]
async fn status_does_not_leak_google_token_values() {
    let (directory, state) = test_state();
    let token_path = directory.path().join("google-token.json");
    let secret = "top-secret-token-value";
    write_private_fixture(
        &token_path,
        &format!("{{\"access_token\":\"{secret}\",\"client_id\":\"id\"}}"),
    );
    let mut config: Config = toml::from_str(&format!(
        r#"
            [[sources]]
            name = "gmail"
            kind = "google-drive"
            enabled = true
            project = "work"
            token = {token_path_display}
            acl = ["work"]
            "#,
        token_path_display =
            toml::Value::String(token_path.to_str().expect("UTF-8 fixture path").into()),
    ))
    .expect("configuration");
    config.data_dir = directory.path().to_path_buf();

    let response = router(state.with_config(&config, false))
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("status response");
    assert_eq!(response.status(), StatusCode::OK);

    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("status body");
    let text = String::from_utf8(body.clone().to_vec()).expect("status text");
    assert!(text.contains("gmail"));
    assert!(!text.contains("top-secret-token-value"));

    let value: serde_json::Value = serde_json::from_slice(&body).expect("status JSON");
    let configured_source = &value["ingestion"]["configured_sources"][0];
    assert_eq!(configured_source["name"], "gmail");
    assert_eq!(configured_source["authorization"]["method"], "google_oauth");
    let authorization = configured_source["authorization"]
        .as_object()
        .expect("authorization summary");
    assert_eq!(authorization.len(), 3);
}

#[tokio::test]
async fn answer_returns_a_bounded_extractive_fallback_without_a_model() {
    let (_directory, state) = test_state();
    let response = router(state)
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/answer")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"unknown topic","project":null,"source":null}"#,
                ))
                .expect("request"),
        )
        .await
        .expect("answer response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("answer body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("answer JSON");
    assert_eq!(value["mode"], "extractive");
    assert_eq!(value["retrieval_mode"], "hybrid");
    assert_eq!(value["retrieval_degraded"], false);
    assert_eq!(value["cached"], false);
    assert!(value["provenance"]["runtime"].as_str().is_some());
    assert!(value["provenance"]["index_generation"].as_str().is_some());
    assert!(value["provenance"]["answer_model"].is_null());
    assert_eq!(value["plan"]["model_generated"], false);
    assert_eq!(
        value["plan"]["queries"],
        serde_json::json!(["unknown topic"])
    );
    assert_eq!(value["evidence"], serde_json::json!([]));
}

#[tokio::test]
async fn search_surfaces_lexical_fallback_without_changing_the_json_shape() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "fallback-runbook".into(),
                title: "Fallback runbook".into(),
                content: "Use lexical retrieval while embeddings are offline.".into(),
                uri: None,
                updated_at: chrono::Utc::now(),
                project: "demo".into(),
                acl: Vec::new(),
                metadata: serde_json::json!({}),
            },
            &[(
                "Use lexical retrieval while embeddings are offline.".into(),
                vec![1.0, 0.0],
            )],
        )
        .expect("document");
    let state = AppState::new(store, Arc::new(UnavailableEmbedder));
    let response = router(state)
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"lexical retrieval","project":"demo","source":null,"limit":10}"#,
                ))
                .expect("search request"),
        )
        .await
        .expect("search response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("x-cortana-retrieval-mode")
            .and_then(|value| value.to_str().ok()),
        Some("lexical-fallback")
    );
    assert_eq!(
        response
            .headers()
            .get("x-cortana-retrieval-degraded")
            .and_then(|value| value.to_str().ok()),
        Some("true")
    );
    assert_eq!(
        response
            .headers()
            .get("x-cortana-retrieval-ranking")
            .and_then(|value| value.to_str().ok()),
        Some("cortana.retrieval.ranking.v2")
    );
    assert!(
        response
            .headers()
            .get("x-cortana-retrieval-candidates")
            .and_then(|value| value.to_str().ok())
            .is_some()
    );
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("search body");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("search JSON");
    assert!(value.is_array());
    assert_eq!(value.as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn document_routes_page_content_and_reject_invalid_cursors() {
    let (_directory, state) = test_state();
    for (index, content) in ["first body", "second body"].into_iter().enumerate() {
        state
            .store
            .upsert(
                &Document {
                    source: "notes".into(),
                    source_id: format!("note-{index}"),
                    title: format!("Note {index}"),
                    content: content.into(),
                    uri: Some(format!("https://example.test/{index}")),
                    updated_at: chrono::Utc::now()
                        - chrono::Duration::seconds(i64::try_from(index).unwrap_or_default()),
                    project: "demo".into(),
                    acl: Vec::new(),
                    metadata: if index == 0 {
                        serde_json::json!({
                            "kind": "note",
                            "references": ["note-1"],
                            "thread_id": "release-thread",
                            "author": "Ada Lovelace",
                            "entities": ["Project Atlas"],
                            "access_token": "must-not-become-a-graph-node"
                        })
                    } else {
                        serde_json::json!({
                            "kind": "note",
                            "thread_id": "release-thread"
                        })
                    },
                },
                &[(content.into(), vec![1.0; 16])],
            )
            .expect("document");
    }
    let app = router(state.clone());
    let first = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/documents?project=demo&limit=1")
                .body(Body::empty())
                .expect("list request"),
        )
        .await
        .expect("list response");
    assert_eq!(first.status(), StatusCode::OK);
    let first_body = to_bytes(first.into_body(), 1024 * 1024)
        .await
        .expect("list body");
    let first_value: serde_json::Value = serde_json::from_slice(&first_body).expect("list JSON");
    assert_eq!(first_value["documents"].as_array().map(Vec::len), Some(1));
    assert_eq!(first_value["documents"][0]["source_id"], "note-0");
    let cursor = first_value["next_cursor"].as_str().expect("next cursor");
    let id = first_value["documents"][0]["id"]
        .as_str()
        .expect("document id");

    let second = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/documents?project=demo&limit=1&cursor={cursor}"
                ))
                .body(Body::empty())
                .expect("second request"),
        )
        .await
        .expect("second response");
    assert_eq!(second.status(), StatusCode::OK);
    let detail = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!("/v1/documents/{id}"))
                .body(Body::empty())
                .expect("detail request"),
        )
        .await
        .expect("detail response");
    assert_eq!(detail.status(), StatusCode::OK);
    let detail_body = to_bytes(detail.into_body(), 1024 * 1024)
        .await
        .expect("detail body");
    let detail_value: serde_json::Value =
        serde_json::from_slice(&detail_body).expect("detail JSON");
    assert_eq!(detail_value["content"], "first body");
    assert_eq!(detail_value["metadata"]["kind"], "note");
    assert!(detail_value["metadata"].get("access_token").is_none());
    assert_eq!(detail_value["source_id"], "note-0");
    assert_eq!(detail_value["acl"], serde_json::json!([]));
    assert_eq!(
        detail_value["surrounding"][0]["source_id"],
        serde_json::json!("note-1")
    );

    let filtered = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/documents?project=demo&query=Note%201&limit=10")
                .body(Body::empty())
                .expect("filtered request"),
        )
        .await
        .expect("filtered response");
    assert_eq!(filtered.status(), StatusCode::OK);
    let filtered_body = to_bytes(filtered.into_body(), 1024 * 1024)
        .await
        .expect("filtered body");
    let filtered_value: serde_json::Value =
        serde_json::from_slice(&filtered_body).expect("filtered JSON");
    assert_eq!(
        filtered_value["documents"][0]["source_id"],
        serde_json::json!("note-1")
    );

    let blank_filter = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/documents?project=demo&query=%20%20&limit=10")
                .body(Body::empty())
                .expect("blank filter request"),
        )
        .await
        .expect("blank filter response");
    assert_eq!(blank_filter.status(), StatusCode::BAD_REQUEST);

    let padded_filter_query = format!("%20{}%20", "x".repeat(MAX_DOCUMENT_QUERY_LENGTH));
    let padded_filter = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/documents?project=demo&query={padded_filter_query}&limit=10"
                ))
                .body(Body::empty())
                .expect("padded filter request"),
        )
        .await
        .expect("padded filter response");
    assert_eq!(padded_filter.status(), StatusCode::BAD_REQUEST);

    let control_filter = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/documents?project=demo&query=%00&limit=10")
                .body(Body::empty())
                .expect("control filter request"),
        )
        .await
        .expect("control filter response");
    assert_eq!(control_filter.status(), StatusCode::BAD_REQUEST);

    let graph = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/graph?project=demo&limit=10")
                .body(Body::empty())
                .expect("graph request"),
        )
        .await
        .expect("graph response");
    assert_eq!(graph.status(), StatusCode::OK);
    let graph_body = to_bytes(graph.into_body(), 1024 * 1024)
        .await
        .expect("graph body");
    let graph_value: serde_json::Value = serde_json::from_slice(&graph_body).expect("graph JSON");
    assert_eq!(graph_value["nodes"].as_array().map(Vec::len), Some(6));
    assert_eq!(graph_value["edges"].as_array().map(Vec::len), Some(11));
    assert_eq!(
        graph_value["response_bytes"].as_u64(),
        u64::try_from(graph_body.len()).ok()
    );
    assert!(graph_body.len() <= MAX_GRAPH_RESPONSE_BYTES);
    assert_eq!(
        graph_value["derivation"]["mode"],
        serde_json::json!("request-derived")
    );
    assert_eq!(
        graph_value["derivation"]["semantic_neighbors_enabled"],
        false
    );
    assert!(
        graph_value["derivation"]["enabled_edge_kinds"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|kind| kind == "references"))
    );
    assert!(
        graph_value["derivation"]["disabled_edge_kinds"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|kind| kind == "semantically-related"))
    );
    assert!(!String::from_utf8_lossy(&graph_body).contains("must-not-become-a-graph-node"));
    assert_eq!(
        graph_value["contract_version"],
        crate::knowledge_graph::GraphContract::VERSION
    );
    let document_node = graph_value["nodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["kind"] == "document"))
        .expect("document graph node");
    assert_eq!(document_node["canonical_record_id"], id);
    assert_eq!(
        document_node["contract_version"],
        graph_value["contract_version"]
    );
    let contains = graph_value["edges"]
        .as_array()
        .and_then(|edges| edges.iter().find(|edge| edge["kind"] == "contains"))
        .expect("contains graph edge");
    assert_eq!(contains["origin"], "explicit");
    assert_eq!(contains["citation_authority"], true);
    assert!(contains["support"]["record_ids"].as_array().is_some());
    assert!(
        contains["support"]["invalidation_keys"]
            .as_array()
            .is_some()
    );
    let relationship_kinds = graph_value["edges"]
        .as_array()
        .expect("graph edges")
        .iter()
        .filter_map(|edge| edge["kind"].as_str())
        .collect::<Vec<_>>();
    assert!(relationship_kinds.contains(&"references"));
    assert!(relationship_kinds.contains(&"backlink"));
    assert!(relationship_kinds.contains(&"nearby"));
    assert!(relationship_kinds.contains(&"temporal"));
    assert!(relationship_kinds.contains(&"same-thread"));
    assert!(relationship_kinds.contains(&"authored-by"));
    assert!(relationship_kinds.contains(&"mentions"));

    let focused_graph = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/graph?focus_document_id={id}&edge_kind=references&limit=10"
                ))
                .body(Body::empty())
                .expect("focused graph request"),
        )
        .await
        .expect("focused graph response");
    assert_eq!(focused_graph.status(), StatusCode::OK);
    let focused_body = to_bytes(focused_graph.into_body(), 1024 * 1024)
        .await
        .expect("focused graph body");
    let focused_value: serde_json::Value =
        serde_json::from_slice(&focused_body).expect("focused graph JSON");
    assert_eq!(focused_value["nodes"].as_array().map(Vec::len), Some(2));
    assert_eq!(focused_value["edges"].as_array().map(Vec::len), Some(1));
    assert_eq!(focused_value["edges"][0]["kind"], "references");
    assert_eq!(focused_value["next_cursor"], serde_json::Value::Null);
    assert_eq!(focused_value["truncated"], false);

    let invalid_focus = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/graph?focus_document_id=not-a-document")
                .body(Body::empty())
                .expect("invalid graph focus request"),
        )
        .await
        .expect("invalid graph focus response");
    assert_eq!(invalid_focus.status(), StatusCode::BAD_REQUEST);

    let graph_page = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/graph?project=demo&limit=1")
                .body(Body::empty())
                .expect("paged graph request"),
        )
        .await
        .expect("paged graph response");
    assert_eq!(graph_page.status(), StatusCode::OK);
    let graph_page_body = to_bytes(graph_page.into_body(), 1024 * 1024)
        .await
        .expect("paged graph body");
    let graph_page_value: serde_json::Value =
        serde_json::from_slice(&graph_page_body).expect("paged graph JSON");
    let graph_cursor = graph_page_value["next_cursor"]
        .as_str()
        .expect("graph cursor")
        .to_string();
    let next_graph_page = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/graph?project=demo&limit=1&cursor={graph_cursor}"
                ))
                .body(Body::empty())
                .expect("next graph page request"),
        )
        .await
        .expect("next graph page response");
    assert_eq!(next_graph_page.status(), StatusCode::OK);
    let next_graph_page_body = to_bytes(next_graph_page.into_body(), 1024 * 1024)
        .await
        .expect("next graph page body");
    let next_graph_page_value: serde_json::Value =
        serde_json::from_slice(&next_graph_page_body).expect("next graph page JSON");
    let source_edge = |page: &serde_json::Value| {
        page["edges"]
            .as_array()
            .and_then(|edges| {
                edges.iter().find(|edge| {
                    edge["kind"] == "contains"
                        && edge["source"] == "workspace:demo"
                        && edge["origin"] == "explicit"
                })
            })
            .cloned()
            .expect("workspace-to-source edge")
    };
    let first_source_edge = source_edge(&graph_page_value);
    let next_source_edge = source_edge(&next_graph_page_value);
    assert_eq!(first_source_edge["source"], next_source_edge["source"]);
    assert_eq!(first_source_edge["target"], next_source_edge["target"]);
    assert_eq!(first_source_edge["kind"], next_source_edge["kind"]);
    assert_eq!(first_source_edge["origin"], next_source_edge["origin"]);
    let first_support = first_source_edge["support"]["record_ids"]
        .as_array()
        .expect("first page support records");
    let next_support = next_source_edge["support"]["record_ids"]
        .as_array()
        .expect("next page support records");
    assert_eq!(first_support.len(), 1);
    assert_eq!(next_support.len(), 1);
    assert_ne!(first_support, next_support);
    assert_ne!(
        first_source_edge["support"]["invalidation_keys"],
        next_source_edge["support"]["invalidation_keys"]
    );
    state
        .store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "note-2".into(),
                title: "Note 2".into(),
                content: "third body".into(),
                uri: None,
                updated_at: chrono::Utc::now(),
                project: "demo".into(),
                acl: Vec::new(),
                metadata: serde_json::json!({"kind": "note"}),
            },
            &[("third body".into(), vec![1.0; 16])],
        )
        .expect("mutate graph corpus");
    let stale_graph_page = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/graph?project=demo&limit=1&cursor={graph_cursor}"
                ))
                .body(Body::empty())
                .expect("stale graph request"),
        )
        .await
        .expect("stale graph response");
    assert_eq!(stale_graph_page.status(), StatusCode::CONFLICT);

    let invalid = app
        .oneshot(
            request_builder()
                .uri("/v1/documents?cursor=not-valid-base64")
                .body(Body::empty())
                .expect("invalid request"),
        )
        .await
        .expect("invalid response");
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn graph_routes_page_filtered_overview_and_reject_scope_mismatch() {
    let (_directory, state) = test_state();
    let now = chrono::Utc::now();
    for (index, (source_id, title)) in [
        ("graph-contract-first", "Graph contract first"),
        ("graph-contract-second", "Graph contract second"),
        ("graph-contract-excluded", "Unrelated record"),
    ]
    .into_iter()
    .enumerate()
    {
        state
            .store
            .upsert(
                &Document {
                    source: "notes".into(),
                    source_id: source_id.into(),
                    title: title.into(),
                    content: "filtered graph contract fixture".into(),
                    uri: None,
                    updated_at: now
                        - chrono::Duration::seconds(i64::try_from(index).unwrap_or_default()),
                    project: "demo".into(),
                    acl: Vec::new(),
                    metadata: serde_json::json!({}),
                },
                &[("filtered graph contract fixture".into(), vec![1.0; 16])],
            )
            .expect("fixture document");
    }

    let app = router(state.clone());
    let first = app
        .clone()
        .oneshot(
            request_builder()
                .uri(
                    "/v1/graph?project=demo&source=notes&query=Graph%20contract&edge_kind=contains&origin=explicit&limit=1",
                )
                .body(Body::empty())
                .expect("filtered graph request"),
        )
        .await
        .expect("filtered graph response");
    assert_eq!(first.status(), StatusCode::OK);
    let first_body = to_bytes(first.into_body(), 1024 * 1024)
        .await
        .expect("filtered graph body");
    let first_value: serde_json::Value =
        serde_json::from_slice(&first_body).expect("filtered graph JSON");
    let first_document = first_value["nodes"]
        .as_array()
        .expect("first page nodes")
        .iter()
        .find(|node| node["kind"] == "document")
        .expect("first page document");
    assert_eq!(first_document["label"], "Graph contract first");
    assert_eq!(
        first_value["edges"].as_array().map(Vec::len),
        Some(2),
        "contains/explicit selects workspace-source and source-document edges"
    );
    assert!(
        first_value["edges"]
            .as_array()
            .expect("first page edges")
            .iter()
            .all(|edge| edge["kind"] == "contains" && edge["origin"] == "explicit")
    );
    let document_id = first_document["document_id"]
        .as_str()
        .expect("first page document id")
        .to_string();
    let cursor = first_value["next_cursor"]
        .as_str()
        .expect("filtered graph next cursor")
        .to_string();

    let mismatched_scope = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/graph?project=demo&source=notes&query=Graph%20contract&edge_kind=contains&origin=inferred&limit=1&cursor={cursor}"
                ))
                .body(Body::empty())
                .expect("mismatched graph scope request"),
        )
        .await
        .expect("mismatched graph scope response");
    assert_eq!(mismatched_scope.status(), StatusCode::CONFLICT);

    let second = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/graph?project=demo&source=notes&query=Graph%20contract&edge_kind=contains&origin=explicit&limit=1&cursor={cursor}"
                ))
                .body(Body::empty())
                .expect("second filtered graph request"),
        )
        .await
        .expect("second filtered graph response");
    assert_eq!(second.status(), StatusCode::OK);
    let second_body = to_bytes(second.into_body(), 1024 * 1024)
        .await
        .expect("second filtered graph body");
    let second_value: serde_json::Value =
        serde_json::from_slice(&second_body).expect("second filtered graph JSON");
    let second_document = second_value["nodes"]
        .as_array()
        .expect("second page nodes")
        .iter()
        .find(|node| node["kind"] == "document")
        .expect("second page document");
    assert_eq!(second_document["label"], "Graph contract second");
    assert_eq!(second_value["next_cursor"], serde_json::Value::Null);
    assert!(
        second_value["edges"]
            .as_array()
            .expect("second page edges")
            .iter()
            .all(|edge| edge["kind"] == "contains" && edge["origin"] == "explicit")
    );

    let mut changed_derivation = Config::default();
    changed_derivation.knowledge_graph.enabled_edge_kinds = vec![EdgeKind::Contains];
    let changed_config_app = router(state.with_config(&changed_derivation, false));
    let stale_derivation_cursor = changed_config_app
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/graph?project=demo&source=notes&query=Graph%20contract&edge_kind=contains&origin=explicit&limit=1&cursor={cursor}"
                ))
                .body(Body::empty())
                .expect("changed derivation cursor request"),
        )
        .await
        .expect("changed derivation cursor response");
    assert_eq!(stale_derivation_cursor.status(), StatusCode::CONFLICT);

    let focused_query = app
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/graph?focus_document_id={document_id}&query=Graph%20contract"
                ))
                .body(Body::empty())
                .expect("focused query request"),
        )
        .await
        .expect("focused query response");
    assert_eq!(focused_query.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn document_cursor_decode_rejects_invalid_payloads() {
    assert!(decode_document_cursor("not-valid-base64").is_err());

    let malformed_json = URL_SAFE_NO_PAD.encode("not-json");
    assert!(decode_document_cursor(&malformed_json).is_err());

    let oversized = URL_SAFE_NO_PAD.encode(vec![b'X'; 513]);
    assert!(decode_document_cursor(&oversized).is_err());

    let now = chrono::Utc::now().to_rfc3339();
    let non_hex_id = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&EncodedDocumentCursor {
            updated_at: now.clone(),
            id: "not-a-hex-id".into(),
        })
        .expect("encode invalid id cursor"),
    );
    let non_hex = decode_document_cursor(&non_hex_id).expect_err("invalid ids should fail");
    assert_eq!(non_hex.status, StatusCode::BAD_REQUEST);
    assert_eq!(non_hex.message, "invalid document cursor");

    let invalid_updated_at = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&EncodedDocumentCursor {
            updated_at: "2026-13-01T00:00:00Z".into(),
            id: "deadbeef".into(),
        })
        .expect("encode invalid updated_at cursor"),
    );
    let invalid_time =
        decode_document_cursor(&invalid_updated_at).expect_err("invalid timestamps should fail");
    assert_eq!(invalid_time.status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid_time.message, "invalid document cursor");

    let valid = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&EncodedDocumentCursor {
            updated_at: now.clone(),
            id: "feedface".into(),
        })
        .expect("encode valid cursor"),
    );
    let decoded = decode_document_cursor(&valid).expect("decode valid cursor");
    assert_eq!(decoded.id, "feedface");
    assert_eq!(decoded.updated_at, now);
    assert_eq!(bounded_graph_label(&"x".repeat(1024)).len(), 512);
    let unicode = bounded_graph_label(&"é".repeat(512));
    assert_eq!(unicode.len(), 512);
    assert_eq!(unicode.chars().count(), 256);
}

#[tokio::test]
async fn scoped_tokens_filter_evidence_and_admin_only_audit_omits_queries() {
    let (_directory, state) = test_state();
    state
        .store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "personal".into(),
                title: "Personal secret".into(),
                content: "classified launch phrase".into(),
                uri: None,
                updated_at: chrono::Utc::now(),
                project: "demo".into(),
                acl: vec!["personal".into()],
                metadata: serde_json::json!({}),
            },
            &[("classified launch phrase".into(), vec![1.0; 16])],
        )
        .expect("private document");
    state
        .store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "work".into(),
                title: "Work note".into(),
                content: "shared launch phrase".into(),
                uri: None,
                updated_at: chrono::Utc::now(),
                project: "demo".into(),
                acl: vec!["work".into()],
                metadata: serde_json::json!({}),
            },
            &[("shared launch phrase".into(), vec![1.0; 16])],
        )
        .expect("work document");
    let mut config = Config::default();
    config.auth.tokens = vec![
        AuthTokenConfig {
            principal: "work-agent".into(),
            token_env: "WORK_TOKEN".into(),
            scopes: vec!["query".into(), "status".into()],
            acl: vec!["work".into()],
        },
        AuthTokenConfig {
            principal: "auditor".into(),
            token_env: "ADMIN_TOKEN".into(),
            scopes: vec!["admin".into()],
            acl: Vec::new(),
        },
        AuthTokenConfig {
            principal: "personal-agent".into(),
            token_env: "PERSONAL_TOKEN".into(),
            scopes: vec!["query".into(), "status".into()],
            acl: vec!["personal".into()],
        },
    ];
    config
        .environment
        .insert("WORK_TOKEN".into(), "work-secret".into());
    config
        .environment
        .insert("ADMIN_TOKEN".into(), "admin-secret".into());
    config
        .environment
        .insert("PERSONAL_TOKEN".into(), "personal-secret".into());
    let policy = AuthPolicy::from_config(&config).expect("auth policy");
    let app = router(state.with_config(&config, false).with_auth_policy(policy));
    let graph = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/graph?project=demo&limit=10")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("graph request"),
        )
        .await
        .expect("graph response");
    assert_eq!(graph.status(), StatusCode::OK);
    let graph_body = to_bytes(graph.into_body(), 1024 * 1024)
        .await
        .expect("graph body");
    let graph_value: serde_json::Value = serde_json::from_slice(&graph_body).expect("graph JSON");
    let document_nodes = graph_value["nodes"]
        .as_array()
        .expect("graph nodes")
        .iter()
        .filter(|node| node["kind"] == "document")
        .collect::<Vec<_>>();
    assert_eq!(document_nodes.len(), 1);
    assert_eq!(document_nodes[0]["label"], "Work note");

    let search = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"launch phrase","project":"demo","limit":10}"#,
                ))
                .expect("search request"),
        )
        .await
        .expect("search response");
    assert_eq!(search.status(), StatusCode::OK);
    let search_body = to_bytes(search.into_body(), 1024 * 1024)
        .await
        .expect("search body");
    let rows: Vec<Evidence> = serde_json::from_slice(&search_body).expect("search JSON");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].source_id, "work");

    let status = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("status request"),
        )
        .await
        .expect("status response");
    assert_eq!(status.status(), StatusCode::OK);
    let status_body = to_bytes(status.into_body(), 1024 * 1024)
        .await
        .expect("status body");
    let status_value: serde_json::Value =
        serde_json::from_slice(&status_body).expect("status JSON");
    assert_eq!(status_value["documents"], 1);
    assert_eq!(status_value["chunks"], 1);
    assert_eq!(status_value["sources"].as_array().map(Vec::len), Some(1));
    assert_eq!(status_value["searches_total"], 1);
    assert_eq!(status_value["contexts_total"], 0);
    assert_eq!(status_value["answers_total"], 0);
    assert_eq!(status_value["errors_total"], 0);

    let personal_search = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::AUTHORIZATION, "Bearer personal-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"launch phrase","project":"demo","limit":10}"#,
                ))
                .expect("personal search request"),
        )
        .await
        .expect("personal search response");
    assert_eq!(personal_search.status(), StatusCode::OK);

    let work_status_after_personal_request = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/status")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("scoped status request"),
        )
        .await
        .expect("scoped status response");
    let work_status_body = to_bytes(work_status_after_personal_request.into_body(), 1024 * 1024)
        .await
        .expect("scoped status body");
    let work_status_value: serde_json::Value =
        serde_json::from_slice(&work_status_body).expect("scoped status JSON");
    assert_eq!(work_status_value["searches_total"], 1);

    let forbidden = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/audit")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("forbidden request"),
        )
        .await
        .expect("forbidden response");
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let audit = app
        .oneshot(
            request_builder()
                .uri("/v1/audit?limit=10")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("audit request"),
        )
        .await
        .expect("audit response");
    assert_eq!(audit.status(), StatusCode::OK);
    let audit_body = to_bytes(audit.into_body(), 1024 * 1024)
        .await
        .expect("audit body");
    let value: serde_json::Value = serde_json::from_slice(&audit_body).expect("audit JSON");
    let search_events = value
        .as_array()
        .expect("audit events")
        .iter()
        .filter(|event| event["action"] == "search")
        .collect::<Vec<_>>();
    assert!(
        search_events
            .iter()
            .any(|event| event["principal"] == "work-agent")
    );
    assert!(
        search_events
            .iter()
            .any(|event| event["principal"] == "personal-agent")
    );
    assert!(
        search_events
            .iter()
            .all(|event| event.get("query").is_none())
    );
}

#[tokio::test]
async fn admin_with_acl_scoped_labels_can_read_documents_outside_acl_and_retrieval_scopes() {
    let (_directory, state) = test_state();
    state
        .store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "personal-note".into(),
                title: "Personal note".into(),
                content: "personal launch phrase".into(),
                uri: None,
                updated_at: chrono::Utc::now(),
                project: "demo".into(),
                acl: vec!["personal".into()],
                metadata: serde_json::json!({}),
            },
            &[("personal launch phrase".into(), vec![1.0; 16])],
        )
        .expect("personal document");
    state
        .store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "work-note".into(),
                title: "Work note".into(),
                content: "work launch phrase".into(),
                uri: None,
                updated_at: chrono::Utc::now(),
                project: "demo".into(),
                acl: vec!["work".into()],
                metadata: serde_json::json!({}),
            },
            &[("work launch phrase".into(), vec![1.0; 16])],
        )
        .expect("work document");
    state
        .store
        .remember(&MemoryInput {
            kind: "semantic".into(),
            project: "demo".into(),
            title: "Launch memory".into(),
            content: "The shared launch phrase is approved for work.".into(),
            source: "agent".into(),
            source_id: String::new(),
            dedupe_key: Some("api:admin-launch-memory".into()),
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test": true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("memory");

    let mut config = Config::default();
    config
        .environment
        .insert("WORK_TOKEN".into(), "work-secret".into());
    config
        .environment
        .insert("ADMIN_TOKEN".into(), "admin-secret".into());
    config.auth.tokens = vec![
        AuthTokenConfig {
            principal: "work-agent".into(),
            token_env: "WORK_TOKEN".into(),
            scopes: vec![QUERY_SCOPE.into(), STATUS_SCOPE.into()],
            acl: vec!["work".into()],
        },
        AuthTokenConfig {
            principal: "admin-agent".into(),
            token_env: "ADMIN_TOKEN".into(),
            scopes: vec![QUERY_SCOPE.into(), ADMIN_SCOPE.into(), MEMORY_SCOPE.into()],
            acl: vec!["work".into()],
        },
    ];
    let policy = AuthPolicy::from_config(&config).expect("auth policy");
    let app = router(state.with_config(&config, false).with_auth_policy(policy));

    let work_search = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"launch phrase","project":"demo","limit":10}"#,
                ))
                .expect("work search request"),
        )
        .await
        .expect("work search response");
    assert_eq!(work_search.status(), StatusCode::OK);
    let work_rows: Vec<Evidence> = serde_json::from_slice(
        &to_bytes(work_search.into_body(), 1024 * 1024)
            .await
            .expect("work search body"),
    )
    .expect("work evidence");
    assert_eq!(work_rows.len(), 1);
    assert_eq!(work_rows[0].source_id, "work-note");

    let cited_chunk = &work_rows[0].chunk_id;
    let (document_id, _) = cited_chunk.split_once(':').expect("stored chunk id");
    let chunk_page = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!(
                    "/v1/documents/{document_id}/chunks?focus={cited_chunk}"
                ))
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("chunk request"),
        )
        .await
        .expect("chunk response");
    assert_eq!(chunk_page.status(), StatusCode::OK);
    let body = to_bytes(chunk_page.into_body(), 64 * 1024)
        .await
        .expect("chunk page body");
    let page: serde_json::Value = serde_json::from_slice(&body).expect("chunk page JSON");
    assert_eq!(page["chunks"][0]["id"], cited_chunk.as_str());
    assert_eq!(page["chunks"][0]["content"], "work launch phrase");
    assert_eq!(page["chunks"][0]["embedded"], true);
    assert!(page["index_generation"].as_str().is_some());

    let admin_search = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"launch phrase","project":"demo","limit":10}"#,
                ))
                .expect("admin search request"),
        )
        .await
        .expect("admin search response");
    assert_eq!(admin_search.status(), StatusCode::OK);
    let admin_rows: Vec<Evidence> = serde_json::from_slice(
        &to_bytes(admin_search.into_body(), 1024 * 1024)
            .await
            .expect("admin search body"),
    )
    .expect("admin evidence");
    assert_eq!(admin_rows.len(), 2);
    let admin_source_ids = admin_rows
        .iter()
        .map(|row| row.source_id.as_str())
        .collect::<BTreeSet<_>>();
    assert!(admin_source_ids.contains("personal-note"));
    assert!(admin_source_ids.contains("work-note"));

    let work_graph = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/graph?project=demo&limit=20")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("work graph request"),
        )
        .await
        .expect("work graph response");
    let work_graph_value = serde_json::from_slice::<serde_json::Value>(
        &to_bytes(work_graph.into_body(), 1024 * 1024)
            .await
            .expect("work graph body"),
    )
    .expect("work graph JSON");
    let work_graph_nodes = work_graph_value["nodes"]
        .as_array()
        .expect("work graph nodes")
        .iter()
        .filter(|node| node["kind"] == "document")
        .collect::<Vec<_>>();
    assert_eq!(work_graph_nodes.len(), 1);

    let admin_graph = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/graph?project=demo&limit=20")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("admin graph request"),
        )
        .await
        .expect("admin graph response");
    assert_eq!(admin_graph.status(), StatusCode::OK);
    let admin_graph_value = serde_json::from_slice::<serde_json::Value>(
        &to_bytes(admin_graph.into_body(), 1024 * 1024)
            .await
            .expect("admin graph body"),
    )
    .expect("admin graph JSON");
    let admin_graph_nodes = admin_graph_value["nodes"]
        .as_array()
        .expect("admin graph nodes")
        .iter()
        .filter(|node| node["kind"] == "document")
        .collect::<Vec<_>>();
    assert_eq!(admin_graph_nodes.len(), 2);

    let work_context = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/context")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"launch phrase","project":"demo","limit":10}"#,
                ))
                .expect("work context request"),
        )
        .await
        .expect("work context response");
    assert_eq!(work_context.status(), StatusCode::OK);
    let work_context_value = serde_json::from_slice::<serde_json::Value>(
        &to_bytes(work_context.into_body(), 1024 * 1024)
            .await
            .expect("work context body"),
    )
    .expect("work context JSON");
    assert_eq!(
        work_context_value["evidence"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        work_context_value["contract_version"],
        crate::contracts::CONTEXT_CONTRACT_VERSION
    );
    assert!(
        work_context_value["context_bundle_id"]
            .as_str()
            .is_some_and(|value| value.starts_with("ctx_"))
    );
    assert_eq!(
        work_context_value["retrieval_contract_version"],
        crate::contracts::RETRIEVAL_CONTRACT_VERSION
    );
    assert_eq!(
        work_context_value["canonical_digest"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    assert_eq!(
        work_context_value["privacy_scope_digest"]
            .as_str()
            .map(str::len),
        Some(64)
    );

    let admin_context = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/context")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"query":"launch phrase","project":"demo","limit":10}"#,
                ))
                .expect("admin context request"),
        )
        .await
        .expect("admin context response");
    assert_eq!(admin_context.status(), StatusCode::OK);
    let admin_context_value = serde_json::from_slice::<serde_json::Value>(
        &to_bytes(admin_context.into_body(), 1024 * 1024)
            .await
            .expect("admin context body"),
    )
    .expect("admin context JSON");
    assert_eq!(
        admin_context_value["evidence"].as_array().map(Vec::len),
        Some(2)
    );

    let work_answer = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/answer")
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"query":"launch phrase","project":"demo"}"#))
                .expect("work answer request"),
        )
        .await
        .expect("work answer response");
    assert_eq!(work_answer.status(), StatusCode::OK);
    let work_answer_value = serde_json::from_slice::<serde_json::Value>(
        &to_bytes(work_answer.into_body(), 1024 * 1024)
            .await
            .expect("work answer body"),
    )
    .expect("work answer JSON");
    assert_eq!(
        work_answer_value["evidence"].as_array().map(Vec::len),
        Some(1)
    );
    assert!(work_answer_value.get("memories").is_none());

    let admin_answer = app
        .clone()
        .oneshot(
            request_builder()
                .method("POST")
                .uri("/v1/answer")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"query":"launch phrase","project":"demo"}"#))
                .expect("admin answer request"),
        )
        .await
        .expect("admin answer response");
    assert_eq!(admin_answer.status(), StatusCode::OK);
    let admin_answer_value = serde_json::from_slice::<serde_json::Value>(
        &to_bytes(admin_answer.into_body(), 1024 * 1024)
            .await
            .expect("admin answer body"),
    )
    .expect("admin answer JSON");
    assert_eq!(
        admin_answer_value["evidence"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        admin_answer_value["memories"].as_array().map(Vec::len),
        Some(1)
    );

    let admin_list = app
        .clone()
        .oneshot(
            request_builder()
                .uri("/v1/documents?project=demo&source=notes&limit=10")
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("admin documents request"),
        )
        .await
        .expect("admin documents response");
    assert_eq!(admin_list.status(), StatusCode::OK);
    let admin_documents = serde_json::from_slice::<serde_json::Value>(
        &to_bytes(admin_list.into_body(), 1024 * 1024)
            .await
            .expect("admin documents body"),
    )
    .expect("admin documents JSON");
    let personal_document = admin_documents["documents"]
        .as_array()
        .expect("admin documents list")
        .iter()
        .find(|document| document["source_id"] == "personal-note")
        .expect("personal document from admin list");
    let personal_id = personal_document["id"]
        .as_str()
        .expect("personal document id");

    let work_personal_read = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!("/v1/documents/{personal_id}"))
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("work personal read request"),
        )
        .await
        .expect("work personal read response");
    assert_eq!(work_personal_read.status(), StatusCode::NOT_FOUND);
    let denied_chunks = app
        .clone()
        .oneshot(
            request_builder()
                .uri(format!("/v1/documents/{personal_id}/chunks"))
                .header(header::AUTHORIZATION, "Bearer work-secret")
                .body(Body::empty())
                .expect("private chunks request"),
        )
        .await
        .expect("private chunks response");
    assert_eq!(denied_chunks.status(), StatusCode::NOT_FOUND);

    let admin_personal_read = app
        .oneshot(
            request_builder()
                .uri(format!("/v1/documents/{personal_id}"))
                .header(header::AUTHORIZATION, "Bearer admin-secret")
                .body(Body::empty())
                .expect("admin personal read request"),
        )
        .await
        .expect("admin personal read response");
    assert_eq!(admin_personal_read.status(), StatusCode::OK);
}

fn memory_input(project: &str, source_id: &str, content: &str) -> MemoryInput {
    MemoryInput {
        kind: "semantic".into(),
        project: project.into(),
        title: format!("{project} memory"),
        content: content.into(),
        source: "agent".into(),
        source_id: source_id.into(),
        dedupe_key: None,
        confidence: 0.9,
        importance: 0.8,
        acl: vec![project.into()],
        provenance: serde_json::json!({"test": true}),
        supersedes_id: None,
        valid_until: None,
    }
}

fn memory_agent_app(state: AppState) -> Router {
    let mut config = Config::default();
    config
        .environment
        .insert("MEMORY_TOKEN".into(), "memory-".to_string() + "secret");
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "memory-agent".into(),
        token_env: "MEMORY_TOKEN".into(),
        scopes: vec![MEMORY_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    router(state.with_auth_policy(AuthPolicy::from_config(&config).expect("auth policy")))
}

async fn memory_agent_call(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = request_builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, "Bearer memory-secret");
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body");
    (status, headers, bytes.to_vec())
}

#[tokio::test]
async fn forget_answers_unknown_and_foreign_memories_identically() {
    let (_directory, state) = test_state();
    let personal = state
        .store
        .remember(&memory_input(
            "personal",
            "personal-forget",
            "Private phrase",
        ))
        .expect("personal memory");
    let work = state
        .store
        .remember(&memory_input("work", "work-forget", "Work phrase"))
        .expect("work memory");
    let app = memory_agent_app(state.clone());

    let (foreign_status, _, foreign_body) = memory_agent_call(
        &app,
        "POST",
        "/v1/memory/forget",
        Some(serde_json::json!({"id": personal.id})),
    )
    .await;
    let (unknown_status, _, unknown_body) = memory_agent_call(
        &app,
        "POST",
        "/v1/memory/forget",
        Some(serde_json::json!({"id": "no-such-memory"})),
    )
    .await;
    assert_eq!(foreign_status, StatusCode::NOT_FOUND);
    assert_eq!(unknown_status, StatusCode::NOT_FOUND);
    let message = |body: &[u8]| {
        serde_json::from_slice::<serde_json::Value>(body).expect("JSON")["message"].clone()
    };
    assert_eq!(message(&foreign_body), message(&unknown_body));
    assert!(
        state
            .store
            .memory(&personal.id)
            .expect("read")
            .is_some_and(|memory| !memory.content.is_empty()),
        "a foreign memory must not be forgotten"
    );

    let (status, _, body) = memory_agent_call(
        &app,
        "POST",
        "/v1/memory/forget",
        Some(serde_json::json!({"id": work.id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let value: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
    assert_eq!(value["forgotten"], true);
}

#[tokio::test]
async fn forget_is_idempotent_only_for_memories_the_caller_could_see() {
    let (_directory, state) = test_state();
    let work = state
        .store
        .remember(&memory_input("work", "work-repeat", "Work phrase"))
        .expect("work memory");
    let personal = state
        .store
        .remember(&memory_input(
            "personal",
            "personal-repeat",
            "Private phrase",
        ))
        .expect("personal memory");
    // The owner retracted the foreign memory; the work agent never could see it.
    assert!(
        state
            .store
            .forget_memory(&personal.id)
            .expect("owner forget")
    );
    let app = memory_agent_app(state.clone());
    let forget = |id: String| {
        let app = app.clone();
        async move {
            let (status, _, body) = memory_agent_call(
                &app,
                "POST",
                "/v1/memory/forget",
                Some(serde_json::json!({ "id": id })),
            )
            .await;
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).expect("JSON"),
            )
        }
    };

    let (first_status, first) = forget(work.id.clone()).await;
    assert_eq!(first_status, StatusCode::OK);
    assert_eq!(first["forgotten"], true);
    assert!(
        first.get("already_forgotten").is_none(),
        "a first forget keeps the original response shape: {first}"
    );

    let (repeat_status, repeat) = forget(work.id.clone()).await;
    assert_eq!(repeat_status, StatusCode::OK, "{repeat}");
    assert_eq!(repeat["forgotten"], true);
    assert_eq!(repeat["already_forgotten"], true);
    assert_eq!(repeat["id"], work.id);

    // A retraction outside the caller's ACL still reads as unknown.
    let (foreign_status, foreign) = forget(personal.id.clone()).await;
    let (unknown_status, unknown) = forget("no-such-memory".into()).await;
    assert_eq!(foreign_status, StatusCode::NOT_FOUND);
    assert_eq!(unknown_status, StatusCode::NOT_FOUND);
    assert_eq!(foreign["message"], unknown["message"]);

    state.store.flush_audit().expect("flush audit");
    let outcomes = state
        .store
        .audit_events(10)
        .expect("audit")
        .into_iter()
        .filter(|event| event.action == "memory.forget")
        .map(|event| event.outcome)
        .collect::<Vec<_>>();
    assert!(
        outcomes.contains(&"already_forgotten".to_string()),
        "{outcomes:?}"
    );
}

fn error_body(body: &[u8]) -> serde_json::Value {
    serde_json::from_slice(body).expect("JSON error envelope")
}

#[tokio::test]
async fn unusable_memory_filters_are_the_callers_error_not_a_server_failure() {
    let (_directory, state) = test_state();
    let app = memory_agent_app(state);
    for body in [
        serde_json::json!({"query": "???"}),
        serde_json::json!({"query": "launch", "kind": "unknown-kind"}),
    ] {
        let (status, _, response) =
            memory_agent_call(&app, "POST", "/v1/memory/recall", Some(body.clone())).await;
        let error = error_body(&response);
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {error}");
        assert_eq!(error["retryable"], false);
    }
    let (status, _, response) =
        memory_agent_call(&app, "GET", "/v1/memory/export?kind=unknown-kind", None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        error_body(&response)["message"]
            .as_str()
            .is_some_and(|message| message.contains("unknown-kind"))
    );
}

#[tokio::test]
async fn owner_global_memory_is_forbidden_to_a_scoped_principal_on_every_route() {
    let (_directory, state) = test_state();
    let app = memory_agent_app(state.clone());
    let candidate = serde_json::json!({
        "observation_kind": "evidence-backed",
        "content_type": "semantic",
        "retention_tier": "durable",
        "scope": "owner-global",
        "project": "work",
        "title": "Synthetic",
        "content": "Synthetic content",
        "source": "test",
        "source_id": "one",
        "confidence": 0.8,
        "importance": 0.5,
        "sensitivity": "normal",
        "provenance": {},
        "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
    });
    let memory = serde_json::json!({
        "kind": "semantic",
        "scope": "owner-global",
        "project": "work",
        "title": "Synthetic",
        "content": "Synthetic content",
    });
    for (method, uri, body) in [
        ("POST", "/v1/memory", Some(memory)),
        (
            "POST",
            "/v1/memory/recall",
            Some(serde_json::json!({"query": "launch", "scope": "owner-global"})),
        ),
        ("GET", "/v1/memory/export?scope=owner-global", None),
        ("POST", "/v1/memory/candidates", Some(candidate)),
        ("GET", "/v1/memory/candidates?scope=owner-global", None),
        (
            "GET",
            "/v1/memory/candidates/export?scope=owner-global",
            None,
        ),
    ] {
        let (status, _, response) = memory_agent_call(&app, method, uri, body).await;
        let error = error_body(&response);
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {error}");
        assert_eq!(error["code"], "forbidden");
    }
    state.store.flush_audit().expect("flush audit");
    for event in state.store.audit_events(20).expect("audit") {
        assert_eq!(event.outcome, "forbidden", "{}", event.action);
    }
}

#[tokio::test]
async fn actions_on_an_unknown_candidate_answer_not_found() {
    let (_directory, state) = test_state();
    let app = memory_agent_app(state);
    let policy =
        serde_json::to_value(crate::consolidation::ConsolidationPolicy::default()).expect("policy");
    for (action, body) in [
        ("classify", None),
        ("retry", None),
        ("consolidate", Some(serde_json::json!({"policy": policy}))),
        ("cancel", None),
        ("working", None),
    ] {
        let uri = format!("/v1/memory/candidates/no-such-candidate/{action}");
        let (status, _, response) = memory_agent_call(&app, "POST", &uri, body).await;
        let error = error_body(&response);
        assert_eq!(status, StatusCode::NOT_FOUND, "{action}: {error}");
        assert_eq!(error["code"], "not_found");
    }
}

#[tokio::test]
async fn a_missing_scope_is_named_in_the_refusal() {
    let (_directory, state) = test_state();
    let app = memory_agent_app(state.clone());
    for (uri, message) in [
        ("/v1/documents", "query scope required"),
        ("/v1/status", "status scope required"),
        ("/v1/audit", "admin scope required"),
    ] {
        let (status, _, response) = memory_agent_call(&app, "GET", uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(error_body(&response)["message"], message, "{uri}");
    }
}

#[tokio::test]
async fn reflection_reads_evidence_only_with_the_query_scope() {
    let (_directory, state) = test_state();
    let content = "Launch risk evidence".to_string();
    state
        .store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "risk".into(),
                title: "Risk".into(),
                content: content.clone(),
                uri: None,
                updated_at: chrono::Utc::now(),
                project: "work".into(),
                acl: vec!["work".into()],
                metadata: serde_json::json!({}),
            },
            &[(content, vec![1.0; 16])],
        )
        .expect("document");
    let app = memory_agent_app(state);
    let (status, _, response) = memory_agent_call(
        &app,
        "POST",
        "/v1/memory/reflect",
        Some(serde_json::json!({
            "objective": "Launch risk",
            "project": "work",
            "include_evidence": true,
        })),
    )
    .await;
    let error = error_body(&response);
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    assert_eq!(error["message"], "query scope required to include evidence");
}

#[tokio::test]
async fn one_document_the_graph_cannot_name_does_not_hide_the_others() {
    let (_directory, state) = test_state();
    for (index, project) in ["work", "", "tab\tproject"].into_iter().enumerate() {
        let content = format!("Synthetic document {index}");
        state
            .store
            .upsert(
                &Document {
                    source: "notes".into(),
                    source_id: format!("note-{index}"),
                    title: format!("Note {index}"),
                    content: content.clone(),
                    uri: None,
                    updated_at: chrono::DateTime::UNIX_EPOCH
                        + chrono::Duration::seconds(index as i64),
                    project: project.into(),
                    acl: Vec::new(),
                    metadata: serde_json::json!({"entities": ["Synthetic entity", "\"".repeat(256)]}),
                },
                &[(content, vec![1.0; 16])],
            )
            .expect("document");
    }
    let app = router(state);
    let graph = |uri: String| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    request_builder()
                        .uri(uri)
                        .body(Body::empty())
                        .expect("graph request"),
                )
                .await
                .expect("graph response");
            let status = response.status();
            let body = to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("graph body");
            let value = error_body(&body);
            assert_eq!(status, StatusCode::OK, "{value}");
            value
        }
    };
    let labels = |value: &serde_json::Value| {
        value["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .filter(|node| node["kind"] == "document")
            .map(|node| node["label"].as_str().expect("label").to_string())
            .collect::<Vec<_>>()
    };
    let whole = graph("/v1/graph".into()).await;
    assert_eq!(labels(&whole), ["Note 0"]);
    assert_eq!(
        whole["derivation"]["failures"],
        serde_json::json!(["2 documents have a workspace or source name the graph cannot show"])
    );

    // Paging still walks past a page that holds only such a document.
    let first = graph("/v1/graph?limit=1".into()).await;
    assert!(labels(&first).is_empty());
    let cursor = first["next_cursor"].as_str().expect("next page");
    let second = graph(format!("/v1/graph?limit=1&cursor={cursor}")).await;
    let cursor = second["next_cursor"].as_str().expect("last page");
    let last = graph(format!("/v1/graph?limit=1&cursor={cursor}")).await;
    assert_eq!(labels(&last), ["Note 0"]);
    assert_eq!(last["derivation"]["failures"], serde_json::json!([]));
}

#[tokio::test]
async fn mcp_status_says_when_memory_counts_are_missing() {
    let (directory, state) = test_state();
    state
        .store
        .remember(&memory_input("work", "work-status", "Synthetic phrase"))
        .expect("memory");
    let mut config = Config::default();
    config
        .environment
        .insert("OWNER_TOKEN".into(), "owner-secret".into());
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "owner".into(),
        token_env: "OWNER_TOKEN".into(),
        scopes: vec![ADMIN_SCOPE.into(), STATUS_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let app =
        router(state.with_auth_policy(AuthPolicy::from_config(&config).expect("auth policy")));
    let brain_status = || {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    request_builder()
                        .method("POST")
                        .uri("/mcp")
                        .header(header::AUTHORIZATION, "Bearer owner-secret")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ACCEPT, "application/json, text/event-stream")
                        .header("mcp-protocol-version", "2025-06-18")
                        .body(Body::from(
                            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brain_status","arguments":{}}}"#,
                        ))
                        .expect("MCP request"),
                )
                .await
                .expect("MCP response");
            let body = to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("MCP body");
            let value: serde_json::Value = serde_json::from_slice(&body).expect("JSON-RPC");
            let text = value["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_else(|| panic!("tool text: {value}"));
            serde_json::from_str::<serde_json::Value>(text).expect("status JSON")
        }
    };
    let healthy = brain_status().await;
    assert_eq!(healthy["memory"]["active"], 1);
    assert!(healthy.get("stats_warning").is_none());

    // Break only the memory statistics.
    rusqlite::Connection::open(directory.path().join("store.sqlite3"))
        .expect("database")
        .execute_batch("ALTER TABLE memories RENAME COLUMN status TO broken_status")
        .expect("break memory statistics");
    let degraded = brain_status().await;
    assert_eq!(degraded["memory"]["active"], 0);
    assert!(
        degraded["stats_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("memory statistics")),
        "{degraded}"
    );
}

#[test]
fn memory_store_errors_split_storage_failures_from_validation() {
    let locked = anyhow::Error::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        Some("database is locked".into()),
    ))
    .context("remember memory");
    let error = memory_store_error(locked);
    assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(error.retryable());
    assert!(!error.message.contains("locked"));

    let invalid = memory_store_error(anyhow!("memory title must not be empty"));
    assert_eq!(invalid.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(invalid.message, "memory title must not be empty");
}

#[test]
fn bounded_json_array_keeps_the_longest_prefix_that_fits() {
    let items = vec!["a".repeat(10), "b".repeat(10), "c".repeat(10)];
    let whole = bounded_json_array(&items, 1024).expect("encode");
    assert_eq!((whole.count, whole.truncated), (3, false));
    assert_eq!(
        serde_json::from_slice::<Vec<String>>(&whole.body).expect("JSON"),
        items
    );

    // Each encoded item is 12 bytes; two plus brackets and a comma is 27.
    let page = bounded_json_array(&items, 27).expect("encode");
    assert_eq!((page.count, page.truncated), (2, true));
    assert!(page.body.len() <= 27);
    assert_eq!(
        serde_json::from_slice::<Vec<String>>(&page.body).expect("JSON"),
        items[..2]
    );

    // A single oversized item is still returned so paging makes progress.
    let first = bounded_json_array(&items, 4).expect("encode");
    assert_eq!((first.count, first.truncated), (1, true));
}

#[tokio::test]
async fn memory_export_reports_its_count_in_headers_and_stays_an_array() {
    let (_directory, state) = test_state();
    state
        .store
        .remember(&memory_input("work", "work-export", "Exported phrase"))
        .expect("work memory");
    let app = memory_agent_app(state);
    let (status, headers, body) =
        memory_agent_call(&app, "GET", "/v1/memory/export?project=work", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["x-cortana-result-count"], "1");
    assert!(headers.get("x-cortana-truncated").is_none());
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("JSON");
    assert_eq!(value.as_array().map(Vec::len), Some(1));
}

#[test]
fn oversized_code_responses_are_a_non_retryable_validation_failure() {
    let small = encode_code_response(&serde_json::json!({"ok": true})).expect("fits");
    assert_eq!(small, br#"{"ok":true}"#);
    let error = encode_code_response(&"x".repeat(MAX_CODE_RESPONSE_BYTES)).expect_err("too large");
    assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!error.retryable());
}

fn graph_fixture(nodes: usize, edges: usize) -> GraphResponse {
    let node = |index: usize| GraphNode {
        contract_version: GraphContract::VERSION,
        id: GraphNodeId::new(NodeKind::Document, format!("doc-{index}")).expect("node id"),
        kind: NodeKind::Document,
        label: format!("Document {index} {}", "x".repeat(index % 7 * 10)),
        project: "demo".into(),
        source: Some("notes".into()),
        canonical_record_id: Some(format!("record-{index}")),
        document_id: Some(format!("record-{index}")),
        updated_at: "2026-01-01T00:00:00Z".into(),
        acl: vec!["demo".into()],
        content_revision: "1".into(),
        lifecycle_status: "active",
        derived: None,
    };
    let nodes = (0..nodes).map(node).collect::<Vec<_>>();
    let edges = (0..edges)
        .map(|index| {
            GraphEdge::new(
                nodes[index % nodes.len()].id.clone(),
                nodes[(index + 1) % nodes.len()].id.clone(),
                EdgeKind::Contains,
                EdgeOrigin::Explicit,
                "2026-01-01T00:00:00Z",
                "demo",
                vec!["demo".into()],
                RelationshipSupport {
                    record_ids: vec![format!("record-{index}")],
                    invalidation_keys: vec![format!("key-{index}")],
                },
            )
            .expect("edge")
        })
        .collect();
    GraphResponse {
        contract_version: GraphContract::VERSION,
        corpus_revision: 7,
        response_bytes: 0,
        nodes,
        edges,
        next_cursor: None,
        truncated: false,
        limits: GraphResponseLimits {
            page_size: 10,
            max_nodes: GraphContract::MAX_NODES_PER_EXPANSION,
            max_edges: GraphContract::MAX_EDGES_PER_EXPANSION,
            max_response_bytes: MAX_GRAPH_RESPONSE_BYTES,
        },
        derivation: GraphDerivationStatus {
            version: GraphContract::DEFAULT_DERIVATION_VERSION,
            mode: "request-derived",
            semantic_neighbors_enabled: false,
            enabled_edge_kinds: Vec::new(),
            disabled_edge_kinds: Vec::new(),
            rebuild_required: false,
            failures: Vec::new(),
        },
    }
}

#[test]
fn graph_trimming_fits_the_budget_in_one_pass_and_keeps_what_fits() {
    let untouched = {
        let mut response = graph_fixture(20, 40);
        fit_graph_response(&mut response, usize::MAX).expect("fit");
        assert!(!response.truncated);
        (response.nodes.len(), response.edges.len())
    };
    assert_eq!(untouched, (20, 40));

    let full = serde_json::to_vec(&graph_fixture(20, 40))
        .expect("encode")
        .len();
    for budget in [full - 1, full * 3 / 4, full / 2, full / 4] {
        let mut response = graph_fixture(20, 40);
        fit_graph_response(&mut response, budget).expect("fit");
        assert!(response.truncated);
        let exact = graph_response_bytes(&mut response).expect("size");
        assert!(exact <= budget, "{exact} > {budget}");
        // Edges go before nodes, and adding the next item back would not fit
        // by more than the conservative estimate's slack.
        if response.nodes.len() < 20 {
            assert!(response.edges.is_empty());
        }
        let mut grown = graph_fixture(20, 40);
        grown.nodes.truncate(response.nodes.len());
        grown.edges.truncate(response.edges.len() + 1);
        if response.edges.len() < 40 && response.nodes.len() == 20 {
            assert!(serde_json::to_vec(&grown).expect("encode").len() + 64 > budget);
        }
    }
}

#[tokio::test]
async fn provider_capabilities_serve_the_current_descriptor() {
    let (_directory, state) = test_state();
    let app = router(state);
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(
                request_builder()
                    .uri("/v1/provider/capabilities")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        let bytes = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON");
        assert_eq!(
            value,
            serde_json::to_value(crate::provider::CapabilityDescriptor::current())
                .expect("descriptor")
        );
    }
}

#[test]
fn graph_encoding_reports_its_own_exact_length() {
    // Each extra revision digit grows the body by one byte, so the sweep
    // walks the lengths across the 1,000 and 10,000 byte digit boundaries.
    let shapes = [(0, 0), (1, 0), (2, 0), (3, 2), (20, 40), (60, 120)];
    for ((nodes, edges), exponent) in shapes
        .into_iter()
        .flat_map(|shape| (0..20).map(move |exponent| (shape, exponent)))
    {
        let mut response = graph_fixture(nodes, edges);
        response.corpus_revision = 10_u64.pow(exponent);
        let body = encode_graph_response(&mut response).expect("encode");
        assert_eq!(body.len(), response.response_bytes);
        assert_eq!(body, serde_json::to_vec(&response).expect("reencode"));
        let value: serde_json::Value = serde_json::from_slice(&body).expect("valid JSON");
        assert_eq!(value["response_bytes"], body.len());
    }
}

#[tokio::test]
async fn framework_rejections_render_the_contract_envelope() {
    let (_directory, state) = test_state();
    let app = router(state);
    for (method, uri, body) in [
        ("POST", "/v1/search", "{not json"),
        ("GET", "/v1/documents?limit=many", ""),
        ("POST", "/v1/search", "\"x\""),
    ] {
        let response = app
            .clone()
            .oneshot(
                request_builder()
                    .method(method)
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert!(response.status().is_client_error(), "{uri}");
        assert!(response.headers().contains_key("x-cortana-correlation-id"));
        let bytes = to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("body");
        let error: serde_json::Value = serde_json::from_slice(&bytes).expect("envelope JSON");
        assert_eq!(error["contract_version"], API_CONTRACT_VERSION, "{uri}");
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        assert_eq!(error["retryable"], false);
    }

    let mut config = Config::default();
    config
        .environment
        .insert("WORK_TOKEN".into(), "work-".to_string() + "secret");
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "work-agent".into(),
        token_env: "WORK_TOKEN".into(),
        scopes: vec![QUERY_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let (_directory, state) = test_state();
    let app = router(state.with_auth_policy(AuthPolicy::from_config(&config).expect("policy")));
    let response = app
        .oneshot(
            request_builder()
                .uri("/v1/documents")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
    let bytes = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("body");
    let error: serde_json::Value = serde_json::from_slice(&bytes).expect("envelope JSON");
    assert_eq!(error["code"], "unauthorized");
}

struct SearchRerankerFixture {
    seen: Mutex<Vec<String>>,
    fail: bool,
}

#[async_trait]
impl crate::rerank::Reranker for SearchRerankerFixture {
    async fn rerank(
        &self,
        _query: &str,
        documents: &[String],
    ) -> anyhow::Result<Vec<crate::rerank::RerankedDocument>> {
        self.seen.lock().unwrap().extend_from_slice(documents);
        if self.fail {
            anyhow::bail!("synthetic private provider diagnostic");
        }
        Ok(documents
            .iter()
            .enumerate()
            .map(|(index, text)| crate::rerank::RerankedDocument {
                index,
                score: if text.contains("two service environments") {
                    2.0
                } else {
                    0.0
                },
            })
            .collect())
    }
    fn fingerprint(&self) -> String {
        "synthetic-search-reranker-v1".into()
    }
}

#[tokio::test]
async fn search_and_context_rerank_before_limiting_and_preserve_failure_order() {
    let (_directory, state) = test_state();
    let query = "deployment guidance";
    let embedding = state
        .embedder
        .embed(&[query.into()])
        .await
        .unwrap()
        .remove(0);
    for (id, project, source, content, acl) in [
        (
            "lexical",
            "work",
            "notes",
            "deployment guidance deployment guidance",
            vec![],
        ),
        (
            "semantic",
            "work",
            "notes",
            "Use two service environments for releases.",
            vec![],
        ),
        (
            "other-project",
            "personal",
            "notes",
            "private project two service environments",
            vec![],
        ),
        (
            "other-source",
            "work",
            "messages",
            "private source two service environments",
            vec![],
        ),
        (
            "other-acl",
            "work",
            "notes",
            "private ACL two service environments",
            vec!["private-team".into()],
        ),
    ] {
        state
            .store
            .upsert(
                &Document {
                    source: source.into(),
                    source_id: id.into(),
                    title: content.into(),
                    content: content.into(),
                    uri: Some(format!("https://example.invalid/{id}")),
                    updated_at: chrono::Utc::now(),
                    project: project.into(),
                    acl,
                    metadata: serde_json::json!({}),
                },
                &[(content.into(), embedding.clone())],
            )
            .unwrap();
    }
    let mut config = Config::default();
    config.environment.insert(
        "RERANK_TEST_ACCESS".into(),
        "synthetic-rerank-access".into(),
    );
    config.auth.tokens = vec![AuthTokenConfig {
        principal: "rerank-reader".into(),
        token_env: "RERANK_TEST_ACCESS".into(),
        scopes: vec![QUERY_SCOPE.into()],
        acl: vec!["work".into()],
    }];
    let state = state.with_auth_policy(AuthPolicy::from_config(&config).unwrap());
    for path in ["/v1/search", "/v1/context"] {
        for fail in [false, true] {
            let reranker = Arc::new(SearchRerankerFixture {
                seen: Mutex::new(Vec::new()),
                fail,
            });
            let response = router(state.clone().with_reranker(Some(reranker.clone()))).oneshot(
                request_builder().method("POST").uri(path).header(header::CONTENT_TYPE,"application/json").header(header::AUTHORIZATION,"Bearer synthetic-rerank-access")
                .body(Body::from(r#"{"query":"deployment guidance","project":"work","source":"notes","limit":1}"#)).unwrap()
            ).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let expected_mode = if fail { "rerank-fallback" } else { "hybrid" };
            if path == "/v1/search" {
                assert_eq!(
                    response.headers()["x-cortana-retrieval-mode"],
                    expected_mode
                );
                assert_eq!(
                    response.headers()["x-cortana-retrieval-degraded"],
                    if fail { "true" } else { "false" }
                );
                assert_eq!(response.headers()["x-cortana-retrieval-returned"], "1");
            }
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let evidence = if path == "/v1/context" {
                assert_eq!(json["retrieval_mode"], expected_mode);
                assert_eq!(json["degradation"].is_object(), fail);
                assert!(json["canonical_digest"].as_str().unwrap().len() == 64);
                &json["evidence"]
            } else {
                &json
            };
            assert_eq!(evidence.as_array().unwrap().len(), 1);
            assert_eq!(
                evidence[0]["source_id"],
                if fail { "lexical" } else { "semantic" }
            );
            assert!(
                !String::from_utf8_lossy(&bytes).contains("synthetic private provider diagnostic")
            );
            let sent = reranker.seen.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert!(sent.iter().all(|text| !text.contains("private")));
        }
    }
}

/// Replace the values a live route legitimately varies between runs (random
/// ids, wall-clock timestamps, hex identifiers derived from them and the
/// process uptime) with stable placeholders. Structure, field presence, null
/// versus absent, literal values and integer representation stay exactly what
/// the native serializer wrote.
fn stabilize_wire_example(value: &mut serde_json::Value, seen: &mut BTreeMap<String, String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, entry) in map.iter_mut() {
                if key == "uptime_seconds" || key == "stats_age_seconds" {
                    *entry = serde_json::json!(0);
                } else {
                    stabilize_wire_example(entry, seen);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                stabilize_wire_example(item, seen);
            }
        }
        serde_json::Value::String(text) => {
            if chrono::DateTime::parse_from_rfc3339(text).is_ok() {
                *text = "1970-01-01T00:00:00Z".to_string();
            } else {
                *text = stabilize_identifiers(text, seen);
            }
        }
        _ => {}
    }
}

/// Replace each UUID or 64-digit hex run inside `text` (for example the
/// digest in `derived:<sha256>`) with a placeholder numbered in first-seen
/// order, so the same source value maps to the same placeholder everywhere.
fn stabilize_identifiers(text: &str, seen: &mut BTreeMap<String, String>) -> String {
    let mut output = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, output: &mut String, seen: &mut BTreeMap<String, String>| {
        let is_uuid = run.len() == 36 && uuid::Uuid::parse_str(run).is_ok();
        let is_digest = run.len() == 64 && run.bytes().all(|byte| byte.is_ascii_hexdigit());
        if is_uuid || is_digest {
            let next = seen.len() + 1;
            let placeholder = seen.entry(run.clone()).or_insert_with(|| {
                if is_uuid {
                    format!("00000000-0000-4000-8000-{next:012}")
                } else {
                    format!("{next:064x}")
                }
            });
            output.push_str(placeholder);
        } else {
            output.push_str(run);
        }
        run.clear();
    };
    for character in text.chars() {
        if character.is_ascii_hexdigit() || character == '-' {
            run.push(character);
        } else {
            flush(&mut run, &mut output, seen);
            output.push(character);
        }
    }
    flush(&mut run, &mut output, seen);
    output
}

/// The status and derived-memory bodies the web and Desktop clients decode
/// (`parseBrainStatus`, `parseDerivedMemoryResponse`), produced by the real
/// routes over a synthetic store. `scripts/checks/wire-schema-contract.test.ts`
/// feeds the same file to the maintained TypeScript parsers.
#[tokio::test]
async fn status_and_memory_wire_examples_match_native_serialization() {
    let (_directory, state) = test_state();
    state
        .store
        .remember(&MemoryInput {
            kind: "semantic".into(),
            project: "work".into(),
            title: "Synthetic release policy".into(),
            content: "Synthetic release checks are required because quality matters".into(),
            source: "agent".into(),
            source_id: "synthetic-derived".into(),
            dedupe_key: None,
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({ "synthetic": true }),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("synthetic memory");
    let app = router(state);

    let mut bodies = Vec::new();
    for uri in ["/v1/status", "/v1/memory/derived?project=work&limit=20"] {
        let response = app
            .clone()
            .oneshot(
                request_builder()
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        let body = to_bytes(response.into_body(), 256 * 1024)
            .await
            .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&body).expect("JSON body");
        bodies.push(value);
    }
    let derived_memory = bodies.pop().expect("derived memory body");
    let status = bodies.pop().expect("status body");

    // The derived body must still be the native type after the round trip.
    let decoded: crate::derived::DerivedMemoryResponse =
        serde_json::from_value(derived_memory.clone()).expect("native derived memory decodes");
    assert_eq!(
        decoded.contract_version,
        crate::derived::DERIVED_MEMORY_CONTRACT_VERSION
    );
    assert!(
        !decoded.representations.is_empty(),
        "synthetic memory derives"
    );

    let mut examples = serde_json::json!({
        "derived_memory_contract_version": crate::derived::DERIVED_MEMORY_CONTRACT_VERSION,
        "valid": { "status": status, "derived_memory": derived_memory },
        "invalid_overrides": {
            "derived_memory": {
                "unsupported_contract_version": { "contract_version": "cortana.memory-derived.v99" },
                "missing_contract_version": { "contract_version": null },
                "string_memory_revision": { "memory_revision": "1" },
                "unsafe_web_integer": { "memory_revision": 9_007_199_254_740_992_u64 },
                "null_representations": { "representations": null }
            },
            "status": {
                "unknown_query_mode": { "query": { "mode": "oracle" } },
                "null_memory": { "memory": null },
                "string_memory_active": { "memory": { "active": "1" } },
                "missing_sources": { "sources": null }
            }
        }
    });
    let mut seen = BTreeMap::new();
    stabilize_wire_example(&mut examples, &mut seen);
    super::wire_schema_snapshots::check_snapshot("status-memory-wire-examples.json", &examples);
}
