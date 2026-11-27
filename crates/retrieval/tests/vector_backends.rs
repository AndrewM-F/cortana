//! Remote vector backends: parity with the local scan, incremental pushes,
//! and lexical fallback with the degraded flag when the backend is down.
//!
//! Vectorize runs against an in-process server speaking its REST API. The
//! pgvector test runs against a real PostgreSQL with pgvector when
//! `CORTANA_PGVECTOR_TEST_URL` names one, for example
//! `postgres://user@127.0.0.1:5432/postgres`; run it with
//! `cargo test -p cortana-retrieval --test vector_backends -- --ignored`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use chrono::{TimeZone, Utc};
use cortana_retrieval::embed::{DeterministicEmbedder, Embedder};
use cortana_retrieval::model::Document;
use cortana_retrieval::retrieval::{RetrievalMode, retrieve_scoped_with_status};
use cortana_retrieval::store::{RemoteVectorSearch, Store, remote_namespace};
use cortana_retrieval::vector_backends::{
    BlockingVectorSearch, PgVectorBackend, PushReport, VectorBackend, VectorizeBackend,
    push_vectors,
};
use serde_json::{Value, json};

const DIMENSION: usize = 32;

fn vectors(seed: u64, count: usize, topics: usize) -> Vec<Vec<f32>> {
    let mut state = seed;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    };
    let centres = (0..topics)
        .map(|_| (0..DIMENSION).map(|_| next()).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    (0..count)
        .map(|index| {
            centres[(index * 7) % topics]
                .iter()
                .map(|value| value + 0.4 * next())
                .collect()
        })
        .collect()
}

fn document(index: usize) -> Document {
    Document {
        source: "notes".into(),
        source_id: format!("doc-{index}"),
        title: format!("doc {index}"),
        content: format!("deploy runbook {index}"),
        uri: None,
        updated_at: Utc.timestamp_opt(1_700_000_000, 0).single().expect("time"),
        project: ["alpha", "beta"][index % 2].into(),
        acl: match index % 3 {
            0 => Vec::new(),
            1 => vec!["team-a".into()],
            _ => vec!["team-b".into()],
        },
        metadata: json!({}),
    }
}

/// 150 documents of two chunks over two projects and three ACLs.
fn corpus(directory: &tempfile::TempDir) -> (Store, Vec<Vec<f32>>) {
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let vectors = vectors(0xc0ffee, 300, 12);
    for (index, pair) in vectors.chunks(2).enumerate() {
        let chunks = pair
            .iter()
            .enumerate()
            .map(|(ordinal, vector)| (format!("deploy runbook {index} {ordinal}"), vector.clone()))
            .collect::<Vec<_>>();
        store.upsert(&document(index), &chunks).expect("upsert");
    }
    (store, vectors)
}

/// The remote search's top 10 against the local exact scan's, for every
/// principal and scope; returns the share of exact ids found.
fn top_ten_agreement(store: &Store, queries: &[Vec<f32>]) -> f64 {
    let principals: [&[String]; 3] = [&["*".into()], &["team-a".into()], &["team-b".into()]];
    let mut found = 0_usize;
    let mut wanted = 0_usize;
    for query in queries {
        for principal in principals {
            for project in [None, Some("alpha"), Some("beta")] {
                let remote = store
                    .semantic_ids_scoped(query, project, None, 10, principal)
                    .expect("remote search");
                let exact = store
                    .semantic_ids_exact_scoped(query, project, None, 10, principal)
                    .expect("exact search");
                let ids = remote.iter().map(|(id, _)| id).collect::<HashSet<_>>();
                wanted += exact.len();
                found += exact.iter().filter(|(id, _)| ids.contains(id)).count();
                // Every remote hit is in scope and visible, with its exact score.
                let visible = store
                    .semantic_ids_exact_scoped(query, project, None, 1_000, principal)
                    .expect("everything visible")
                    .into_iter()
                    .collect::<HashMap<_, _>>();
                for (id, score) in &remote {
                    assert_eq!(
                        visible.get(id),
                        Some(score),
                        "{id} {principal:?} {project:?}"
                    );
                }
            }
        }
    }
    found as f64 / wanted as f64
}

/// Remove doc-0 (project alpha) as a complete sync that no longer lists it.
fn delete_doc_zero(store: &Store) {
    let seen = (2..150)
        .step_by(2)
        .map(|index| format!("doc-{index}"))
        .collect::<Vec<_>>();
    assert_eq!(
        store.reconcile("notes", "alpha", &seen).expect("reconcile"),
        1
    );
}

// --- A Vectorize REST API stand-in ---------------------------------------------

#[derive(Default)]
struct FakeVectorize {
    vectors: HashMap<String, (String, Vec<f32>)>,
    down: bool,
    requests: Vec<String>,
}

type Shared = Arc<Mutex<FakeVectorize>>;

fn envelope(result: Value) -> (StatusCode, String) {
    (
        StatusCode::OK,
        json!({"success": true, "errors": [], "messages": [], "result": result}).to_string(),
    )
}

fn check(state: &Shared, headers: &HeaderMap, operation: &str) -> Option<(StatusCode, String)> {
    let mut state = state.lock().unwrap();
    state.requests.push(operation.into());
    if headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        != Some("Bearer test-token")
    {
        return Some((StatusCode::UNAUTHORIZED, "{}".into()));
    }
    state.down.then(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"success": false, "errors": [{"code": 1, "message": "outage"}]}).to_string(),
        )
    })
}

async fn upsert(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    if let Some(error) = check(&state, &headers, "upsert") {
        return error;
    }
    assert_eq!(headers["content-type"], "application/x-ndjson");
    let mut state = state.lock().unwrap();
    for line in std::str::from_utf8(&body).unwrap().lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        let id = record["id"].as_str().unwrap().to_owned();
        assert!(id.len() <= 64, "Vectorize ids are at most 64 bytes");
        assert_eq!(
            record.as_object().unwrap().len(),
            3,
            "only id, values and namespace"
        );
        let values = record["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_f64().unwrap() as f32)
            .collect();
        state.vectors.insert(
            id,
            (record["namespace"].as_str().unwrap().to_owned(), values),
        );
    }
    envelope(json!({"mutationId": "m1"}))
}

async fn delete(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    if let Some(error) = check(&state, &headers, "delete") {
        return error;
    }
    let request: Value = serde_json::from_slice(&body).unwrap();
    let mut state = state.lock().unwrap();
    for id in request["ids"].as_array().unwrap() {
        state.vectors.remove(id.as_str().unwrap());
    }
    envelope(json!({"mutationId": "m2"}))
}

async fn query(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    if let Some(error) = check(&state, &headers, "query") {
        return error;
    }
    let request: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(request["returnValues"], false);
    assert_eq!(request["returnMetadata"], "none");
    let top_k = request["topK"].as_u64().unwrap() as usize;
    assert!(top_k <= 100);
    let namespace = request["namespace"].as_str().unwrap();
    let query = request["vector"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_f64().unwrap() as f32)
        .collect::<Vec<_>>();
    let cosine = |vector: &[f32]| {
        let dot = vector.iter().zip(&query).map(|(a, b)| a * b).sum::<f32>();
        let norm = |values: &[f32]| values.iter().map(|v| v * v).sum::<f32>().sqrt();
        dot / (norm(vector) * norm(&query))
    };
    let state = state.lock().unwrap();
    let mut scored = state
        .vectors
        .iter()
        .filter(|(_, (space, _))| space == namespace)
        .map(|(id, (_, vector))| (cosine(vector), id.clone()))
        .collect::<Vec<_>>();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let matches = scored
        .into_iter()
        .take(top_k)
        .map(|(score, id)| json!({"id": id, "score": score}))
        .collect::<Vec<_>>();
    envelope(json!({"count": matches.len(), "matches": matches}))
}

async fn fake_vectorize() -> (Shared, String) {
    let state = Shared::default();
    let base = "/client/v4/accounts/acct/vectorize/v2/indexes/notes";
    let app = Router::new()
        .route(&format!("{base}/upsert"), post(upsert))
        .route(&format!("{base}/delete_by_ids"), post(delete))
        .route(&format!("{base}/query"), post(query))
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (state, format!("http://{address}/client/v4"))
}

fn vectorize(api_base: &str) -> Arc<dyn VectorBackend> {
    Arc::new(
        VectorizeBackend::new(
            api_base,
            "acct",
            "notes",
            "test-token",
            Duration::from_secs(5),
        )
        .expect("Vectorize backend"),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vectorize_matches_the_local_scan_and_pushes_incrementally() {
    let directory = tempfile::tempdir().unwrap();
    let (store, vectors) = corpus(&directory);
    let (state, api_base) = fake_vectorize().await;
    let backend = vectorize(&api_base);

    let report = push_vectors(&store, backend.as_ref()).await.expect("push");
    assert_eq!(
        report,
        PushReport {
            upserted: 300,
            deleted: 0,
            unchanged: 0
        }
    );
    {
        let state = state.lock().unwrap();
        let namespaces = state
            .vectors
            .values()
            .map(|(namespace, _)| namespace.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(
            namespaces,
            HashSet::from(["alpha", "beta"]),
            "a namespace per project"
        );
    }
    store
        .configure_remote_vectors(Some(Arc::new(
            BlockingVectorSearch::new(Arc::clone(&backend), Duration::from_secs(5)).unwrap(),
        )))
        .unwrap();
    let queries = vectors.iter().step_by(37).cloned().collect::<Vec<_>>();
    let store_for_search = store.clone();
    let agreement =
        tokio::task::spawn_blocking(move || top_ten_agreement(&store_for_search, &queries))
            .await
            .unwrap();
    assert!(agreement >= 0.95, "top-10 agreement {agreement:.3}");

    // Nothing changed: nothing is sent. One document gone, one moved to
    // another project: their remote copies follow.
    assert_eq!(
        push_vectors(&store, backend.as_ref()).await.unwrap(),
        PushReport {
            upserted: 0,
            deleted: 0,
            unchanged: 300
        }
    );
    delete_doc_zero(&store);
    let mut moved = document(1);
    moved.project = "gamma".into();
    store
        .upsert(
            &moved,
            &[
                ("moved 0".into(), vectors[2].clone()),
                ("moved 1".into(), vectors[3].clone()),
            ],
        )
        .expect("move");
    let report = push_vectors(&store, backend.as_ref()).await.unwrap();
    assert_eq!(
        report.deleted,
        2 + 2,
        "the deleted document and the moved one's old copies"
    );
    assert_eq!(report.upserted, 2);
    let state_snapshot = state.lock().unwrap().vectors.len();
    assert_eq!(state_snapshot, 298);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outage_falls_back_to_lexical_with_the_degraded_flag() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(DIMENSION));
    let texts = [
        "deploy the kernel",
        "rotate the certificate",
        "deploy runbook",
    ];
    for (index, text) in texts.iter().enumerate() {
        let mut document = document(index);
        document.acl = Vec::new();
        document.content = (*text).into();
        let vector = embedder.embed(&[(*text).into()]).await.unwrap().remove(0);
        store
            .upsert(&document, &[((*text).into(), vector)])
            .expect("upsert");
    }
    let (state, api_base) = fake_vectorize().await;
    let backend = vectorize(&api_base);
    push_vectors(&store, backend.as_ref()).await.unwrap();
    store
        .configure_remote_vectors(Some(Arc::new(
            BlockingVectorSearch::new(backend, Duration::from_secs(5)).unwrap(),
        )))
        .unwrap();
    let principal = ["*".to_string()];
    let healthy =
        retrieve_scoped_with_status(&store, &embedder, "deploy", None, None, 5, &principal)
            .await
            .unwrap();
    assert_eq!(healthy.mode, RetrievalMode::Hybrid);
    assert!(
        state
            .lock()
            .unwrap()
            .requests
            .contains(&"query".to_string())
    );

    state.lock().unwrap().down = true;
    let degraded =
        retrieve_scoped_with_status(&store, &embedder, "deploy", None, None, 5, &principal)
            .await
            .unwrap();
    assert_eq!(degraded.mode, RetrievalMode::LexicalFallback);
    assert!(degraded.degraded());
    assert!(
        !degraded.evidence.is_empty(),
        "lexical results still answer the query"
    );
}

#[test]
fn namespaces_are_safe_names() {
    assert_eq!(remote_namespace("alpha"), "alpha");
    let odd = remote_namespace("Team Space / Ünïcode");
    assert!(odd.starts_with("p-") && odd.len() == 34);
    assert_eq!(odd, remote_namespace("Team Space / Ünïcode"));
}

#[test]
fn a_search_through_an_unreachable_backend_fails_instead_of_scanning_locally() {
    struct Down;
    impl RemoteVectorSearch for Down {
        fn backend(&self) -> &str {
            "vectorize"
        }
        fn max_top_k(&self) -> usize {
            100
        }
        fn query(&self, _: &str, _: &[f32], _: usize) -> anyhow::Result<Vec<String>> {
            anyhow::bail!("down")
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let (store, vectors) = corpus(&directory);
    store
        .configure_remote_vectors(Some(Arc::new(Down)))
        .unwrap();
    assert!(
        store
            .semantic_ids_scoped(&vectors[0], None, None, 10, &["*".into()])
            .is_err()
    );
    store.configure_remote_vectors(None).unwrap();
    assert_eq!(
        store
            .semantic_ids_scoped(&vectors[0], None, None, 10, &["*".into()])
            .unwrap()
            .len(),
        10
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs PostgreSQL with pgvector in CORTANA_PGVECTOR_TEST_URL"]
async fn pgvector_matches_the_local_scan_after_migrating_sqlite_vectors() {
    let url = std::env::var("CORTANA_PGVECTOR_TEST_URL").expect("CORTANA_PGVECTOR_TEST_URL");
    let table = format!("cortana_test_{}", std::process::id());
    let directory = tempfile::tempdir().unwrap();
    let (store, vectors) = corpus(&directory);
    let backend: Arc<dyn VectorBackend> = Arc::new(
        PgVectorBackend::connect(&url, &table, DIMENSION, Duration::from_secs(10))
            .await
            .expect("connect to pgvector"),
    );
    let report = push_vectors(&store, backend.as_ref())
        .await
        .expect("migrate");
    assert_eq!(report.upserted, 300);
    store
        .configure_remote_vectors(Some(Arc::new(
            BlockingVectorSearch::new(Arc::clone(&backend), Duration::from_secs(10)).unwrap(),
        )))
        .unwrap();
    let queries = vectors.iter().step_by(37).cloned().collect::<Vec<_>>();
    let store_for_search = store.clone();
    let agreement =
        tokio::task::spawn_blocking(move || top_ten_agreement(&store_for_search, &queries))
            .await
            .unwrap();
    // pgvector scans exactly: the top 10 match the local scan.
    assert_eq!(agreement, 1.0);
    delete_doc_zero(&store);
    let report = push_vectors(&store, backend.as_ref()).await.unwrap();
    assert_eq!((report.deleted, report.upserted), (2, 0));
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let remaining: i64 = client
        .query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(remaining, 298);
    client
        .batch_execute(&format!("DROP TABLE {table}"))
        .await
        .unwrap();
}
