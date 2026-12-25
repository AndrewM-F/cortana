use std::collections::HashMap;
use std::{net::IpAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use reqwest::{Client, Url, redirect::Policy};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

const MAX_DOCUMENTS: usize = 128;
pub(crate) const MODEL_CANDIDATE_LIMIT: usize = 8;
const MODEL_TITLE_BYTES: usize = 128;
const MODEL_SNIPPET_BYTES: usize = 512;
const MODEL_RANK_OFFSET: usize = 4;
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_TOTAL_BYTES: usize = 512 * 1024;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct RerankedDocument {
    pub index: usize,
    pub score: f32,
}

#[async_trait]
pub trait Reranker: Send + Sync {
    async fn rerank(&self, query: &str, documents: &[String]) -> Result<Vec<RerankedDocument>>;
    fn fingerprint(&self) -> String;
}

pub struct LocalReranker {
    client: Client,
    endpoint: Url,
    protocol: RerankProtocol,
    model: String,
    fingerprint: String,
    token: String,
    timeout: Duration,
    concurrency: Semaphore,
}

#[derive(Deserialize)]
struct Response {
    model: String,
    results: Vec<Score>,
}

#[derive(Deserialize)]
struct Score {
    index: usize,
    relevance_score: f32,
}

enum RerankProtocol {
    LlamaCpp,
    Tei,
}

impl RerankProtocol {
    fn request_body(&self, query: &str, model: &str, documents: &[String]) -> serde_json::Value {
        match self {
            Self::LlamaCpp => serde_json::json!({
                "model": model, "query": query, "documents": documents, "top_n": documents.len(),
            }),
            Self::Tei => serde_json::json!({
                "query": query, "texts": documents, "return_text": false,
            }),
        }
    }

    fn decode_scores(&self, body: &[u8], model: &str) -> Result<Vec<RerankedDocument>> {
        match self {
            Self::LlamaCpp => {
                let response: Response = serde_json::from_slice(body)?;
                ensure!(
                    response.model == model,
                    "local reranker returned the wrong model"
                );
                Ok(response
                    .results
                    .into_iter()
                    .map(|score| RerankedDocument {
                        index: score.index,
                        score: score.relevance_score,
                    })
                    .collect())
            }
            Self::Tei => Ok(serde_json::from_slice(body)?),
        }
    }
}

pub fn configured_reranker(
    config: &crate::config::QueryConfig,
    api_key: Option<String>,
) -> Result<Option<Arc<dyn Reranker>>> {
    let Some(profile) = &config.local_reranker else {
        return Ok(None);
    };
    let client = LocalReranker::new(
        &profile.endpoint,
        &profile.model,
        &profile.revision,
        api_key.context("local reranker credential is not configured")?,
        Duration::from_secs(profile.request_timeout_seconds),
    )?;
    Ok(Some(Arc::new(client)))
}

pub fn configured_reranker_from_config(
    config: &crate::config::Config,
) -> Result<Option<Arc<dyn Reranker>>> {
    let api_key = config
        .query
        .local_reranker
        .as_ref()
        .map(|profile| {
            crate::auth::provider_secret(config, &profile.api_key_env)?.with_context(|| {
                format!(
                    "reranker credential reference {} is not configured",
                    profile.api_key_env
                )
            })
        })
        .transpose()?;
    configured_reranker(&config.query, api_key)
}

impl LocalReranker {
    pub fn new(
        endpoint: &str,
        model: &str,
        revision: &str,
        token: String,
        timeout: Duration,
    ) -> Result<Self> {
        let endpoint = Url::parse(endpoint)?;
        let address = endpoint
            .host_str()
            .unwrap_or_default()
            .trim_matches(['[', ']'])
            .parse::<IpAddr>();
        ensure!(
            endpoint.scheme() == "http"
                && address.is_ok_and(|ip| ip.is_loopback())
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && matches!(endpoint.path(), "/v1/rerank" | "/rerank")
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "local reranker requires an unambiguous loopback endpoint"
        );
        let protocol = if endpoint.path() == "/rerank" {
            RerankProtocol::Tei
        } else {
            RerankProtocol::LlamaCpp
        };
        ensure!(
            !model.trim().is_empty() && model.len() <= 256 && !model.chars().any(char::is_control),
            "local reranker model identity is invalid"
        );
        ensure!(
            [40, 64].contains(&revision.len())
                && revision
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "local reranker requires an immutable model revision"
        );
        ensure!(
            token.len() >= 43
                && token.len() <= 256
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "local reranker requires a strong private token"
        );
        ensure!(
            !timeout.is_zero() && timeout <= Duration::from_secs(5),
            "local reranker timeout exceeds the interactive budget"
        );
        let fingerprint = format!(
            "cortana.local-reranker.v2:{}",
            Sha256::digest(serde_json::to_vec(&(endpoint.as_str(), model, revision))?)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(timeout)
                .build()?,
            endpoint,
            protocol,
            model: model.into(),
            fingerprint,
            token,
            timeout,
            concurrency: Semaphore::new(1),
        })
    }

    async fn request(&self, query: &str, documents: &[String]) -> Result<Vec<RerankedDocument>> {
        let _permit = self.concurrency.acquire().await?;
        let body = serde_json::to_vec(&self.protocol.request_body(query, &self.model, documents))?;
        ensure!(
            body.len() <= MAX_REQUEST_BYTES,
            "local reranker request exceeds its limit"
        );
        let mut response = self
            .client
            .post(self.endpoint.clone())
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "local reranker response was not successful"
        );
        ensure!(
            !response
                .content_length()
                .is_some_and(|n| n > MAX_RESPONSE_BYTES as u64),
            "local reranker response exceeds its limit"
        );
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                body.len().saturating_add(chunk.len()) <= MAX_RESPONSE_BYTES,
                "local reranker response exceeds its limit"
            );
            body.extend_from_slice(&chunk);
        }
        let mut results = self.protocol.decode_scores(&body, &self.model)?;
        ensure!(
            results.len() == documents.len(),
            "local reranker returned the wrong result count"
        );
        let mut seen = [false; MAX_DOCUMENTS];
        for score in &results {
            ensure!(
                score.index < documents.len() && !seen[score.index] && score.score.is_finite(),
                "local reranker returned invalid scores or indices"
            );
            seen[score.index] = true;
        }
        results.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.index.cmp(&b.index))
        });
        Ok(results)
    }
}

#[async_trait]
impl Reranker for LocalReranker {
    async fn rerank(&self, query: &str, documents: &[String]) -> Result<Vec<RerankedDocument>> {
        ensure!(
            !query.trim().is_empty()
                && query.len() <= MAX_TEXT_BYTES
                && !documents.is_empty()
                && documents.len() <= MAX_DOCUMENTS,
            "local reranker input exceeds its limits"
        );
        ensure!(
            documents
                .iter()
                .all(|d| !d.is_empty() && d.len() <= MAX_TEXT_BYTES)
                && documents
                    .iter()
                    .fold(query.len(), |total, d| total.saturating_add(d.len()))
                    <= MAX_TOTAL_BYTES,
            "local reranker text exceeds its limits"
        );
        tokio::time::timeout(self.timeout, self.request(query, documents))
            .await
            .map_err(|_| anyhow::anyhow!("local reranker deadline reached"))?
    }

    fn fingerprint(&self) -> String {
        self.fingerprint.clone()
    }
}

/// Rerank the full window chosen by callers with an explicit evidence budget.
pub async fn rerank_evidence(
    reranker: &dyn Reranker,
    query: &str,
    evidence: &mut Vec<crate::model::Evidence>,
    limit: usize,
) -> Result<()> {
    if evidence.is_empty() || limit == 0 {
        evidence.truncate(limit);
        return Ok(());
    }
    ensure!(
        evidence.len() <= MAX_DOCUMENTS,
        "reranking candidate count exceeds its limit"
    );
    // A long code symbol or a full window of long passages can pass the
    // request limits. Rank the start of each instead of failing them all.
    let document_bytes =
        MAX_TEXT_BYTES.min(MAX_TOTAL_BYTES.saturating_sub(query.len()) / evidence.len());
    let documents = evidence
        .iter()
        .map(|item| text_prefix(&item.content, document_bytes).to_owned())
        .collect::<Vec<_>>();
    let ranked = validated_model_ranks(reranker, query, &documents).await?;
    reorder_evidence(evidence, ranked.into_iter().map(|item| item.index), limit);
    Ok(())
}

/// `passages` holds, by chunk ID, the text that matched. Evidence shows it with
/// the text around it, which the model would otherwise read first.
pub(crate) async fn rerank_interactive_evidence(
    reranker: &dyn Reranker,
    query: &str,
    passages: &HashMap<String, String>,
    evidence: &mut Vec<crate::model::Evidence>,
    limit: usize,
) -> Result<()> {
    if evidence.is_empty() || limit == 0 {
        evidence.truncate(limit);
        return Ok(());
    }
    let documents = evidence
        .iter()
        .take(MODEL_CANDIDATE_LIMIT)
        .map(|item| {
            let title = item.title.rsplit('/').next().unwrap_or(&item.title);
            let start = passages
                .get(&item.chunk_id)
                .filter(|_| item.metadata["code_evidence"].is_null())
                .and_then(|passage| item.content.find(passage.as_str()))
                .unwrap_or_default();
            format!(
                "{}\n{}",
                text_prefix(title, MODEL_TITLE_BYTES),
                text_prefix(&item.content[start..], MODEL_SNIPPET_BYTES)
            )
        })
        .collect::<Vec<_>>();
    let ranked = validated_model_ranks(reranker, query, &documents).await?;
    // Blend two ranks rather than comparing the independent score scales.
    // Candidates outside the model's window keep their original order.
    let mut positions = ranked
        .iter()
        .enumerate()
        .map(|(model_rank, candidate)| {
            let prior = 1.0 / (MODEL_RANK_OFFSET + candidate.index) as f64;
            let model = 1.0 / (MODEL_RANK_OFFSET + model_rank) as f64;
            (candidate.index, prior + model, model_rank)
        })
        .collect::<Vec<_>>();
    let verified_definition = |index: usize| {
        evidence[index].score >= crate::retrieval::EXACT_CODE_SCORE_BONUS
            && evidence[index].metadata["code_evidence"]["exact"].as_bool() == Some(true)
            && evidence[index].metadata["code_evidence"]["ambiguous"].as_bool() == Some(false)
    };
    positions.sort_by(|left, right| {
        verified_definition(right.0)
            .cmp(&verified_definition(left.0))
            .then_with(|| right.1.total_cmp(&left.1))
            .then_with(|| left.2.cmp(&right.2))
    });
    let order = positions
        .into_iter()
        .map(|(index, _, _)| index)
        .chain(documents.len()..evidence.len());
    reorder_evidence(evidence, order, limit);
    Ok(())
}

fn text_prefix(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

async fn validated_model_ranks(
    reranker: &dyn Reranker,
    query: &str,
    documents: &[String],
) -> Result<Vec<RerankedDocument>> {
    let mut ranked = reranker.rerank(query, documents).await?;
    ensure!(
        ranked.len() == documents.len(),
        "reranking result count is invalid"
    );
    let mut seen = [false; MAX_DOCUMENTS];
    for item in &ranked {
        ensure!(
            item.index < documents.len() && !seen[item.index] && item.score.is_finite(),
            "reranking indices or scores are invalid"
        );
        seen[item.index] = true;
    }
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.index.cmp(&b.index))
    });
    Ok(ranked)
}

fn reorder_evidence(
    evidence: &mut Vec<crate::model::Evidence>,
    order: impl IntoIterator<Item = usize>,
    limit: usize,
) {
    let mut original = std::mem::take(evidence)
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>();
    *evidence = order
        .into_iter()
        .take(limit)
        .filter_map(|index| original[index].take())
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::HeaderMap, routing::post};
    use serde_json::{Value, json};

    const TOKEN: &str = "synthetic_only_reranking_fixture_not_a_live_key_1234";
    const REVISION: &str = "1111111111111111111111111111111111111111";

    struct FixtureReranker;

    #[async_trait]
    impl Reranker for FixtureReranker {
        async fn rerank(
            &self,
            _query: &str,
            documents: &[String],
        ) -> Result<Vec<RerankedDocument>> {
            assert_eq!(documents.len(), 8);
            assert!(documents.iter().all(|text| text.len() <= 641));
            assert!(documents[0].starts_with("page-0.md\n"));
            Ok((0..documents.len())
                .rev()
                .map(|index| RerankedDocument {
                    index,
                    score: index as f32,
                })
                .collect())
        }

        fn fingerprint(&self) -> String {
            "fixture".into()
        }
    }

    #[tokio::test]
    async fn model_rank_is_fused_with_the_original_order_and_keeps_the_tail() {
        let content = "é".repeat(512);
        let mut evidence: Vec<_> = (0..10)
            .map(|index| crate::model::Evidence {
                chunk_id: index.to_string(),
                source: "fixture".into(),
                source_id: index.to_string(),
                title: format!("docs/page-{index}.md"),
                uri: None,
                content: content.clone(),
                score: 1.0,
                semantic_rank: None,
                lexical_rank: None,
                updated_at: chrono::Utc::now(),
                metadata: Value::Null,
            })
            .collect();
        let mut with_definition = evidence.clone();
        with_definition[1].score = crate::retrieval::EXACT_CODE_SCORE_BONUS;
        with_definition[1].metadata = json!({"code_evidence": {"exact": true, "ambiguous": false}});
        rerank_interactive_evidence(
            &FixtureReranker,
            "query",
            &HashMap::new(),
            &mut with_definition,
            10,
        )
        .await
        .unwrap();
        assert_eq!(with_definition[0].source_id, "1");
        rerank_interactive_evidence(
            &FixtureReranker,
            "query",
            &HashMap::new(),
            &mut evidence,
            10,
        )
        .await
        .unwrap();
        assert_eq!(evidence[0].source_id, "7");
        assert_eq!(evidence[1].source_id, "0");
        assert_eq!(evidence[8].source_id, "8");
        assert_eq!(evidence[9].source_id, "9");
        assert!(evidence.iter().all(|row| row.content == content));
    }

    #[test]
    fn tei_protocol_uses_texts_and_reads_native_ranks() {
        let texts = ["weak match".to_string(), "strong match".to_string()];
        let protocol = RerankProtocol::Tei;
        let body = protocol.request_body("release", "fixture", &texts);
        assert_eq!(
            body,
            json!({
                "query": "release", "texts": texts, "return_text": false,
            })
        );
        let ranks = protocol
            .decode_scores(
                br#"[{"index":1,"score":0.92},{"index":0,"score":0.12}]"#,
                "fixture",
            )
            .unwrap();
        assert_eq!(
            ranks[0],
            RerankedDocument {
                index: 1,
                score: 0.92
            }
        );
        assert!(
            protocol
                .decode_scores(
                    br#"{"model":"fixture","results":[{"index":0,"relevance_score":0.1}]}"#,
                    "fixture"
                )
                .is_err()
        );
    }

    struct Server(tokio::task::JoinHandle<()>);
    impl Drop for Server {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    #[tokio::test]
    async fn authenticated_model_response_reorders_by_complete_finite_scores() {
        let app = Router::new().route("/v1/rerank", post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
            assert_eq!(body, json!({"model":"synthetic/reranker", "query":"deployment", "documents":["orchard", "service rollout"], "top_n":2}));
            Json(json!({"model":"synthetic/reranker", "results":[{"index":0,"relevance_score":-2.0},{"index":1,"relevance_score":3.0}]}))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/rerank", listener.local_addr().unwrap());
        let _server = Server(tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }));
        let client = LocalReranker::new(
            &endpoint,
            "synthetic/reranker",
            REVISION,
            TOKEN.into(),
            Duration::from_secs(2),
        )
        .unwrap();
        let results = client
            .rerank("deployment", &["orchard".into(), "service rollout".into()])
            .await
            .unwrap();
        assert_eq!(
            results,
            [
                RerankedDocument {
                    index: 1,
                    score: 3.0
                },
                RerankedDocument {
                    index: 0,
                    score: -2.0
                }
            ]
        );
    }

    #[test]
    fn rejects_nonlocal_or_ambiguous_endpoints_before_sending_any_text() {
        for endpoint in [
            "https://example.invalid/v1/rerank",
            "http://localhost/v1/rerank",
            "http://127.0.0.1/admin",
            "http://user@127.0.0.1/v1/rerank",
            "http://127.0.0.1/v1/rerank?token=fixture",
        ] {
            assert!(
                LocalReranker::new(
                    endpoint,
                    "synthetic/reranker",
                    REVISION,
                    TOKEN.into(),
                    Duration::from_secs(2)
                )
                .is_err(),
                "{endpoint}"
            );
        }
    }

    async fn responder(body: Value) -> (LocalReranker, Server) {
        let app = Router::new().route(
            "/v1/rerank",
            post(move || {
                let body = body.clone();
                async move { Json(body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/rerank", listener.local_addr().unwrap());
        let server = Server(tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }));
        (
            LocalReranker::new(
                &endpoint,
                "synthetic/reranker",
                REVISION,
                TOKEN.into(),
                Duration::from_secs(2),
            )
            .unwrap(),
            server,
        )
    }

    #[tokio::test]
    async fn invalid_model_counts_indices_scores_and_oversized_responses_are_rejected() {
        for body in [
            json!({"model":"wrong", "results":[{"index":0,"relevance_score":1},{"index":1,"relevance_score":2}]}),
            json!({"model":"synthetic/reranker", "results":[]}),
            json!({"model":"synthetic/reranker", "results":[{"index":0,"relevance_score":1},{"index":0,"relevance_score":2}]}),
            json!({"model":"synthetic/reranker", "results":[{"index":0,"relevance_score":1},{"index":2,"relevance_score":2}]}),
            json!({"model":"synthetic/reranker", "results":[{"index":0,"relevance_score":1},{"index":1,"relevance_score":1e300}]}),
            json!({"model":"synthetic/reranker", "results":[{"index":false,"relevance_score":1},{"index":1,"relevance_score":2}]}),
            json!({"model":"synthetic/reranker", "padding":"x".repeat(MAX_RESPONSE_BYTES), "results":[{"index":0,"relevance_score":1},{"index":1,"relevance_score":2}]}),
        ] {
            let (client, _server) = responder(body).await;
            assert!(
                client
                    .rerank("query", &["one".into(), "two".into()])
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn rejects_unbounded_input_before_connecting() {
        let client = LocalReranker::new(
            "http://127.0.0.1:1/v1/rerank",
            "synthetic/reranker",
            REVISION,
            TOKEN.into(),
            Duration::from_secs(2),
        )
        .unwrap();
        for (query, documents) in [
            ("".into(), vec!["one".into()]),
            ("x".repeat(MAX_TEXT_BYTES + 1), vec!["one".into()]),
            ("query".into(), vec![]),
            ("query".into(), vec!["one".into(); MAX_DOCUMENTS + 1]),
            ("query".into(), vec!["".into()]),
            ("query".into(), vec!["x".repeat(MAX_TEXT_BYTES + 1)]),
            ("query".into(), vec!["x".repeat(MAX_TEXT_BYTES); 33]),
        ] {
            let error = client.rerank(&query, &documents).await.unwrap_err();
            assert!(error.to_string().contains("exceeds its limits"), "{error}");
        }
    }

    #[tokio::test]
    async fn json_escaping_cannot_exceed_the_runtime_request_limit() {
        let client = LocalReranker::new(
            "http://127.0.0.1:1/v1/rerank",
            "synthetic/reranker",
            REVISION,
            TOKEN.into(),
            Duration::from_secs(2),
        )
        .unwrap();
        let error = client
            .rerank("query", &vec!["\0".repeat(MAX_TEXT_BYTES); 31])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("request exceeds"), "{error}");
    }

    #[test]
    fn fingerprint_tracks_model_revision_and_never_contains_the_private_token() {
        let make = |revision| {
            LocalReranker::new(
                "http://127.0.0.1:8080/v1/rerank",
                "synthetic/reranker",
                revision,
                TOKEN.into(),
                Duration::from_secs(2),
            )
            .unwrap()
        };
        let one = make(REVISION).fingerprint();
        assert_eq!(one, make(REVISION).fingerprint());
        assert_ne!(one, make(&"2".repeat(40)).fingerprint());
        assert!(!one.contains(TOKEN));
    }

    #[tokio::test]
    async fn request_deadline_includes_waiting_for_the_runtime() {
        let app = Router::new().route("/v1/rerank", post(|| async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Json(json!({"model":"synthetic/reranker", "results":[{"index":0,"relevance_score":1}]}))
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/rerank", listener.local_addr().unwrap());
        let _server = Server(tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }));
        let client = LocalReranker::new(
            &endpoint,
            "synthetic/reranker",
            REVISION,
            TOKEN.into(),
            Duration::from_millis(50),
        )
        .unwrap();
        let started = std::time::Instant::now();
        assert!(client.rerank("query", &["document".into()]).await.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn redirects_never_receive_query_text_or_credentials() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let redirect = format!("{origin}/must-not-receive-request");
        let received = Arc::new(AtomicUsize::new(0));
        let observed = received.clone();
        let app = Router::new()
            .route("/v1/rerank", post(move || { let redirect = redirect.clone(); async move {
                (axum::http::StatusCode::TEMPORARY_REDIRECT, [("location", redirect)], Json(json!({"model":"synthetic/reranker", "results":[{"index":0,"relevance_score":1}]})))
            }}))
            .route("/must-not-receive-request", axum::routing::any(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                async { Json(json!({"model":"synthetic/reranker", "results":[{"index":0,"relevance_score":1}]})) }
            }));
        let _server = Server(tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }));
        let client = LocalReranker::new(
            &format!("{origin}/v1/rerank"),
            "synthetic/reranker",
            REVISION,
            TOKEN.into(),
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(
            client
                .rerank("private query", &["private document".into()])
                .await
                .is_err()
        );
        assert_eq!(received.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn configured_reranking_is_opt_in_and_never_stores_a_plaintext_credential() {
        let legacy: crate::config::QueryConfig = serde_json::from_value(json!({})).unwrap();
        assert!(configured_reranker(&legacy, None).unwrap().is_none());
        let config: crate::config::QueryConfig = serde_json::from_value(json!({
            "local_reranker": {"endpoint":"http://127.0.0.1:8081/v1/rerank", "model":"synthetic/reranker", "revision":REVISION, "api_key_env":"CORTANA_RERANKER_TOKEN"}
        })).unwrap();
        assert!(configured_reranker(&config, None).is_err());
        let client = configured_reranker(&config, Some(TOKEN.into()))
            .unwrap()
            .unwrap();
        assert!(!client.fingerprint().contains(TOKEN));
        let serialized = serde_json::to_string(&config).unwrap();
        assert!(serialized.contains("CORTANA_RERANKER_TOKEN"));
        assert!(!serialized.contains(TOKEN));
    }

    #[tokio::test]
    async fn oversized_evidence_is_shortened_instead_of_disabling_the_reranker() {
        let app = Router::new().route(
            "/rerank",
            post(|Json(body): Json<Value>| async move {
                let count = body["texts"].as_array().unwrap().len();
                Json(
                    (0..count)
                        .map(|index| json!({"index": index, "score": index as f32}))
                        .collect::<Vec<_>>(),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let reranker = LocalReranker::new(
            &format!("http://{address}/rerank"),
            "fixture",
            REVISION,
            TOKEN.into(),
            Duration::from_secs(5),
        )
        .unwrap();
        for (count, bytes) in [(2, MAX_TEXT_BYTES + 3), (50, MAX_TEXT_BYTES)] {
            let content = "é".repeat(bytes / 2);
            let mut evidence = (0..count)
                .map(|index| crate::model::Evidence {
                    chunk_id: index.to_string(),
                    source: "fixture".into(),
                    source_id: index.to_string(),
                    title: "Synthetic".into(),
                    uri: None,
                    content: content.clone(),
                    score: 1.0,
                    semantic_rank: None,
                    lexical_rank: None,
                    updated_at: chrono::Utc::now(),
                    metadata: Value::Null,
                })
                .collect::<Vec<_>>();
            rerank_evidence(&reranker, "query", &mut evidence, count)
                .await
                .unwrap();
            assert_eq!(evidence[0].source_id, (count - 1).to_string());
            assert!(evidence.iter().all(|row| row.content == content));
        }
    }
}
