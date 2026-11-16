use std::time::Duration;

use assert_cmd::Command;
use cortana::config::{Config, LocalRerankerConfig};
use tempfile::tempdir;

fn configured(endpoint: &str, directory: &std::path::Path) -> Config {
    let mut config = Config {
        data_dir: directory.join("data"),
        ..Default::default()
    };
    config.query.local_reranker = Some(LocalRerankerConfig {
        endpoint: endpoint.into(),
        model: "synthetic/reranker".into(),
        revision: "1".repeat(40),
        api_key_env: "CORTANA_TEST_RERANKER_CREDENTIAL".into(),
        request_timeout_seconds: 2,
    });
    config
}

#[test]
fn server_rejects_a_missing_reranker_credential_before_listening() {
    let directory = tempdir().unwrap();
    let config = configured("http://127.0.0.1:1/v1/rerank", directory.path());
    let path = directory.path().join("config.toml");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .args(["--offline", "--config"])
        .arg(path)
        .args(["serve", "--no-web", "--address", "127.0.0.1:0"])
        .env_remove("CORTANA_DESKTOP_PROCESS_GROUP")
        .env_remove("CORTANA_TEST_RERANKER_CREDENTIAL")
        .timeout(Duration::from_secs(5))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("reranker credential reference"));
}

#[test]
fn server_rejects_a_remote_reranker_without_disclosing_its_credential() {
    let directory = tempdir().unwrap();
    let config = configured("https://example.invalid/v1/rerank", directory.path());
    let path = directory.path().join("config.toml");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let token = "t".repeat(48);
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .args(["--offline", "--config"])
        .arg(path)
        .args(["serve", "--no-web", "--address", "127.0.0.1:0"])
        .env_remove("CORTANA_DESKTOP_PROCESS_GROUP")
        .env("CORTANA_TEST_RERANKER_CREDENTIAL", &token)
        .timeout(Duration::from_secs(5))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("loopback endpoint"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(&token));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(&token));
}

#[test]
fn mcp_validates_the_reranker_profile_before_starting_stdio() {
    for (endpoint, credential, error) in [
        (
            "http://127.0.0.1:1/v1/rerank",
            None,
            "reranker credential reference",
        ),
        (
            "https://example.invalid/v1/rerank",
            Some("t".repeat(48)),
            "loopback endpoint",
        ),
    ] {
        let directory = tempdir().unwrap();
        let config = configured(endpoint, directory.path());
        let path = directory.path().join("config.toml");
        std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
        let mut command = Command::cargo_bin("cortana").unwrap();
        command
            .args(["--offline", "--config"])
            .arg(path)
            .arg("mcp")
            .env_remove("CORTANA_DESKTOP_PROCESS_GROUP")
            .env_remove("CORTANA_TEST_RERANKER_CREDENTIAL")
            .timeout(Duration::from_secs(5));
        if let Some(token) = &credential {
            command.env("CORTANA_TEST_RERANKER_CREDENTIAL", token);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(error),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if let Some(token) = credential {
            assert!(!String::from_utf8_lossy(&output.stderr).contains(&token));
            assert!(!String::from_utf8_lossy(&output.stdout).contains(&token));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_search_and_context_apply_local_model_ranking_and_report_fallback() {
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use cortana::{
        embed::{DeterministicEmbedder, Embedder},
        model::Document,
        store::Store,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    let directory = tempdir().unwrap();
    let failed = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let provider_state = (failed.clone(), calls.clone());
    let app = Router::new().route("/v1/rerank",post(|State((failed,calls)): State<(Arc<AtomicBool>, Arc<AtomicUsize>)>, headers: HeaderMap, Json(body):Json<serde_json::Value>| async move {
        assert_eq!(headers["authorization"],format!("Bearer {}","t".repeat(48)));
        calls.fetch_add(1,Ordering::SeqCst);
        let docs = body["documents"].as_array().unwrap();
        assert_eq!(docs.len(),2);
        assert!(docs.iter().all(|text| !text.as_str().unwrap().contains("private")));
        if failed.load(Ordering::SeqCst) {
            return (StatusCode::SERVICE_UNAVAILABLE,Json(serde_json::json!({"error":"synthetic private provider diagnostic"})));
        }
        (StatusCode::OK,Json(serde_json::json!({"model":"synthetic/reranker","results":docs.iter().enumerate().map(|(index,text)|serde_json::json!({"index":index,"relevance_score":if text.as_str().unwrap().contains("two service environments"){2.0}else{0.0}})).collect::<Vec<_>>()})))
    })).with_state(provider_state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let provider = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    let config = configured(&format!("http://{address}/v1/rerank"), directory.path());
    std::fs::create_dir_all(&config.data_dir).unwrap();
    let store = Store::open(&config.database_path()).unwrap();
    let embedder = DeterministicEmbedder::new(256);
    store.ensure_fingerprint(&embedder.fingerprint()).unwrap();
    let embedding = embedder
        .embed(&["deployment guidance".into()])
        .await
        .unwrap()
        .remove(0);
    for (id, project, source, content) in [
        (
            "lexical",
            "work",
            "notes",
            "deployment guidance deployment guidance",
        ),
        (
            "semantic",
            "work",
            "notes",
            "Use two service environments for releases.",
        ),
        (
            "other-project",
            "personal",
            "notes",
            "private project two service environments",
        ),
        (
            "other-source",
            "work",
            "messages",
            "private source two service environments",
        ),
    ] {
        store
            .upsert(
                &Document {
                    source: source.into(),
                    source_id: id.into(),
                    title: content.into(),
                    content: content.into(),
                    uri: Some(format!("https://example.invalid/{id}")),
                    updated_at: chrono::Utc::now(),
                    project: project.into(),
                    acl: vec![],
                    metadata: serde_json::json!({}),
                },
                &[(content.into(), embedding.clone())],
            )
            .unwrap();
    }
    let path = directory.path().join("config.toml");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    for fail in [false, true] {
        failed.store(fail, Ordering::SeqCst);
        for action in ["search", "context"] {
            let path = path.clone();
            let output = tokio::task::spawn_blocking(move || {
                Command::cargo_bin("cortana")
                    .unwrap()
                    .args(["--offline", "--config"])
                    .arg(path)
                    .args([
                        action,
                        "deployment guidance",
                        "--project",
                        "work",
                        "--source",
                        "notes",
                        "--limit",
                        "1",
                    ])
                    .env_remove("CORTANA_DESKTOP_PROCESS_GROUP")
                    .env("CORTANA_TEST_RERANKER_CREDENTIAL", "t".repeat(48))
                    .timeout(Duration::from_secs(5))
                    .output()
                    .unwrap()
            })
            .await
            .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                !String::from_utf8_lossy(&output.stderr)
                    .contains("synthetic private provider diagnostic")
            );
            assert!(!String::from_utf8_lossy(&output.stdout).contains(&"t".repeat(48)));
            assert!(!String::from_utf8_lossy(&output.stderr).contains(&"t".repeat(48)));
            let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let evidence = if action == "context" {
                assert_eq!(
                    value["retrieval_mode"],
                    if fail { "rerank-fallback" } else { "hybrid" }
                );
                assert_eq!(value["degradation"].is_object(), fail);
                &value["evidence"]
            } else {
                &value
            };
            assert_eq!(evidence.as_array().unwrap().len(), 1);
            assert_eq!(
                evidence[0]["source_id"],
                if fail { "lexical" } else { "semantic" }
            );
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), provider)
        .await
        .unwrap()
        .unwrap();
    let audit = store.audit_events(10).unwrap();
    assert!(
        audit
            .iter()
            .any(|row| row.action == "local-cli/context" && row.outcome == "degraded")
    );
}
