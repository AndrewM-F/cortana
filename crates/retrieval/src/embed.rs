use std::collections::HashMap;
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_util::future::join_all;
use httpdate::parse_http_date;
use reqwest::{Client, StatusCode, header::RETRY_AFTER, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::config::{EmbeddingConfig, provider_client_builder, validate_provider_base_url};
use crate::store::Store;

const MAX_EMBEDDING_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_RETRY_AFTER_DELAY: Duration = Duration::from_secs(30);

#[async_trait]
pub trait Embedder: Send + Sync {
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>>;
    fn fingerprint(&self) -> String;
    /// The expected output dimension, when the implementation has one.
    ///
    /// Unknown dimensions remain supported for custom embedders; their cache entries are
    /// checked for nonempty finite values, but their length is not inferred from the fingerprint.
    fn expected_dimension(&self) -> Option<usize> {
        None
    }

    fn request_concurrency(&self) -> usize {
        1
    }

    async fn probe(&self) -> Result<()> {
        validate_expected_dimension(self.expected_dimension())?;
        let vectors = self.embed(&["__cortana_probe__".into()]).await?;
        validate_embedding_batch(&vectors, 1, self.expected_dimension(), "probe")?;
        Ok(())
    }
}

fn validate_expected_dimension(expected_dimension: Option<usize>) -> Result<()> {
    anyhow::ensure!(
        expected_dimension != Some(0),
        "embedder declared an invalid zero dimension"
    );
    Ok(())
}

fn validate_embedding_batch(
    vectors: &[Vec<f32>],
    expected_count: usize,
    expected_dimension: Option<usize>,
    source: &str,
) -> Result<()> {
    validate_expected_dimension(expected_dimension)?;
    anyhow::ensure!(
        vectors.len() == expected_count,
        "embedding {source} returned an unexpected vector count"
    );
    for vector in vectors {
        anyhow::ensure!(
            !vector.is_empty(),
            "embedding {source} returned an empty vector"
        );
        if let Some(dimension) = expected_dimension {
            anyhow::ensure!(
                vector.len() == dimension,
                "embedding {source} returned dimension {}, expected {dimension}",
                vector.len()
            );
        }
        anyhow::ensure!(
            vector.iter().all(|value| value.is_finite()),
            "embedding {source} returned a non-finite vector"
        );
    }
    Ok(())
}

pub struct CachedEmbedder {
    inner: Arc<dyn Embedder>,
    store: Store,
    max_entries: usize,
    inflight: Arc<SyncMutex<HashMap<String, Arc<InflightEntry>>>>,
    /// Rows written since the last LRU prune; see [`CachedEmbedder::store_vectors`].
    unpruned: Arc<std::sync::atomic::AtomicUsize>,
}

struct InflightEntry {
    ready: watch::Sender<bool>,
}

struct InflightLeader {
    key: String,
    entry: Arc<InflightEntry>,
    registry: Arc<SyncMutex<HashMap<String, Arc<InflightEntry>>>>,
}

impl Drop for InflightLeader {
    fn drop(&mut self) {
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if registry
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.entry))
        {
            registry.remove(&self.key);
            self.entry.ready.send_replace(true);
        }
    }
}

enum InflightRegistration {
    Leader(InflightLeader),
    Waiter(watch::Receiver<bool>),
}

/// New cache rows allowed between LRU prunes: a 250k-row cache prunes every
/// 256 inserts (overshooting its bound by at most that), a tiny cache every
/// insert.
fn prune_interval(max_entries: usize) -> usize {
    (max_entries / 1024).clamp(1, 256)
}

fn acquire_inflight(
    registry: &Arc<SyncMutex<HashMap<String, Arc<InflightEntry>>>>,
    key: String,
) -> InflightRegistration {
    let mut entries = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entry) = entries.get(&key) {
        return InflightRegistration::Waiter(entry.ready.subscribe());
    }

    let (ready, receiver) = watch::channel(false);
    drop(receiver);
    let entry = Arc::new(InflightEntry { ready });
    entries.insert(key.clone(), entry.clone());
    InflightRegistration::Leader(InflightLeader {
        key,
        entry,
        registry: registry.clone(),
    })
}

impl CachedEmbedder {
    pub fn new(store: Store, inner: Arc<dyn Embedder>) -> Self {
        Self::with_limit(store, inner, 250_000)
    }

    pub fn with_limit(store: Store, inner: Arc<dyn Embedder>, max_entries: usize) -> Self {
        Self {
            inner,
            store,
            max_entries,
            inflight: Arc::new(SyncMutex::new(HashMap::new())),
            unpruned: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// Look texts up in the cache on the blocking pool: these are synchronous
    /// SQLite reads and must not stall the async worker serving the query.
    async fn cached_vectors(
        &self,
        fingerprint: &str,
        texts: Vec<String>,
        expected_dimension: Option<usize>,
    ) -> Result<Vec<Option<Vec<f32>>>> {
        let store = self.store.clone();
        let fingerprint = fingerprint.to_string();
        crate::retrieval::run_blocking(move || {
            texts
                .iter()
                .map(|text| {
                    store.cached_embedding_with_dimension(&fingerprint, text, expected_dimension)
                })
                .collect()
        })
        .await
    }

    /// Cache a provider batch on the blocking pool and return the vectors the
    /// cache selected, or `None` when they could not be cached: another writer
    /// held SQLite's lock, or the write failed (a full disk). The provider's
    /// vectors are good either way, so neither is an error. The LRU bound is enforced every `prune_interval` new rows rather than after
    /// every miss: each prune counts the whole cache table.
    async fn store_vectors(
        &self,
        fingerprint: &str,
        pairs: Vec<(String, Vec<f32>)>,
        expected_dimension: Option<usize>,
    ) -> Option<Vec<Vec<f32>>> {
        let store = self.store.clone();
        let fingerprint = fingerprint.to_string();
        let max_entries = self.max_entries;
        let unpruned = self.unpruned.clone();
        let stored = crate::retrieval::run_blocking(move || {
            let input = pairs
                .iter()
                .map(|(text, vector)| (text.as_str(), vector.as_slice()))
                .collect::<Vec<_>>();
            let selected = store.cache_embeddings_if_available_with_dimension(
                &fingerprint,
                &input,
                expected_dimension,
            )?;
            if selected.is_some() {
                let written = unpruned.fetch_add(pairs.len(), std::sync::atomic::Ordering::Relaxed)
                    + pairs.len();
                if written >= prune_interval(max_entries) {
                    unpruned.store(0, std::sync::atomic::Ordering::Relaxed);
                    store.prune_embedding_cache(max_entries)?;
                }
            }
            Ok(selected)
        })
        .await;
        match stored {
            Ok(Some(selected)) => Some(selected),
            Ok(None) => {
                tracing::warn!(
                    "embedding cache write skipped because another index writer is active"
                );
                None
            }
            Err(error) => {
                tracing::warn!(%error, "embedding cache write failed; using uncached vectors");
                None
            }
        }
    }

    async fn embed_single_cached(&self, text: &str) -> Result<Vec<f32>> {
        let expected_dimension = self.expected_dimension();
        validate_expected_dimension(expected_dimension)?;
        let fingerprint = self.fingerprint();
        let key = format!("{fingerprint}\u{0}{text}");
        loop {
            if let Some(vector) = self
                .cached_vectors(&fingerprint, vec![text.to_string()], expected_dimension)
                .await?
                .pop()
                .flatten()
            {
                return Ok(vector);
            }

            let leader = match acquire_inflight(&self.inflight, key.clone()) {
                InflightRegistration::Leader(leader) => leader,
                InflightRegistration::Waiter(mut ready) => {
                    let _ = ready.wait_for(|value| *value).await;
                    continue;
                }
            };

            let result = async {
                let vectors = self.inner.embed(&[text.to_string()]).await?;
                validate_embedding_batch(&vectors, 1, expected_dimension, "provider")?;
                let mut vector = vectors.into_iter().next().context("validated vector")?;
                if self.max_entries > 0
                    && let Some(mut selected) = self
                        .store_vectors(
                            &fingerprint,
                            vec![(text.to_string(), vector.clone())],
                            expected_dimension,
                        )
                        .await
                {
                    vector = selected.pop().context("cache write returned no vector")?;
                }
                Ok(vector)
            }
            .await;

            drop(leader);
            return result;
        }
    }

    async fn embed_batch_cached(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        let expected_dimension = self.expected_dimension();
        validate_expected_dimension(expected_dimension)?;
        let fingerprint = self.fingerprint();
        let mut resolved = HashMap::<String, Vec<f32>>::new();
        let mut output = vec![None; input.len()];

        loop {
            let mut missing = HashMap::<String, Vec<usize>>::new();
            let lookups = input
                .iter()
                .filter(|text| !resolved.contains_key(*text))
                .cloned()
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let looked_up = lookups
                .clone()
                .into_iter()
                .zip(
                    self.cached_vectors(&fingerprint, lookups, expected_dimension)
                        .await?,
                )
                .collect::<HashMap<_, _>>();
            for (index, text) in input.iter().enumerate() {
                let vector = match resolved.get(text) {
                    Some(vector) => Some(vector.clone()),
                    None => looked_up.get(text).cloned().flatten(),
                };
                if let Some(vector) = vector {
                    output[index] = Some(vector);
                } else {
                    missing.entry(text.clone()).or_default().push(index);
                }
            }
            if missing.is_empty() {
                return output
                    .into_iter()
                    .map(|vector| vector.context("embedding cache left a missing vector"))
                    .collect();
            }

            let mut leaders = Vec::<(String, InflightLeader)>::new();
            let mut waiters = Vec::<watch::Receiver<bool>>::new();
            for text in missing.keys() {
                let key = format!("{fingerprint}\u{0}{text}");
                match acquire_inflight(&self.inflight, key) {
                    InflightRegistration::Leader(leader) => {
                        leaders.push((text.clone(), leader));
                    }
                    InflightRegistration::Waiter(waiter) => waiters.push(waiter),
                }
            }

            let waiting = async {
                join_all(waiters.into_iter().map(|mut receiver| async move {
                    let _ = receiver.wait_for(|value| *value).await;
                }))
                .await;
                Ok::<(), anyhow::Error>(())
            };
            if leaders.is_empty() {
                waiting.await?;
                continue;
            }

            let leader_texts = leaders
                .iter()
                .map(|(text, _)| text.clone())
                .collect::<Vec<_>>();
            let leader_result = async {
                let result: Result<Vec<(String, Vec<f32>)>> =
                    match self.inner.embed(&leader_texts).await {
                        Ok(vectors) => {
                            validate_embedding_batch(
                                &vectors,
                                leader_texts.len(),
                                expected_dimension,
                                "provider",
                            )?;
                            let mut pairs = leader_texts
                                .iter()
                                .cloned()
                                .zip(vectors)
                                .collect::<Vec<_>>();
                            if self.max_entries > 0
                                && let Some(selected) = self
                                    .store_vectors(&fingerprint, pairs.clone(), expected_dimension)
                                    .await
                            {
                                for ((_, vector), cached) in pairs.iter_mut().zip(selected) {
                                    *vector = cached;
                                }
                            }
                            Ok(pairs)
                        }
                        Err(error) => Err(error),
                    };
                result
            };
            let finish_leaders = async {
                let result = leader_result.await;
                drop(leaders);
                result
            };
            let (_waited, result) = tokio::try_join!(waiting, finish_leaders)?;
            for (text, vector) in result {
                resolved.insert(text, vector);
            }
        }
    }
}

#[async_trait]
impl Embedder for CachedEmbedder {
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        if input.len() == 1 {
            return Ok(vec![self.embed_single_cached(&input[0]).await?]);
        }
        self.embed_batch_cached(input).await
    }

    fn fingerprint(&self) -> String {
        self.inner.fingerprint()
    }

    fn expected_dimension(&self) -> Option<usize> {
        self.inner.expected_dimension()
    }

    fn request_concurrency(&self) -> usize {
        self.inner.request_concurrency()
    }

    /// Delegate the provider's health check. The default `Embedder::probe` validates a sample
    /// vector; custom overrides define their own probe behavior and do not expose vectors here.
    async fn probe(&self) -> Result<()> {
        validate_expected_dimension(self.expected_dimension())?;
        self.inner.probe().await?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct OpenAiEmbedder {
    /// Built on the first request: building a client loads the TLS roots,
    /// which every CLI start paid even for commands that never embed.
    /// Clones share it.
    client: Arc<std::sync::OnceLock<Client>>,
    config: EmbeddingConfig,
    api_key: Option<String>,
}

impl OpenAiEmbedder {
    /// Encode the configured generation without credentials or provider I/O.
    pub fn fingerprint_for_config(config: &EmbeddingConfig) -> String {
        format!(
            "openai:{}:{}:{}",
            config.base_url.trim_end_matches('/'),
            config.model,
            config.dimension
        )
    }

    pub fn new(config: EmbeddingConfig, api_key: Option<String>) -> Result<Self> {
        validate_provider_base_url("embedding", &config.base_url)?;
        Ok(Self {
            client: Arc::new(std::sync::OnceLock::new()),
            config,
            api_key,
        })
    }

    fn client(&self) -> Result<&Client> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let client = provider_client_builder(&self.config.base_url)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(
                self.config.request_timeout_seconds.max(1),
            ))
            .redirect(Policy::none())
            .build()?;
        // A concurrent first request may have won; either client is equal.
        Ok(self.client.get_or_init(|| client))
    }
}

#[derive(Serialize)]
struct EmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Deserialize)]
struct EmbedResponse {
    data: Vec<EmbedItem>,
}

#[derive(Deserialize)]
struct EmbedItem {
    index: Option<usize>,
    embedding: Vec<f32>,
}

#[async_trait]
impl Embedder for OpenAiEmbedder {
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        let url = format!("{}/embeddings", self.config.base_url.trim_end_matches('/'));
        let client = self.client()?;
        let mut body = None;
        for attempt in 0..8 {
            let mut request = client.post(&url).json(&EmbedRequest {
                model: &self.config.model,
                input,
            });
            if let Some(key) = &self.api_key {
                request = request.bearer_auth(key);
            }
            match request.send().await {
                Ok(candidate) if is_retryable(candidate.status()) && attempt < 7 => {
                    let delay = match retry_decision(&candidate, attempt) {
                        RetryDecision::Retry(delay) => delay,
                        RetryDecision::ExceedsBudget => {
                            tracing::warn!(
                                status = %candidate.status(),
                                attempt = attempt + 1,
                                "embedding provider retry delay exceeds the per-retry budget"
                            );
                            candidate.error_for_status()?;
                            bail!("embedding provider retry delay exceeds the per-retry budget");
                        }
                    };
                    tracing::warn!(
                        status = %candidate.status(),
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis(),
                        "embedding provider asked Cortana to retry"
                    );
                    tokio::time::sleep(delay).await;
                }
                Ok(candidate) => {
                    match read_embedding_body(candidate.error_for_status()?).await? {
                        Ok(bytes) => {
                            body = Some(bytes);
                            break;
                        }
                        // The connection dropped after the headers: the same
                        // transport failure as below, just later.
                        Err(_) if attempt < 7 => {
                            let delay = exponential_delay(attempt);
                            tracing::warn!(
                                attempt = attempt + 1,
                                delay_ms = delay.as_millis(),
                                "embedding provider response was cut off; retrying"
                            );
                            tokio::time::sleep(delay).await;
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                // A provider can close an HTTP/2 or keep-alive connection after
                // accepting the request but before completing its response. Reqwest
                // reports that as a request error rather than a connect error. An
                // embedding POST is idempotent, so retry this bounded transport
                // failure just like connect/timeout errors instead of aborting a
                // long source run on one dropped router connection.
                Err(error)
                    if (error.is_connect() || error.is_timeout() || error.is_request())
                        && attempt < 7 =>
                {
                    let delay = exponential_delay(attempt);
                    tracing::warn!(
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis(),
                        "embedding provider connection failed; retrying"
                    );
                    tokio::time::sleep(delay).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
        let body =
            body.context("embedding provider did not return a response after bounded retries")?;
        let mut vectors = serde_json::from_slice::<EmbedResponse>(&body)?.data;
        // Each item names the input it belongs to; the list may arrive in
        // another order. Servers that do not number their items keep theirs.
        let numbered = vectors
            .iter()
            .filter_map(|item| item.index)
            .filter(|index| *index < vectors.len())
            .collect::<std::collections::HashSet<_>>();
        if numbered.len() == vectors.len() {
            vectors.sort_by_key(|item| item.index);
        }
        if vectors.len() != input.len()
            || vectors
                .iter()
                .any(|item| item.embedding.len() != self.config.dimension)
        {
            bail!("embedding response count or dimension mismatch");
        }
        let vectors = vectors
            .into_iter()
            .map(|item| item.embedding)
            .collect::<Vec<_>>();
        validate_embedding_batch(
            &vectors,
            input.len(),
            Some(self.config.dimension),
            "provider",
        )?;
        Ok(vectors)
    }

    fn fingerprint(&self) -> String {
        Self::fingerprint_for_config(&self.config)
    }

    fn expected_dimension(&self) -> Option<usize> {
        Some(self.config.dimension)
    }

    fn request_concurrency(&self) -> usize {
        self.config.request_concurrency.max(1)
    }
}

/// Read a bounded response body. The inner error is a transport failure the
/// caller may retry; the outer one is final.
async fn read_embedding_body(
    mut response: reqwest::Response,
) -> Result<std::result::Result<Vec<u8>, reqwest::Error>> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_EMBEDDING_RESPONSE_BYTES as u64)
    {
        bail!(
            "embedding provider response exceeded the {MAX_EMBEDDING_RESPONSE_BYTES} byte safety limit"
        );
    }
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len().saturating_add(chunk.len()) > MAX_EMBEDDING_RESPONSE_BYTES {
                    bail!(
                        "embedding provider response exceeded the {MAX_EMBEDDING_RESPONSE_BYTES} byte safety limit"
                    );
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(Ok(body)),
            Err(error) => return Ok(Err(error)),
        }
    }
}

fn is_retryable(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || matches!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT
        )
}

#[derive(Debug, Eq, PartialEq)]
enum RetryDecision {
    Retry(Duration),
    ExceedsBudget,
}

fn retry_decision(response: &reqwest::Response, attempt: usize) -> RetryDecision {
    retry_decision_from_header(
        response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok()),
        attempt,
        SystemTime::now(),
    )
}

fn retry_decision_from_header(
    value: Option<&str>,
    attempt: usize,
    now: SystemTime,
) -> RetryDecision {
    let Some(value) = value else {
        return RetryDecision::Retry(exponential_delay(attempt));
    };

    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return match value.parse::<u64>() {
            Ok(seconds) if seconds <= MAX_RETRY_AFTER_DELAY.as_secs() => {
                RetryDecision::Retry(Duration::from_secs(seconds))
            }
            Ok(_) | Err(_) => RetryDecision::ExceedsBudget,
        };
    }

    if let Ok(seconds) = value.parse::<f64>() {
        if seconds.is_infinite() {
            if value.bytes().any(|byte| byte.is_ascii_digit()) {
                return if seconds.is_sign_positive() {
                    RetryDecision::ExceedsBudget
                } else {
                    RetryDecision::Retry(Duration::ZERO)
                };
            }
            return RetryDecision::Retry(exponential_delay(attempt));
        }
        if seconds.is_nan() {
            return RetryDecision::Retry(exponential_delay(attempt));
        }
        if seconds > MAX_RETRY_AFTER_DELAY.as_secs_f64() {
            return RetryDecision::ExceedsBudget;
        }
        return RetryDecision::Retry(Duration::from_secs_f64(seconds.max(0.0)));
    }

    if let Ok(retry_at) = parse_http_date(value) {
        let delay = retry_at.duration_since(now).unwrap_or_default();
        return if delay > MAX_RETRY_AFTER_DELAY {
            RetryDecision::ExceedsBudget
        } else {
            RetryDecision::Retry(delay)
        };
    }

    RetryDecision::Retry(exponential_delay(attempt))
}

fn exponential_delay(attempt: usize) -> Duration {
    Duration::from_secs(1_u64 << attempt.min(5))
}

#[derive(Clone)]
pub struct DeterministicEmbedder {
    dimension: usize,
}

impl DeterministicEmbedder {
    pub fn new(dimension: usize) -> Self {
        Self { dimension }
    }
}

#[async_trait]
impl Embedder for DeterministicEmbedder {
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
        validate_expected_dimension(Some(self.dimension))?;
        let vectors = input
            .iter()
            .map(|text| {
                let mut values = vec![0.0; self.dimension];
                for token in text.split_whitespace() {
                    let digest = Sha256::digest(token.to_lowercase().as_bytes());
                    let index =
                        u16::from_le_bytes([digest[0], digest[1]]) as usize % self.dimension;
                    values[index] += 1.0;
                }
                normalize(values)
            })
            .collect::<Vec<_>>();
        validate_embedding_batch(&vectors, input.len(), Some(self.dimension), "provider")?;
        Ok(vectors)
    }

    fn fingerprint(&self) -> String {
        format!("deterministic:{}", self.dimension)
    }

    fn expected_dimension(&self) -> Option<usize> {
        Some(self.dimension)
    }
}

fn normalize(mut values: Vec<f32>) -> Vec<f32> {
    let norm = values.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        values.iter_mut().for_each(|value| *value /= norm);
    }
    values
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{Json, Router, body::Body, http::StatusCode, response::Response, routing::post};
    use tempfile::tempdir;
    use tokio::io::AsyncReadExt;
    use tokio::sync::{Barrier, Notify};

    use super::*;

    #[tokio::test]
    async fn local_models_are_reached_past_a_configured_proxy() {
        use crate::answer::{LanguageModel, OpenAiLanguageModel};

        if std::env::var_os("CORTANA_TEST_MODEL_PROXY").is_none() {
            // The proxy variables are process-wide: check them in a child.
            let output = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "embed::tests::local_models_are_reached_past_a_configured_proxy",
                ])
                .env("CORTANA_TEST_MODEL_PROXY", "1")
                .env("HTTP_PROXY", "http://127.0.0.1:9")
                .env("http_proxy", "http://127.0.0.1:9")
                .env("NO_PROXY", "")
                .env("no_proxy", "")
                .output()
                .await
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }
        let app = Router::new()
            .route(
                "/v1/embeddings",
                post(|| async { Json(serde_json::json!({"data": [{"embedding": [1.0, 0.0]}]})) }),
            )
            .route(
                "/v1/chat/completions",
                post(|| async {
                    Json(serde_json::json!({"choices": [{"message": {"content": "hello"}}]}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let query = crate::config::QueryConfig {
            base_url: base_url.clone(),
            ..Default::default()
        };
        let model = OpenAiLanguageModel::new(&query, None).unwrap();
        assert_eq!(model.complete("", "", 8, "test").await.unwrap(), "hello");
        let config = EmbeddingConfig {
            base_url,
            dimension: 2,
            ..Default::default()
        };
        let embedder = OpenAiEmbedder::new(config, None).unwrap();
        let vectors = embedder.embed(&["text".into()]).await.unwrap();
        assert_eq!(vectors, [[1.0, 0.0]]);
    }

    #[test]
    fn configured_embedding_fingerprint_is_available_without_credentials_or_a_request() {
        let config = EmbeddingConfig {
            base_url: "http://127.0.0.1:6999/v1/".into(),
            model: "synthetic/model-a".into(),
            dimension: 16,
            ..Default::default()
        };
        let expected = "openai:http://127.0.0.1:6999/v1:synthetic/model-a:16";
        assert_eq!(OpenAiEmbedder::fingerprint_for_config(&config), expected);
        assert_eq!(
            OpenAiEmbedder::new(config.clone(), None)
                .unwrap()
                .fingerprint(),
            expected
        );
        let mut other = config.clone();
        other.model = "synthetic/model-b".into();
        assert_ne!(OpenAiEmbedder::fingerprint_for_config(&other), expected);
        other = config;
        other.dimension = 8;
        assert_ne!(OpenAiEmbedder::fingerprint_for_config(&other), expected);
    }

    struct CountingEmbedder {
        calls: AtomicUsize,
        texts: AtomicUsize,
    }
    struct DelayedCountingEmbedder {
        calls: AtomicUsize,
    }
    struct GatedEmbedder {
        calls: AtomicUsize,
        started: Notify,
        release: Notify,
        first_call: FirstCall,
    }
    struct ContractEmbedder {
        calls: AtomicUsize,
        texts: AtomicUsize,
        expected_dimension: Option<usize>,
        fingerprint: &'static str,
        outputs: Vec<Vec<f32>>,
    }
    struct ConcurrentRepairEmbedder {
        calls: AtomicUsize,
        barrier: Barrier,
    }
    struct OverrideProbeEmbedder {
        embed_calls: AtomicUsize,
        probe_calls: AtomicUsize,
    }

    #[derive(Clone, Copy)]
    enum FirstCall {
        Pending,
        PendingThenWrongVectorCount,
        WrongVectorCount,
    }

    #[async_trait]
    impl Embedder for CountingEmbedder {
        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.texts.fetch_add(input.len(), Ordering::SeqCst);
            Ok(input.iter().map(|text| vec![text.len() as f32]).collect())
        }

        fn fingerprint(&self) -> String {
            "counting:1".into()
        }
    }

    #[async_trait]
    impl Embedder for DelayedCountingEmbedder {
        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            Ok(input.iter().map(|text| vec![text.len() as f32]).collect())
        }

        fn fingerprint(&self) -> String {
            "delayed-counting:1".into()
        }
    }

    #[async_trait]
    impl Embedder for GatedEmbedder {
        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.notify_one();
            if call == 0 {
                match self.first_call {
                    FirstCall::Pending | FirstCall::PendingThenWrongVectorCount => {
                        std::future::pending::<()>().await
                    }
                    FirstCall::WrongVectorCount => self.release.notified().await,
                }
            }
            if (call == 0 && matches!(self.first_call, FirstCall::WrongVectorCount))
                || (call == 1 && matches!(self.first_call, FirstCall::PendingThenWrongVectorCount))
            {
                return Ok(Vec::new());
            }
            Ok(input.iter().map(|text| vec![text.len() as f32]).collect())
        }

        fn fingerprint(&self) -> String {
            "gated:1".into()
        }
    }

    #[async_trait]
    impl Embedder for ContractEmbedder {
        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.texts.fetch_add(input.len(), Ordering::SeqCst);
            Ok(input
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    self.outputs
                        .get(index)
                        .or_else(|| self.outputs.last())
                        .cloned()
                        .unwrap_or_default()
                })
                .collect())
        }

        fn fingerprint(&self) -> String {
            self.fingerprint.into()
        }

        fn expected_dimension(&self) -> Option<usize> {
            self.expected_dimension
        }
    }

    #[async_trait]
    impl Embedder for ConcurrentRepairEmbedder {
        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            self.barrier.wait().await;
            let vector = vec![call as f32 + 1.0, 9.0];
            Ok(input.iter().map(|_| vector.clone()).collect())
        }

        fn fingerprint(&self) -> String {
            "opaque-concurrent-provider".into()
        }

        fn expected_dimension(&self) -> Option<usize> {
            Some(2)
        }
    }

    #[async_trait]
    impl Embedder for OverrideProbeEmbedder {
        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            self.embed_calls.fetch_add(1, Ordering::SeqCst);
            Ok(input.iter().map(|_| vec![1.0]).collect())
        }

        fn fingerprint(&self) -> String {
            "probe-provider".into()
        }

        fn expected_dimension(&self) -> Option<usize> {
            Some(2)
        }

        async fn probe(&self) -> Result<()> {
            self.probe_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    async fn wait_for_receivers(cached: &CachedEmbedder, text: &str, count: usize) {
        let key = format!("{}\u{0}{text}", cached.fingerprint());
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let receivers = cached
                    .inflight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&key)
                    .map(|entry| entry.ready.receiver_count())
                    .unwrap_or_default();
                if receivers >= count {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("in-flight waiter registered");
    }

    fn gated(first_call: FirstCall) -> Arc<GatedEmbedder> {
        Arc::new(GatedEmbedder {
            calls: AtomicUsize::new(0),
            started: Notify::new(),
            release: Notify::new(),
            first_call,
        })
    }

    #[tokio::test]
    async fn a_cache_that_cannot_be_written_does_not_lose_the_vectors() {
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("store.sqlite3");
        let store = Store::open(&path).expect("open store");
        rusqlite::Connection::open(&path)
            .expect("connection")
            .execute_batch(
                "CREATE TRIGGER full BEFORE INSERT ON embedding_cache
                 BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END",
            )
            .expect("trigger");
        let cached = CachedEmbedder::new(store, Arc::new(DeterministicEmbedder::new(8)));

        let single = cached.embed(&["one".into()]).await.expect("one text");
        assert_eq!(single.len(), 1);
        let batch = cached.embed(&["one".into(), "two".into()]).await;
        assert_eq!(batch.expect("two texts").len(), 2);
    }

    #[tokio::test]
    async fn persistent_cache_deduplicates_batches_and_reuses_vectors() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
        let inner = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
            texts: AtomicUsize::new(0),
        });
        let cached = CachedEmbedder::new(store.clone(), inner.clone());
        let input = vec!["same".into(), "other".into(), "same".into()];

        let first = cached.embed(&input).await.expect("first batch");
        let second = cached.embed(&input).await.expect("cached batch");

        assert_eq!(first, second);
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        assert_eq!(inner.texts.load(Ordering::SeqCst), 2);
        let stats = store.stats().expect("cache stats");
        assert_eq!(stats.embedding_cache_entries, 2);
        // A batch looks each distinct text up once, so the repeated text
        // counts one hit.
        assert_eq!(stats.embedding_cache_hits, 2);
    }

    fn contract_embedder(
        expected_dimension: Option<usize>,
        fingerprint: &'static str,
        outputs: Vec<Vec<f32>>,
    ) -> Arc<ContractEmbedder> {
        Arc::new(ContractEmbedder {
            calls: AtomicUsize::new(0),
            texts: AtomicUsize::new(0),
            expected_dimension,
            fingerprint,
            outputs,
        })
    }

    #[tokio::test]
    async fn wrong_dimension_cached_single_is_recomputed_and_reused() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        store
            .cache_embedding("opaque-provider-key", "same", &[4.0])
            .unwrap();
        let inner = contract_embedder(Some(2), "opaque-provider-key", vec![vec![2.0, 3.0]]);
        let cached = CachedEmbedder::new(store.clone(), inner.clone());

        let expected = vec![vec![2.0, 3.0]];
        assert_eq!(cached.embed(&["same".into()]).await.unwrap(), expected);
        assert_eq!(cached.embed(&["same".into()]).await.unwrap(), expected);
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            store
                .cached_embedding_with_dimension("opaque-provider-key", "same", Some(2))
                .unwrap(),
            Some(expected[0].clone())
        );
    }

    #[tokio::test]
    async fn wrong_dimension_cached_batch_repairs_only_bad_entries_and_reuses_results() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        store
            .cache_embedding("opaque-provider-key", "same", &[4.0])
            .unwrap();
        store
            .cache_embedding("opaque-provider-key", "other", &[5.0, 6.0])
            .unwrap();
        let inner = contract_embedder(Some(2), "opaque-provider-key", vec![vec![2.0, 3.0]]);
        let cached = CachedEmbedder::new(store, inner.clone());
        let input = vec!["same".into(), "other".into(), "same".into()];
        let expected = vec![vec![2.0, 3.0], vec![5.0, 6.0], vec![2.0, 3.0]];

        assert_eq!(cached.embed(&input).await.unwrap(), expected);
        assert_eq!(cached.embed(&input).await.unwrap(), expected);
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        assert_eq!(inner.texts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn provider_wrong_dimension_is_rejected_without_cache_writes() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        let inner = contract_embedder(Some(2), "wrong-provider-output", vec![vec![1.0]]);
        let cached = CachedEmbedder::new(store.clone(), inner.clone());

        let error = cached
            .embed(&["single".into()])
            .await
            .expect_err("wrong-sized provider output must fail");
        assert!(error.to_string().contains("expected 2"));
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.stats().unwrap().embedding_cache_entries, 0);
    }

    #[tokio::test]
    async fn malformed_batch_provider_output_is_rejected_before_any_cache_write() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        let inner = contract_embedder(
            Some(2),
            "malformed-batch-provider",
            vec![vec![1.0, 2.0], vec![3.0]],
        );
        let cached = CachedEmbedder::new(store.clone(), inner.clone());

        let error = cached
            .embed(&["valid shape".into(), "bad shape".into()])
            .await
            .expect_err("every vector in a provider batch must validate");
        assert!(error.to_string().contains("expected 2"));
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.stats().unwrap().embedding_cache_entries, 0);
    }

    #[tokio::test]
    async fn empty_and_nonfinite_provider_vectors_are_rejected() {
        for (fingerprint, output, expected_error) in [
            ("empty-output", vec![], "empty vector"),
            ("nan-output", vec![f32::NAN], "non-finite"),
            ("infinite-output", vec![f32::INFINITY], "non-finite"),
        ] {
            let directory = tempdir().unwrap();
            let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
            let inner = contract_embedder(None, fingerprint, vec![output]);
            let cached = CachedEmbedder::new(store.clone(), inner);

            let error = cached
                .embed(&["bad vector".into()])
                .await
                .expect_err("malformed provider vectors must fail");
            assert!(error.to_string().contains(expected_error));
            assert_eq!(store.stats().unwrap().embedding_cache_entries, 0);
        }
    }

    #[tokio::test]
    async fn unknown_custom_dimension_keeps_legacy_nonempty_finite_vectors_compatible() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        store
            .cache_embedding("custom:dimension=2", "legacy", &[4.0])
            .unwrap();
        let inner = contract_embedder(None, "custom:dimension=2", vec![vec![1.0, 2.0, 3.0]]);
        let cached = CachedEmbedder::new(store, inner.clone());

        assert_eq!(
            cached.embed(&["legacy".into()]).await.unwrap(),
            vec![vec![4.0]]
        );
        assert_eq!(
            cached.embed(&["new".into()]).await.unwrap(),
            vec![vec![1.0, 2.0, 3.0]]
        );
        assert_eq!(
            cached.embed(&["new".into()]).await.unwrap(),
            vec![vec![1.0, 2.0, 3.0]]
        );
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        assert_eq!(inner.expected_dimension(), None);
    }

    #[tokio::test]
    async fn zero_dimension_is_rejected_without_provider_calls_or_modulo_panic() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        let inner = contract_embedder(Some(0), "zero-dimension", vec![vec![1.0]]);
        let cached = CachedEmbedder::new(store, inner.clone());

        let error = cached
            .embed(&["text".into()])
            .await
            .expect_err("zero dimensions are invalid");
        assert!(error.to_string().contains("zero dimension"));
        assert_eq!(inner.calls.load(Ordering::SeqCst), 0);
        let error = cached
            .probe()
            .await
            .expect_err("zero-dimensional probe is invalid");
        assert!(error.to_string().contains("zero dimension"));
        assert_eq!(inner.calls.load(Ordering::SeqCst), 0);

        let deterministic = DeterministicEmbedder::new(0);
        assert_eq!(deterministic.expected_dimension(), Some(0));
        let error = deterministic
            .embed(&["text".into()])
            .await
            .expect_err("zero-dimensional deterministic embeddings are invalid");
        assert!(error.to_string().contains("zero dimension"));
    }

    #[tokio::test]
    async fn cached_probe_preserves_custom_probe_without_extra_embedding_request() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        let inner = Arc::new(OverrideProbeEmbedder {
            embed_calls: AtomicUsize::new(0),
            probe_calls: AtomicUsize::new(0),
        });
        let cached = CachedEmbedder::new(store, inner.clone());

        cached.probe().await.expect("custom probe succeeds");
        assert_eq!(inner.embed_calls.load(Ordering::SeqCst), 0);
        assert_eq!(inner.probe_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn default_probe_validates_provider_dimensions() {
        let inner = contract_embedder(Some(2), "default-probe", vec![vec![1.0]]);

        let error = inner
            .probe()
            .await
            .expect_err("default probe validates its actual sample vector");
        assert!(error.to_string().contains("expected 2"));
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn concurrent_repairs_preserve_the_first_valid_cache_vector() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        store
            .cache_embedding("opaque-concurrent-provider", "same", &[4.0])
            .unwrap();
        let inner = Arc::new(ConcurrentRepairEmbedder {
            calls: AtomicUsize::new(0),
            barrier: Barrier::new(2),
        });
        let first = CachedEmbedder::new(store.clone(), inner.clone());
        let second = CachedEmbedder::new(store.clone(), inner.clone());
        let input = ["same".into()];
        let first_result = first.embed(&input);
        let second_result = second.embed(&input);
        let (first_result, second_result) = tokio::join!(first_result, second_result);
        let first_result = first_result.unwrap();
        let second_result = second_result.unwrap();

        assert_eq!(first_result, second_result);
        assert_eq!(inner.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            store
                .cached_embedding_with_dimension("opaque-concurrent-provider", "same", Some(2))
                .unwrap(),
            Some(first_result[0].clone())
        );
    }

    async fn corrupt_cached_vector_is_recomputed(blob: Option<Vec<u8>>, json: &str) {
        let directory = tempdir().unwrap();
        let path = directory.path().join("store.sqlite3");
        let store = Store::open(&path).unwrap();
        store.cache_embedding("counting:1", "same", &[4.0]).unwrap();
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute(
            "UPDATE embedding_cache SET embedding_blob=?1,embedding_json=?2 WHERE fingerprint='counting:1'",
            rusqlite::params![blob, json],
        ).unwrap();
        let inner = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
            texts: AtomicUsize::new(0),
        });
        let cached = CachedEmbedder::new(store, inner.clone());
        assert_eq!(
            cached.embed(&["same".into()]).await.unwrap(),
            vec![vec![4.0]]
        );
        assert_eq!(
            cached.embed(&["same".into()]).await.unwrap(),
            vec![vec![4.0]]
        );
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn malformed_blob_is_recomputed() {
        corrupt_cached_vector_is_recomputed(Some(vec![1]), "[]").await;
    }

    #[tokio::test]
    async fn nonfinite_cached_vector_is_recomputed() {
        corrupt_cached_vector_is_recomputed(Some(f32::NAN.to_le_bytes().to_vec()), "[]").await;
    }

    #[tokio::test]
    async fn empty_cached_vector_is_recomputed() {
        corrupt_cached_vector_is_recomputed(Some(Vec::new()), "[]").await;
    }

    #[tokio::test]
    async fn malformed_legacy_vector_is_recomputed() {
        corrupt_cached_vector_is_recomputed(None, "{").await;
    }

    #[tokio::test]
    async fn corrupt_batch_entry_is_recomputed_without_reembedding_valid_entries() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("store.sqlite3");
        let store = Store::open(&path).unwrap();
        store.cache_embedding("counting:1", "same", &[4.0]).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("UPDATE embedding_cache SET embedding_blob=?1", [vec![1_u8]])
            .unwrap();
        store
            .cache_embedding("counting:1", "other", &[5.0])
            .unwrap();
        let inner = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
            texts: AtomicUsize::new(0),
        });
        let cached = CachedEmbedder::new(store, inner.clone());
        let input = vec!["same".into(), "other".into(), "same".into()];
        let expected = vec![vec![4.0], vec![5.0], vec![4.0]];
        assert_eq!(cached.embed(&input).await.unwrap(), expected);
        assert_eq!(cached.embed(&input).await.unwrap(), expected);
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        assert_eq!(inner.texts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn zero_cache_limit_skips_embedding_cache_writes() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
        let inner = Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
            texts: AtomicUsize::new(0),
        });
        let cached = CachedEmbedder::with_limit(store.clone(), inner.clone(), 0);

        cached
            .embed(&["same".into()])
            .await
            .expect("first embedding");
        cached
            .embed(&["same".into()])
            .await
            .expect("second embedding");

        assert_eq!(inner.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            store.stats().expect("cache stats").embedding_cache_entries,
            0
        );
    }

    #[test]
    fn openai_fingerprint_isolated_by_provider_endpoint() {
        let local = OpenAiEmbedder::new(EmbeddingConfig::default(), None).expect("local config");
        let cloud_config = EmbeddingConfig {
            base_url: "https://api.example.test/v1".into(),
            ..EmbeddingConfig::default()
        };
        let cloud = OpenAiEmbedder::new(cloud_config, None).expect("cloud config");
        let normalized_config = EmbeddingConfig {
            base_url: "http://127.0.0.1:6999/v1/".into(),
            ..EmbeddingConfig::default()
        };
        let normalized =
            OpenAiEmbedder::new(normalized_config, None).expect("normalized local config");

        assert_ne!(local.fingerprint(), cloud.fingerprint());
        assert_eq!(local.fingerprint(), normalized.fingerprint());
        assert_eq!(
            local.expected_dimension(),
            Some(EmbeddingConfig::default().dimension)
        );
        assert_eq!(DeterministicEmbedder::new(7).expected_dimension(), Some(7));
    }

    #[tokio::test]
    async fn concurrent_single_embeddings_share_one_provider_request() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
        let inner = Arc::new(DelayedCountingEmbedder {
            calls: AtomicUsize::new(0),
        });
        let cached = CachedEmbedder::new(store, inner.clone());
        let first_input = ["same".to_string()];
        let second_input = ["same".to_string()];
        let first = cached.embed(&first_input);
        let second = cached.embed(&second_input);
        let (first, second) = tokio::join!(first, second);

        assert_eq!(
            first.expect("first embedding"),
            second.expect("second embedding")
        );
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn concurrent_batches_share_requests_for_duplicate_text() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
        let inner = Arc::new(DelayedCountingEmbedder {
            calls: AtomicUsize::new(0),
        });
        let cached = CachedEmbedder::new(store, inner.clone());
        let first_input = vec!["same".to_string(), "other".to_string()];
        let second_input = first_input.clone();
        let first = cached.embed(&first_input);
        let second = cached.embed(&second_input);
        let (first, second) = tokio::join!(first, second);

        assert_eq!(first.expect("first batch"), second.expect("second batch"));
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelling_single_embedding_releases_waiters_and_allows_retry() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
        let inner = gated(FirstCall::Pending);
        let cached = Arc::new(CachedEmbedder::new(store, inner.clone()));
        let leader_input = ["same".to_string()];
        let leader_cached = cached.clone();
        let leader = tokio::spawn(async move { leader_cached.embed(&leader_input).await });
        tokio::time::timeout(Duration::from_secs(2), inner.started.notified())
            .await
            .expect("provider leader started");

        let waiter_input = ["same".to_string()];
        let waiter_cached = cached.clone();
        let waiter = tokio::spawn(async move { waiter_cached.embed(&waiter_input).await });
        wait_for_receivers(&cached, "same", 1).await;

        leader.abort();
        assert!(
            leader
                .await
                .expect_err("leader is cancelled")
                .is_cancelled()
        );
        let result = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("cancelled leader wakes its waiter")
            .expect("waiter task")
            .expect("waiter retries successfully");
        assert_eq!(result, vec![vec![4.0]]);
        assert_eq!(inner.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn wrong_batch_vector_count_releases_waiters_and_allows_retry() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
        let inner = gated(FirstCall::WrongVectorCount);
        let cached = Arc::new(CachedEmbedder::new(store, inner.clone()));
        let input = vec!["same".to_string(), "other".to_string()];
        let leader_input = input.clone();
        let leader_cached = cached.clone();
        let leader = tokio::spawn(async move { leader_cached.embed(&leader_input).await });
        tokio::time::timeout(Duration::from_secs(2), inner.started.notified())
            .await
            .expect("provider leader started");

        let waiter_input = input.clone();
        let waiter_cached = cached.clone();
        let waiter = tokio::spawn(async move { waiter_cached.embed(&waiter_input).await });
        for text in ["same", "other"] {
            wait_for_receivers(&cached, text, 1).await;
        }
        inner.release.notify_one();

        assert!(
            tokio::time::timeout(Duration::from_secs(2), leader)
                .await
                .expect("wrong-count leader completes")
                .expect("leader task")
                .is_err()
        );
        let result = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("failed leader wakes its waiters")
            .expect("waiter task")
            .expect("waiter retries successfully");
        assert_eq!(result, vec![vec![4.0], vec![5.0]]);
        assert_eq!(inner.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancelling_batch_embedding_releases_waiters_and_allows_retry() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
        let inner = gated(FirstCall::Pending);
        let cached = Arc::new(CachedEmbedder::new(store, inner.clone()));
        let input = vec!["same".to_string(), "other".to_string()];
        let leader_input = input.clone();
        let leader_cached = cached.clone();
        let leader = tokio::spawn(async move { leader_cached.embed(&leader_input).await });
        tokio::time::timeout(Duration::from_secs(2), inner.started.notified())
            .await
            .expect("provider leader started");

        let waiter_input = input.clone();
        let waiter_cached = cached.clone();
        let waiter = tokio::spawn(async move { waiter_cached.embed(&waiter_input).await });
        for text in ["same", "other"] {
            wait_for_receivers(&cached, text, 1).await;
        }

        leader.abort();
        assert!(
            leader
                .await
                .expect_err("leader is cancelled")
                .is_cancelled()
        );
        let result = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("cancelled leader wakes its waiters")
            .expect("waiter task")
            .expect("waiter retries successfully");
        assert_eq!(result, vec![vec![4.0], vec![5.0]]);
        assert_eq!(inner.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn batch_error_does_not_wait_for_unrelated_pending_owner() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
        let inner = gated(FirstCall::PendingThenWrongVectorCount);
        let cached = Arc::new(CachedEmbedder::new(store, inner.clone()));

        let pending_input = ["other".to_string()];
        let pending_cached = cached.clone();
        let pending_owner = tokio::spawn(async move { pending_cached.embed(&pending_input).await });
        tokio::time::timeout(Duration::from_secs(2), inner.started.notified())
            .await
            .expect("unrelated provider owner started");

        let batch_input = vec!["same".to_string(), "other".to_string()];
        let batch_cached = cached.clone();
        let batch = tokio::spawn(async move { batch_cached.embed(&batch_input).await });
        tokio::time::timeout(Duration::from_secs(2), inner.started.notified())
            .await
            .expect("batch provider leader started");

        let error = tokio::time::timeout(Duration::from_secs(2), batch)
            .await
            .expect("batch error is not blocked by an unrelated owner")
            .expect("batch task")
            .expect_err("wrong vector count is an error");
        assert!(error.to_string().contains("unexpected vector count"));
        assert!(
            !pending_owner.is_finished(),
            "batch did not cancel the other owner"
        );

        {
            let inflight = cached
                .inflight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let same_key = format!("{}\u{0}same", cached.fingerprint());
            let other_key = format!("{}\u{0}other", cached.fingerprint());
            assert!(
                !inflight.contains_key(&same_key),
                "failed leader was released"
            );
            let other = inflight
                .get(&other_key)
                .expect("unrelated pending owner remains registered");
            assert_eq!(other.ready.receiver_count(), 0, "batch waiter was dropped");
        }

        pending_owner.abort();
        assert!(
            pending_owner
                .await
                .expect_err("owner is cancelled")
                .is_cancelled()
        );
        let other_key = format!("{}\u{0}other", cached.fingerprint());
        assert!(
            !cached
                .inflight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&other_key)
        );
    }

    #[test]
    fn embedding_retry_policy_is_bounded_and_transient_only() {
        assert!(is_retryable(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable(StatusCode::SERVICE_UNAVAILABLE));
        assert!(!is_retryable(StatusCode::UNAUTHORIZED));
        assert_eq!(exponential_delay(0), Duration::from_secs(1));
        assert_eq!(exponential_delay(10), Duration::from_secs(32));
    }

    #[test]
    fn retry_after_numeric_values_are_bounded_by_the_retry_budget() {
        let now = SystemTime::UNIX_EPOCH;

        assert_eq!(
            retry_decision_from_header(Some("1.25"), 2, now),
            RetryDecision::Retry(Duration::from_millis(1_250))
        );
        assert_eq!(
            retry_decision_from_header(Some("30"), 2, now),
            RetryDecision::Retry(Duration::from_secs(30))
        );
        assert_eq!(
            retry_decision_from_header(Some("30.5"), 2, now),
            RetryDecision::ExceedsBudget
        );
        assert_eq!(
            retry_decision_from_header(Some("45"), 2, now),
            RetryDecision::ExceedsBudget
        );
        assert_eq!(
            retry_decision_from_header(Some("1e999"), 2, now),
            RetryDecision::ExceedsBudget
        );
        assert_eq!(
            retry_decision_from_header(Some("-1e999"), 2, now),
            RetryDecision::Retry(Duration::ZERO)
        );
        assert_eq!(
            retry_decision_from_header(Some("-2"), 2, now),
            RetryDecision::Retry(Duration::ZERO)
        );
    }

    #[test]
    fn retry_after_huge_decimal_integers_exceed_the_budget_without_overflow() {
        let now = SystemTime::UNIX_EPOCH;
        let huge_value = "9".repeat(400);

        assert_eq!(
            retry_decision_from_header(Some(&huge_value), 2, now),
            RetryDecision::ExceedsBudget
        );
    }

    #[test]
    fn retry_after_http_dates_handle_supported_formats_and_past_dates() {
        let now = parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").expect("fixed test time");
        let valid_dates = [
            "Sun, 06 Nov 1994 08:50:00 GMT",
            "Sunday, 06-Nov-94 08:50:00 GMT",
            "Sun Nov  6 08:50:00 1994",
        ];

        for value in valid_dates {
            assert_eq!(
                retry_decision_from_header(Some(value), 2, now),
                RetryDecision::Retry(Duration::from_secs(23)),
                "unexpected delay for {value:?}"
            );
        }
        assert_eq!(
            retry_decision_from_header(Some("Sun, 06 Nov 1994 08:50:07 GMT"), 2, now),
            RetryDecision::Retry(Duration::from_secs(30)),
            "a hint exactly at the budget remains retryable"
        );
        assert_eq!(
            retry_decision_from_header(Some("Sun, 06 Nov 1994 08:50:08 GMT"), 2, now),
            RetryDecision::ExceedsBudget,
            "a hint beyond the budget is rejected"
        );
        assert_eq!(
            retry_decision_from_header(Some("Sun, 06 Nov 1994 08:49:36 GMT"), 2, now),
            RetryDecision::Retry(Duration::ZERO),
            "past HTTP dates request an immediate retry"
        );
    }

    #[test]
    fn malformed_retry_after_values_use_the_attempt_backoff_deterministically() {
        let now = SystemTime::UNIX_EPOCH;

        for value in [
            Some("not a date"),
            Some("NaN"),
            Some("inf"),
            Some("-inf"),
            Some("Infinity"),
            None,
        ] {
            assert_eq!(
                retry_decision_from_header(value, 2, now),
                RetryDecision::Retry(Duration::from_secs(4)),
                "unexpected fallback for {value:?}"
            );
        }
    }

    #[tokio::test]
    async fn oversized_embedding_responses_are_rejected_before_deserialization() {
        let app = Router::new().route(
            "/v1/embeddings",
            post(|| async { Body::from(vec![b'x'; MAX_EMBEDDING_RESPONSE_BYTES + 1]) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind embedding server");
        let address = listener.local_addr().expect("embedding address");
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve embedding response");
        });

        let embedder = OpenAiEmbedder::new(
            EmbeddingConfig {
                base_url: format!("http://{address}/v1"),
                ..EmbeddingConfig::default()
            },
            None,
        )
        .expect("embedding config");
        let error = embedder
            .embed(&["bounded".into()])
            .await
            .expect_err("oversized response");
        assert!(error.to_string().contains("safety limit"));
    }

    #[tokio::test]
    async fn embedding_provider_redirects_fail_closed_without_forwarding_requests() {
        let forwarded = Arc::new(AtomicUsize::new(0));
        let forwarded_target = forwarded.clone();
        let app = Router::new()
            .route(
                "/v1/embeddings",
                post(|| async {
                    Response::builder()
                        .status(StatusCode::TEMPORARY_REDIRECT)
                        .header("location", "/v1/embeddings-target")
                        .body(Body::empty())
                        .expect("redirect response")
                }),
            )
            .route(
                "/v1/embeddings-target",
                post(move || {
                    let forwarded = forwarded_target.clone();
                    async move {
                        forwarded.fetch_add(1, Ordering::SeqCst);
                        Body::from(r#"{"data":[{"embedding":[1.0]}]}"#)
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind embedding redirect server");
        let address = listener.local_addr().expect("embedding redirect address");
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve embedding redirect");
        });

        let embedder = OpenAiEmbedder::new(
            EmbeddingConfig {
                base_url: format!("http://{address}/v1"),
                dimension: 1,
                ..EmbeddingConfig::default()
            },
            Some("secret-that-must-not-follow".into()),
        )
        .expect("embedding config");
        let error = embedder
            .embed(&["redirected content".into()])
            .await
            .expect_err("redirect must not be followed");
        assert!(
            error.to_string().contains("EOF"),
            "unexpected error: {error}"
        );
        assert_eq!(forwarded.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn request_transport_failures_are_retried_before_embedding_aborts() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = attempts.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind embedding retry server");
        let address = listener.local_addr().expect("embedding retry address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept first request");
            server_attempts.fetch_add(1, Ordering::SeqCst);
            let mut first_byte = [0_u8; 1];
            stream
                .read_exact(&mut first_byte)
                .await
                .expect("read first request byte");
            drop(stream);

            let app = Router::new().route(
                "/v1/embeddings",
                post(move || {
                    let server_attempts = server_attempts.clone();
                    async move {
                        server_attempts.fetch_add(1, Ordering::SeqCst);
                        Json(serde_json::json!({"data": [{"embedding": [0.5]}]}))
                    }
                }),
            );
            axum::serve(listener, app).await.expect("serve retry");
        });

        let embedder = OpenAiEmbedder::new(
            EmbeddingConfig {
                base_url: format!("http://{address}/v1"),
                dimension: 1,
                request_timeout_seconds: 5,
                ..EmbeddingConfig::default()
            },
            None,
        )
        .expect("embedding config");
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            embedder.embed(&["retry request transport".into()]),
        )
        .await;
        server.abort();
        let _ = server.await;

        assert_eq!(
            result.expect("retry deadline").expect("request retried"),
            vec![vec![0.5]]
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn over_budget_retry_after_returns_http_error_without_retrying() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = attempts.clone();
        let app = Router::new().route(
            "/v1/embeddings",
            post(move || {
                let attempts = server_attempts.clone();
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Response::builder()
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .header(RETRY_AFTER, "31")
                        .body(Body::empty())
                        .expect("over-budget retry response")
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind embedding retry server");
        let address = listener.local_addr().expect("embedding retry address");
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve over-budget retry response");
        });

        let embedder = OpenAiEmbedder::new(
            EmbeddingConfig {
                base_url: format!("http://{address}/v1"),
                dimension: 1,
                ..EmbeddingConfig::default()
            },
            None,
        )
        .expect("embedding config");
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            embedder.embed(&["over-budget retry".into()]),
        )
        .await
        .expect("over-budget hint should return without waiting")
        .expect_err("429 response should remain an HTTP error");

        assert_eq!(
            error
                .downcast_ref::<reqwest::Error>()
                .and_then(reqwest::Error::status),
            Some(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_response_cut_off_in_the_middle_is_retried() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"}") {
                let mut buffer = [0_u8; 1024];
                let read = stream.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..read]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 500\r\n\r\n{\"data\": [")
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
            drop(stream);
            let app = Router::new().route(
                "/v1/embeddings",
                post(|| async { Json(serde_json::json!({"data": [{"embedding": [0.5]}]})) }),
            );
            axum::serve(listener, app).await.unwrap();
        });
        let embedder = OpenAiEmbedder::new(
            EmbeddingConfig {
                base_url: format!("http://{address}/v1"),
                dimension: 1,
                request_timeout_seconds: 5,
                ..EmbeddingConfig::default()
            },
            None,
        )
        .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            embedder.embed(&["cut response".into()]),
        )
        .await
        .unwrap();
        server.abort();
        assert_eq!(result.unwrap(), vec![vec![0.5]]);
    }

    #[tokio::test]
    async fn vectors_follow_the_provider_index_rather_than_arrival_order() {
        async fn embed(data: serde_json::Value) -> Vec<Vec<f32>> {
            let app = Router::new().route(
                "/v1/embeddings",
                post(move || async move { Json(serde_json::json!({ "data": data })) }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            OpenAiEmbedder::new(
                EmbeddingConfig {
                    base_url: format!("http://{address}/v1"),
                    dimension: 1,
                    ..EmbeddingConfig::default()
                },
                None,
            )
            .unwrap()
            .embed(&["first".into(), "second".into()])
            .await
            .unwrap()
        }

        assert_eq!(
            embed(serde_json::json!([
                {"index": 1, "embedding": [2.0]},
                {"index": 0, "embedding": [1.0]}
            ]))
            .await,
            vec![vec![1.0], vec![2.0]]
        );
        // Some servers label every item 0; their arrival order is all there is.
        assert_eq!(
            embed(serde_json::json!([
                {"index": 0, "embedding": [1.0]},
                {"index": 0, "embedding": [2.0]}
            ]))
            .await,
            vec![vec![1.0], vec![2.0]]
        );
    }
}
