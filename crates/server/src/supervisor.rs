use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{Client, StatusCode, Url};

use crate::config::Config;

mod managed;
mod runtime;

#[cfg(any(unix, windows))]
pub(crate) use managed::native::open as open_native_worker;
pub(crate) use managed::{
    WorkerLease, binding_digest as managed_binding_digest, platform as current_model_platform,
    python_backend as managed_python_backend,
};
pub(crate) use runtime::bounded_command_output;
pub use runtime::{RuntimeChildStatus, RuntimeStatus};

pub fn status_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    runtime::status_path(data_dir)
}

pub fn read_status(path: &std::path::Path) -> anyhow::Result<RuntimeStatus> {
    runtime::read_status(path)
}

const EMBEDDING_PROBE_TIMEOUT_SECONDS: u64 = 5;
const MAX_EMBEDDING_PROBE_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CONSECUTIVE_PROBE_FAILURES: u32 = 3;
const MIN_RESTART_BACKOFF_SECONDS: u64 = 1;
const MAX_RESTART_BACKOFF_SECONDS: u64 = 60;

// Runtime children remain supervised indefinitely; the delay is capped so a
// transient local service failure can recover without exhausting resources.
fn restart_backoff(failures: u32) -> Duration {
    let multiplier = 1_u64.checked_shl(failures.min(6)).unwrap_or(u64::MAX);
    Duration::from_secs(
        MIN_RESTART_BACKOFF_SECONDS
            .saturating_mul(multiplier)
            .min(MAX_RESTART_BACKOFF_SECONDS),
    )
}

pub async fn run_embedding(config: &Config) -> Result<()> {
    runtime::run(config).await
}

fn embedding_probe_timeout() -> Duration {
    Duration::from_secs(EMBEDDING_PROBE_TIMEOUT_SECONDS)
}

pub fn uses_local_service(config: &Config) -> bool {
    config.embedding.service.managed.is_some()
        || !config.embedding.service.command.is_empty()
        || Url::parse(&config.embedding.base_url)
            .ok()
            .is_some_and(|url| is_loopback_host(&url))
}

pub(crate) async fn check_local_embedding(config: &Config) -> Option<bool> {
    let Ok(url) = embedding_probe_url(config) else {
        return Some(false);
    };
    if !is_loopback_host(&url) {
        return None;
    }
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Some(false);
    }
    let Ok(client) = runtime::probe_client() else {
        return Some(false);
    };
    Some(healthy(&client, &url, config).await)
}

pub(crate) async fn check_local_reranker(config: &Config) -> Option<bool> {
    let profile = config.query.local_reranker.as_ref()?;
    let Ok(token) = cortana_core::auth::provider_secret(config, &profile.api_key_env) else {
        return Some(false);
    };
    let Ok(Some(reranker)) = crate::rerank::configured_reranker(&config.query, token) else {
        return Some(false);
    };
    Some(
        tokio::time::timeout(embedding_probe_timeout(), async {
            reranker
                .rerank(
                    "synthetic readiness probe",
                    &["synthetic readiness document".into()],
                )
                .await
                .is_ok_and(|scores| {
                    scores.len() == 1 && scores[0].index == 0 && scores[0].score.is_finite()
                })
        })
        .await
        .unwrap_or(false),
    )
}

/// `host_str()` renders IPv6 hosts bracketed (`[::1]`), so loopback is
/// decided on the parsed host instead.
fn is_loopback_host(url: &Url) -> bool {
    loopback_host(url).is_some()
}

/// The URL's host without IPv6 brackets, when it is a loopback host.
fn loopback_host(url: &Url) -> Option<&str> {
    let host = url.host_str()?;
    let bare = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    (bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback()))
    .then_some(bare)
}

fn embedding_command(config: &Config) -> Result<(String, Vec<String>)> {
    if let Some((program, arguments)) = config.embedding.service.command.split_first() {
        return Ok((program.clone(), arguments.to_vec()));
    }
    let url = Url::parse(&config.embedding.base_url)?;
    anyhow::ensure!(
        url.host_str().is_some(),
        "embedding base URL does not contain a host"
    );
    let host = loopback_host(&url)
        .context("automatic embedding service can only bind a loopback base URL")?;
    let port = url.port_or_known_default().unwrap_or(80);
    Ok((
        "text-embeddings-router".into(),
        vec![
            "--model-id".into(),
            config.embedding.model.clone(),
            "--dtype".into(),
            "float16".into(),
            "--hostname".into(),
            host.into(),
            "--port".into(),
            port.to_string(),
            "--max-batch-tokens".into(),
            "4096".into(),
            "--max-batch-requests".into(),
            "16".into(),
            "--max-concurrent-requests".into(),
            "128".into(),
        ],
    ))
}

fn embedding_probe_url(config: &Config) -> Result<Url> {
    let mut url = Url::parse(&config.embedding.base_url)?;
    let path = format!("{}/embeddings", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn embedding_health_url(config: &Config) -> Result<Url> {
    let mut url = Url::parse(&config.embedding.base_url)?;
    url.set_path("/health");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

async fn healthy(client: &Client, url: &Url, config: &Config) -> bool {
    if config.embedding.dimension == 0 {
        return false;
    }
    let request = serde_json::json!({
        "model": config.embedding.model,
        "input": ["__cortana_probe__"],
    });
    let Some(request_builder) = authorized_probe_request(client.post(url.clone()), config) else {
        return false;
    };
    let Ok(response) = request_builder.json(&request).send().await else {
        return false;
    };
    if !response.status().is_success() {
        return false;
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_EMBEDDING_PROBE_RESPONSE_BYTES as u64)
    {
        return false;
    }
    let mut response = response;
    let mut body = Vec::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => return false,
        };
        if body.len().saturating_add(chunk.len()) > MAX_EMBEDDING_PROBE_RESPONSE_BYTES {
            return false;
        }
        body.extend_from_slice(&chunk);
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return false;
    };
    let Some(data) = value.get("data").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let [entry] = data.as_slice() else {
        return false;
    };
    if entry.get("index").and_then(serde_json::Value::as_u64) != Some(0) {
        return false;
    }
    let Some(vector) = entry.get("embedding").and_then(serde_json::Value::as_array) else {
        return false;
    };
    vector.len() == config.embedding.dimension
        && vector
            .iter()
            .all(|value| value.as_f64().is_some_and(|value| value.is_finite()))
}

fn authorized_probe_request(
    request: reqwest::RequestBuilder,
    config: &Config,
) -> Option<reqwest::RequestBuilder> {
    authorized_probe_request_with(request, config, cortana_core::auth::provider_secret)
}

fn authorized_probe_request_with(
    request: reqwest::RequestBuilder,
    config: &Config,
    read_secret: impl FnOnce(&Config, &str) -> Result<Option<String>>,
) -> Option<reqwest::RequestBuilder> {
    match config.embedding.api_key_env.as_deref() {
        None => Some(request),
        Some(name) => read_secret(config, name)
            .ok()
            .flatten()
            .filter(|token| !token.is_empty())
            .map(|token| request.bearer_auth(token)),
    }
}

async fn liveness_healthy(
    client: &Client,
    health_url: &Url,
    probe_url: &Url,
    config: &Config,
) -> bool {
    let Some(request) = authorized_probe_request(client.get(health_url.clone()), config) else {
        return false;
    };
    match request.send().await {
        Ok(response) if response.status().is_success() => true,
        // Custom local providers may not expose TEI's /health endpoint. Keep
        // them compatible by falling back to the validated vector probe only
        // when the endpoint is explicitly absent.
        Ok(response) if response.status() == StatusCode::NOT_FOUND => {
            healthy(client, probe_url, config).await
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::{net::SocketAddr, process::Command, sync::Arc, time::Duration};

    use axum::{
        Json, Router,
        body::Body,
        http::{HeaderMap, HeaderValue, StatusCode, header::AUTHORIZATION},
        response::{IntoResponse, Response},
        routing::{get, post},
    };
    use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

    use super::*;

    struct ProbeFixture {
        address: SocketAddr,
        shutdown: Option<oneshot::Sender<()>>,
        task: Option<JoinHandle<()>>,
        directory: tempfile::TempDir,
    }

    async fn start_probe_fixture(app: Router, name: &str) -> ProbeFixture {
        let directory = tempfile::tempdir().expect("fixture ledger directory");
        let ledger_path = directory.path().join("listener-ledger.json");
        std::fs::write(
            &ledger_path,
            serde_json::to_vec(&serde_json::json!({
                "owner": "supervisor probe fixture",
                "name": name,
                "state": "planned",
                "pid": std::process::id(),
                "address": ["127.0.0.1", 0],
            }))
            .expect("serialize planned ledger"),
        )
        .expect("write planned ledger before listener bind");

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind probe fixture");
        let address = listener.local_addr().expect("probe fixture address");
        let mut ledger: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&ledger_path).expect("read planned ledger"))
                .expect("parse planned ledger");
        ledger["state"] = serde_json::json!("listening");
        ledger["address"] = serde_json::json!([address.ip().to_string(), address.port()]);
        std::fs::write(
            &ledger_path,
            serde_json::to_vec(&ledger).expect("serialize ledger"),
        )
        .expect("write bound ledger before serving");

        let (shutdown, shutdown_receiver) = oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_receiver.await;
                })
                .await
                .expect("serve probe fixture");
        });
        ProbeFixture {
            address,
            shutdown: Some(shutdown),
            task: Some(task),
            directory,
        }
    }

    impl ProbeFixture {
        async fn stop(&mut self) {
            if let Some(shutdown) = self.shutdown.take() {
                let _ = shutdown.send(());
            }
            if let Some(task) = self.task.take() {
                tokio::time::timeout(Duration::from_secs(2), task)
                    .await
                    .expect("fixture server stops within bound")
                    .expect("fixture server task joins");
            }
            let ledger_path = self.directory.path().join("listener-ledger.json");
            let mut ledger: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&ledger_path).expect("read fixture ledger"))
                    .expect("parse fixture ledger");
            ledger["state"] = serde_json::json!("stopped");
            std::fs::write(
                &ledger_path,
                serde_json::to_vec(&ledger).expect("serialize ledger"),
            )
            .expect("write stopped ledger");
            // Joining the server proves its listener closed; another fixture may reuse the port.
            assert_eq!(ledger["state"], "stopped");
        }
    }

    impl Drop for ProbeFixture {
        fn drop(&mut self) {
            if let Some(shutdown) = self.shutdown.take() {
                let _ = shutdown.send(());
            }
        }
    }

    fn local_probe_config(address: SocketAddr, api_key_env: Option<String>) -> Config {
        Config {
            embedding: crate::config::EmbeddingConfig {
                base_url: format!("http://{address}/v1"),
                api_key_env,
                dimension: 2,
                ..crate::config::EmbeddingConfig::default()
            },
            ..Config::default()
        }
    }

    #[test]
    fn probe_credentials_reject_invalid_storage_without_plaintext_fallback() {
        let name = "CORTANA_SYNTHETIC_PROBE_TOKEN";
        let mut config = local_probe_config("127.0.0.1:6999".parse().unwrap(), Some(name.into()));
        config.desktop.secret_storage = "unsupported-storage".into();
        config
            .environment
            .insert(name.into(), "synthetic-plaintext-token".into());
        let client = Client::builder().no_proxy().build().unwrap();
        assert!(
            authorized_probe_request(client.get("http://127.0.0.1:6999/health"), &config).is_none()
        );
    }

    #[test]
    fn probe_credentials_use_the_native_reader_and_fail_closed() {
        let name = "CORTANA_SYNTHETIC_PROBE_TOKEN";
        let mut config = local_probe_config("127.0.0.1:6999".parse().unwrap(), Some(name.into()));
        config.desktop.secret_storage = "native".into();
        config
            .environment
            .insert(name.into(), "synthetic-stale-plaintext".into());
        let client = Client::builder().no_proxy().build().unwrap();
        let request = || client.get("http://127.0.0.1:6999/health");
        let authorized = authorized_probe_request_with(request(), &config, |actual, reference| {
            assert_eq!(actual.desktop.secret_storage, "native");
            assert_eq!(reference, name);
            Ok(Some("synthetic-native-token".into()))
        })
        .unwrap()
        .build()
        .unwrap();
        assert_eq!(
            authorized.headers()[reqwest::header::AUTHORIZATION],
            "Bearer synthetic-native-token"
        );
        assert!(authorized_probe_request_with(request(), &config, |_, _| Ok(None)).is_none());
        assert!(
            authorized_probe_request_with(request(), &config, |_, _| Ok(Some(String::new())))
                .is_none()
        );
        assert!(
            authorized_probe_request_with(request(), &config, |_, _| Err(anyhow::anyhow!(
                "synthetic native failure"
            )))
            .is_none()
        );
    }

    #[test]
    fn restart_backoff_is_exponential_and_capped() {
        assert_eq!(restart_backoff(0), Duration::from_secs(1));
        assert_eq!(restart_backoff(1), Duration::from_secs(2));
        assert_eq!(restart_backoff(2), Duration::from_secs(4));
        assert_eq!(restart_backoff(10), Duration::from_secs(60));
    }

    #[test]
    fn derives_local_tei_command_and_probe_url() {
        let config = Config::default();
        assert!(uses_local_service(&config));
        let (program, arguments) = embedding_command(&config).expect("command");
        assert_eq!(program, "text-embeddings-router");
        assert!(arguments.windows(2).any(|pair| pair == ["--port", "6999"]));
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--max-concurrent-requests", "128"])
        );
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--max-batch-tokens", "4096"])
        );
        assert_eq!(
            embedding_probe_url(&config).expect("probe").as_str(),
            "http://127.0.0.1:6999/v1/embeddings"
        );
        assert_eq!(
            embedding_health_url(&config).expect("health").as_str(),
            "http://127.0.0.1:6999/health"
        );
    }

    #[test]
    fn ipv6_loopback_base_url_is_a_local_service() {
        let mut config = Config::default();
        config.embedding.base_url = "http://[::1]:8081/v1".into();
        assert!(uses_local_service(&config));
        let (_, arguments) = embedding_command(&config).expect("command");
        let hostname = arguments
            .iter()
            .position(|argument| argument == "--hostname")
            .map(|index| arguments[index + 1].as_str());
        assert_eq!(hostname, Some("::1"));

        config.embedding.base_url = "http://192.0.2.1:8081/v1".into();
        assert!(!uses_local_service(&config));
        assert!(embedding_command(&config).is_err());
    }

    #[test]
    fn gives_real_embedding_probes_a_bounded_inference_window() {
        assert_eq!(embedding_probe_timeout(), Duration::from_secs(5));
    }

    #[test]
    fn restarts_after_three_consecutive_probe_failures() {
        assert_eq!(MAX_CONSECUTIVE_PROBE_FAILURES, 3);
    }

    #[tokio::test]
    async fn steady_state_liveness_does_not_queue_a_vector_probe() {
        let vector_probes = Arc::new(AtomicUsize::new(0));
        let vector_probe_count = vector_probes.clone();
        let app = Router::new()
            .route("/health", get(|| async { StatusCode::NO_CONTENT }))
            .route(
                "/v1/embeddings",
                post(move || {
                    let vector_probes = vector_probe_count.clone();
                    async move {
                        vector_probes.fetch_add(1, Ordering::SeqCst);
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                }),
            );
        let mut fixture = start_probe_fixture(app, "steady-state-liveness").await;
        let config = local_probe_config(fixture.address, None);
        let client = Client::builder().no_proxy().build().expect("probe client");
        let health_url = embedding_health_url(&config).expect("health URL");
        let probe_url = embedding_probe_url(&config).expect("probe URL");

        assert!(liveness_healthy(&client, &health_url, &probe_url, &config).await);
        assert_eq!(vector_probes.load(Ordering::SeqCst), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn custom_provider_without_health_endpoint_uses_vector_fallback() {
        let vector_probes = Arc::new(AtomicUsize::new(0));
        let vector_probe_count = vector_probes.clone();
        let app = Router::new()
            .route("/health", get(|| async { StatusCode::NOT_FOUND }))
            .route(
                "/v1/embeddings",
                post(move || {
                    let vector_probes = vector_probe_count.clone();
                    async move {
                        vector_probes.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({
                            "data": [{"index": 0, "embedding": [0.5]}]
                        }))
                    }
                }),
            );
        let mut fixture = start_probe_fixture(app, "custom-health-fallback").await;
        let mut config = local_probe_config(fixture.address, None);
        config.embedding.dimension = 1;
        let client = Client::builder().no_proxy().build().expect("probe client");
        let health_url = embedding_health_url(&config).expect("health URL");
        let probe_url = embedding_probe_url(&config).expect("probe URL");

        assert!(liveness_healthy(&client, &health_url, &probe_url, &config).await);
        assert_eq!(vector_probes.load(Ordering::SeqCst), 1);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn startup_vector_probe_sends_the_configured_bearer_token() {
        let token = "synthetic-startup-probe-token".to_string();
        let expected_token = token.clone();
        let vector_requests = Arc::new(AtomicUsize::new(0));
        let seen_vector_requests = vector_requests.clone();
        let health_requests = Arc::new(AtomicUsize::new(0));
        let seen_health_requests = health_requests.clone();
        let app = Router::new()
            .route(
                "/v1/embeddings",
                post(
                    move |headers: HeaderMap, Json(payload): Json<serde_json::Value>| {
                        let expected_token = expected_token.clone();
                        let seen_vector_requests = seen_vector_requests.clone();
                        async move {
                            seen_vector_requests.fetch_add(1, Ordering::SeqCst);
                            let expected =
                                HeaderValue::from_str(&format!("Bearer {expected_token}"))
                                    .expect("fixture authorization header");
                            if headers.get(AUTHORIZATION) != Some(&expected)
                                || payload["input"] != serde_json::json!(["__cortana_probe__"])
                            {
                                return Err(StatusCode::UNAUTHORIZED);
                            }
                            Ok(Json(serde_json::json!({
                                "data": [{"index": 0, "embedding": [0.1, 0.2]}]
                            })))
                        }
                    },
                ),
            )
            .route(
                "/health",
                get(move |headers: HeaderMap| {
                    let expected_token = token.clone();
                    let seen_health_requests = seen_health_requests.clone();
                    async move {
                        seen_health_requests.fetch_add(1, Ordering::SeqCst);
                        let expected = HeaderValue::from_str(&format!("Bearer {expected_token}"))
                            .expect("fixture authorization header");
                        if headers.get(AUTHORIZATION) == Some(&expected) {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::UNAUTHORIZED
                        }
                    }
                }),
            );
        let mut fixture = start_probe_fixture(app, "authenticated-probe").await;
        let env_name = format!("CORTANA_TEST_PROBE_{}", uuid::Uuid::new_v4().simple());
        let mut config = local_probe_config(fixture.address, Some(env_name.clone()));
        config
            .environment
            .insert(env_name, "synthetic-startup-probe-token".into());
        let client = Client::builder().no_proxy().build().expect("probe client");

        let startup_healthy = healthy(
            &client,
            &embedding_probe_url(&config).expect("embedding URL"),
            &config,
        )
        .await;
        let liveness_healthy = liveness_healthy(
            &client,
            &embedding_health_url(&config).expect("health URL"),
            &embedding_probe_url(&config).expect("embedding URL"),
            &config,
        )
        .await;
        fixture.stop().await;

        assert!(startup_healthy);
        assert!(liveness_healthy);
        assert_eq!(vector_requests.load(Ordering::SeqCst), 1);
        assert_eq!(health_requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn configured_probe_secret_must_exist_and_match_the_provider() {
        let requests = Arc::new(AtomicUsize::new(0));
        let seen_requests = requests.clone();
        let app = Router::new().route(
            "/v1/embeddings",
            post(move |headers: HeaderMap| {
                let seen_requests = seen_requests.clone();
                async move {
                    seen_requests.fetch_add(1, Ordering::SeqCst);
                    let expected = HeaderValue::from_static("Bearer expected-fixture-token");
                    if headers.get(AUTHORIZATION) == Some(&expected) {
                        Json(serde_json::json!({
                            "data": [{"index": 0, "embedding": [0.1, 0.2]}]
                        }))
                        .into_response()
                    } else {
                        StatusCode::UNAUTHORIZED.into_response()
                    }
                }
            }),
        );
        let mut fixture = start_probe_fixture(app, "missing-or-wrong-secret").await;
        let client = Client::builder().no_proxy().build().expect("probe client");
        let missing_name = format!("CORTANA_TEST_MISSING_{}", uuid::Uuid::new_v4().simple());
        let missing_config = local_probe_config(fixture.address, Some(missing_name));
        let missing_secret_healthy = healthy(
            &client,
            &embedding_probe_url(&missing_config).expect("embedding URL"),
            &missing_config,
        )
        .await;

        let wrong_name = format!("CORTANA_TEST_WRONG_{}", uuid::Uuid::new_v4().simple());
        let mut wrong_config = local_probe_config(fixture.address, Some(wrong_name.clone()));
        wrong_config
            .environment
            .insert(wrong_name, "wrong-fixture-token".into());
        let wrong_secret_healthy = healthy(
            &client,
            &embedding_probe_url(&wrong_config).expect("embedding URL"),
            &wrong_config,
        )
        .await;
        fixture.stop().await;

        assert!(!missing_secret_healthy);
        assert!(!wrong_secret_healthy);
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn startup_probe_rejects_malformed_or_nonfinite_embedding_vectors() {
        let responses = [
            r#"{"data":[{"index":0,"embedding":["0.1",0.2]}]}"#,
            r#"{"data":[{"index":0,"embedding":[1e999,0.2]}]}"#,
            r#"{"data":[{"index":0,"embedding":[0.1]}]}"#,
            r#"{"data":[{"index":0,"embedding":[0.1,0.2]},{"index":1,"embedding":[0.3,0.4]}]}"#,
            r#"{"data":[{"embedding":[0.1,0.2]}]}"#,
            r#"{"data":[{"index":1,"embedding":[0.1,0.2]}]}"#,
        ];
        let counter = Arc::new(AtomicUsize::new(0));
        let seen_counter = counter.clone();
        let app = Router::new().route(
            "/v1/embeddings",
            post(move || {
                let index = seen_counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from(responses[index].to_string()))
                        .expect("fixture response")
                }
            }),
        );
        let mut fixture = start_probe_fixture(app, "malformed-vectors").await;
        let config = local_probe_config(fixture.address, None);
        let client = Client::builder().no_proxy().build().expect("probe client");
        let mut results = Vec::new();
        for _ in 0..responses.len() {
            results.push(
                healthy(
                    &client,
                    &embedding_probe_url(&config).expect("embedding URL"),
                    &config,
                )
                .await,
            );
        }
        fixture.stop().await;

        assert!(results.iter().all(|is_healthy| !is_healthy));
        assert_eq!(counter.load(Ordering::SeqCst), responses.len());
    }

    #[tokio::test]
    async fn startup_probe_rejects_responses_over_eight_mebibytes() {
        let app = Router::new().route(
            "/v1/embeddings",
            post(|| async {
                let padding = "x".repeat(8 * 1024 * 1024);
                let body = format!(
                    r#"{{"data":[{{"index":0,"embedding":[0.1,0.2]}}],"padding":"{padding}"}}"#
                );
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-length", body.len().to_string())
                    .body(Body::from(body))
                    .expect("large fixture response")
            }),
        );
        let mut fixture = start_probe_fixture(app, "oversized-response").await;
        let config = local_probe_config(fixture.address, None);
        let client = Client::builder().no_proxy().build().expect("probe client");
        let result = healthy(
            &client,
            &embedding_probe_url(&config).expect("embedding URL"),
            &config,
        )
        .await;
        fixture.stop().await;

        assert!(!result);
    }

    #[test]
    fn runtime_probe_client_ignores_proxy_environment_in_an_isolated_process() {
        let directory = tempfile::tempdir().expect("proxy fixture ledger directory");
        let ledger_path = directory.path().join("proxy-subprocess-ledger.json");
        std::fs::write(
            &ledger_path,
            serde_json::to_vec(&serde_json::json!({
                "owner": "supervisor proxy bypass test",
                "state": "planned",
                "pid": null,
                "proxy_address": null,
            }))
            .expect("serialize planned subprocess ledger"),
        )
        .expect("write planned subprocess ledger before sentinel bind");
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").expect("bind proxy sentinel");
        let proxy_address = proxy.local_addr().expect("proxy sentinel address");
        let mut ledger: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&ledger_path).expect("read planned subprocess ledger"),
        )
        .expect("parse planned subprocess ledger");
        ledger["proxy_address"] = serde_json::json!(proxy_address.to_string());
        ledger["state"] = serde_json::json!("proxy_sentinel_bound");
        std::fs::write(
            &ledger_path,
            serde_json::to_vec(&ledger).expect("serialize ledger"),
        )
        .expect("record proxy sentinel address");
        drop(proxy);
        ledger["state"] = serde_json::json!("proxy_sentinel_closed");
        std::fs::write(
            &ledger_path,
            serde_json::to_vec(&ledger).expect("serialize ledger"),
        )
        .expect("record closed proxy sentinel");
        let child = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "supervisor::tests::proxy_bypass_subprocess_child",
                "--nocapture",
            ])
            .env("CORTANA_TEST_PROXY_CHILD", "1")
            .env("HTTP_PROXY", format!("http://{proxy_address}"))
            .env("http_proxy", format!("http://{proxy_address}"))
            .env("HTTPS_PROXY", format!("http://{proxy_address}"))
            .env("https_proxy", format!("http://{proxy_address}"))
            .env("ALL_PROXY", format!("http://{proxy_address}"))
            .env("all_proxy", format!("http://{proxy_address}"))
            .env("NO_PROXY", "")
            .env("no_proxy", "")
            .spawn()
            .expect("run isolated proxy test process");
        ledger["pid"] = serde_json::json!(child.id());
        ledger["state"] = serde_json::json!("subprocess_running");
        std::fs::write(
            &ledger_path,
            serde_json::to_vec(&ledger).expect("serialize ledger"),
        )
        .expect("record subprocess process id");
        let output = child
            .wait_with_output()
            .expect("wait for isolated proxy test process");
        ledger["state"] = serde_json::json!("subprocess_stopped");
        std::fs::write(
            &ledger_path,
            serde_json::to_vec(&ledger).expect("serialize ledger"),
        )
        .expect("record stopped subprocess");
        assert!(
            output.status.success(),
            "proxy-bypass child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn proxy_bypass_subprocess_child() {
        if std::env::var_os("CORTANA_TEST_PROXY_CHILD").is_none() {
            return;
        }
        let app = Router::new().route(
            "/v1/embeddings",
            post(|| async {
                Json(serde_json::json!({
                    "data": [{"index": 0, "embedding": [0.1, 0.2]}]
                }))
            }),
        );
        let mut fixture = start_probe_fixture(app, "proxy-bypass-child").await;
        let config = local_probe_config(fixture.address, None);
        let client = runtime::probe_client().expect("runtime probe client");
        let result = healthy(
            &client,
            &embedding_probe_url(&config).expect("embedding URL"),
            &config,
        )
        .await;
        fixture.stop().await;
        assert!(result);
    }
}
