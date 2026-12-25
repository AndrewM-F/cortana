//! Remote vector indexes: Cloudflare Vectorize and PostgreSQL with pgvector.
//!
//! The local store stays the source of truth. [`push_vectors`] copies its
//! chunk vectors to a backend (and is the migration tool from SQLite
//! vectors), uploading only new or changed vectors and deleting the remote
//! copies of removed chunks. [`BlockingVectorSearch`] lets the store's
//! synchronous semantic search ask a backend for candidates; the store then
//! applies scope, ACLs and exact scoring itself (see `store::remote_vectors`).
//!
//! A backend receives chunk vectors under opaque ids (digests of chunk ids)
//! and one namespace per project. It never receives text, titles, sources or
//! ACLs.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::config::{Config, VectorBackendConfig, provider_client_builder};
use crate::store::{RemoteVectorRecord, RemoteVectorSearch, Store};

/// Longest provider error message kept in an error.
const MAX_ERROR_CHARS: usize = 300;

#[async_trait]
pub trait VectorBackend: Send + Sync {
    /// The name recorded in the push ledger.
    fn name(&self) -> &'static str;
    /// The most ids one query may return.
    fn max_top_k(&self) -> usize;
    /// The most vectors one upsert or delete call carries.
    fn max_batch(&self) -> usize;
    async fn upsert(&self, records: &[RemoteVectorRecord]) -> Result<()>;
    /// Remove these (namespace, remote id) vectors; absent ones are ignored.
    async fn delete(&self, ids: &[(String, String)]) -> Result<()>;
    /// Remote ids of the `top_k` vectors in `namespace` nearest to `vector`.
    async fn query(&self, namespace: &str, vector: &[f32], top_k: usize) -> Result<Vec<String>>;
}

#[derive(Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct PushReport {
    pub upserted: usize,
    pub deleted: usize,
    pub unchanged: usize,
}

/// Bring `backend` up to date with the store's vectors. Each batch is
/// recorded in the ledger only after the backend accepted it, so an
/// interrupted push resumes where it stopped.
pub async fn push_vectors(store: &Store, backend: &dyn VectorBackend) -> Result<PushReport> {
    let planner = store.clone();
    let name = backend.name();
    let plan = tokio::task::spawn_blocking(move || planner.plan_remote_vector_push(name))
        .await
        .context("vector push planning panicked")??;
    let batch = backend.max_batch().max(1);
    let mut report = PushReport {
        unchanged: plan.unchanged,
        ..PushReport::default()
    };
    for deletes in plan.deletes.chunks(batch) {
        backend.delete(deletes).await?;
        store.record_remote_vector_push(name, &[], deletes)?;
        report.deleted += deletes.len();
    }
    for upserts in plan.upserts.chunks(batch) {
        backend.upsert(upserts).await?;
        store.record_remote_vector_push(name, upserts, &[])?;
        report.upserted += upserts.len();
    }
    Ok(report)
}

/// The backend's secret, from where the provider credentials are stored (the
/// OS keychain or the private env file). A value set for this process still
/// works when the keychain has none.
fn backend_secret(config: &Config, name: &str) -> Result<String> {
    let stored = crate::auth::provider_secret(config, name);
    if let Ok(Some(value)) = stored {
        return Ok(value);
    }
    if let Ok(value) = std::env::var(name) {
        return Ok(value);
    }
    stored?.with_context(|| format!("vector backend credential {name} is not configured"))
}

/// Build the backend a configuration names.
pub async fn connect(
    config: &Config,
    backend: &VectorBackendConfig,
) -> Result<Arc<dyn VectorBackend>> {
    backend.validate()?;
    match backend {
        VectorBackendConfig::Vectorize {
            account_id,
            index,
            api_token_env,
            api_base,
            timeout_seconds,
        } => {
            let token = backend_secret(config, api_token_env)?;
            Ok(Arc::new(VectorizeBackend::new(
                api_base,
                account_id,
                index,
                &token,
                Duration::from_secs(*timeout_seconds),
            )?))
        }
        VectorBackendConfig::Pgvector {
            url_env,
            table,
            timeout_seconds,
        } => {
            let url = backend_secret(config, url_env)?;
            Ok(Arc::new(
                PgVectorBackend::connect(
                    &url,
                    table,
                    config.embedding.dimension,
                    Duration::from_secs(*timeout_seconds),
                )
                .await?,
            ))
        }
    }
}

/// Search `store` through the configured backend. A backend that cannot be
/// reached now is still installed, as one whose every query fails, so
/// searches report themselves degraded instead of quietly scanning locally.
pub async fn configure_store(
    store: &Store,
    config: &Config,
    settings: &VectorBackendConfig,
) -> Result<()> {
    let timeout = match settings {
        VectorBackendConfig::Vectorize {
            timeout_seconds, ..
        }
        | VectorBackendConfig::Pgvector {
            timeout_seconds, ..
        } => Duration::from_secs(*timeout_seconds),
    };
    let backend = match connect(config, settings).await {
        Ok(backend) => backend,
        Err(error) => {
            tracing::warn!(%error, "the vector backend is unavailable; searches are lexical");
            Arc::new(Unavailable {
                name: match settings {
                    VectorBackendConfig::Vectorize { .. } => "vectorize",
                    VectorBackendConfig::Pgvector { .. } => "pgvector",
                },
                reason: bounded(&format!("{error:#}")),
            })
        }
    };
    store.configure_remote_vectors(Some(Arc::new(BlockingVectorSearch::new(backend, timeout)?)))
}

/// A backend that could not be reached when the store was opened.
struct Unavailable {
    name: &'static str,
    reason: String,
}

#[async_trait]
impl VectorBackend for Unavailable {
    fn name(&self) -> &'static str {
        self.name
    }

    fn max_top_k(&self) -> usize {
        1
    }

    fn max_batch(&self) -> usize {
        1
    }

    async fn upsert(&self, _records: &[RemoteVectorRecord]) -> Result<()> {
        bail!("vector backend unavailable: {}", self.reason)
    }

    async fn delete(&self, _ids: &[(String, String)]) -> Result<()> {
        bail!("vector backend unavailable: {}", self.reason)
    }

    async fn query(&self, _namespace: &str, _vector: &[f32], _top_k: usize) -> Result<Vec<String>> {
        bail!("vector backend unavailable: {}", self.reason)
    }
}

/// A [`VectorBackend`] behind the store's synchronous search interface. It
/// runs on its own small runtime, so the store can call it from any thread,
/// inside or outside an async context, and waits at most `timeout`.
pub struct BlockingVectorSearch {
    backend: Arc<dyn VectorBackend>,
    runtime: Option<tokio::runtime::Runtime>,
    timeout: Duration,
}

impl BlockingVectorSearch {
    pub fn new(backend: Arc<dyn VectorBackend>, timeout: Duration) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("cortana-vector-backend")
            .enable_all()
            .build()?;
        Ok(Self {
            backend,
            runtime: Some(runtime),
            timeout,
        })
    }
}

impl Drop for BlockingVectorSearch {
    fn drop(&mut self) {
        // Dropping a runtime blocks, which panics inside an async context.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl RemoteVectorSearch for BlockingVectorSearch {
    fn backend(&self) -> &str {
        self.backend.name()
    }

    fn max_top_k(&self) -> usize {
        self.backend.max_top_k()
    }

    fn query(&self, namespace: &str, vector: &[f32], top_k: usize) -> Result<Vec<String>> {
        let runtime = self
            .runtime
            .as_ref()
            .context("vector backend is shut down")?;
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let backend = Arc::clone(&self.backend);
        let namespace = namespace.to_owned();
        let vector = vector.to_vec();
        let timeout = self.timeout;
        runtime.spawn(async move {
            let result = tokio::time::timeout(timeout, backend.query(&namespace, &vector, top_k))
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("vector backend query timed out")));
            let _ = sender.send(result);
        });
        receiver
            .recv_timeout(self.timeout + Duration::from_secs(1))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("vector backend query timed out")))
    }
}

fn bounded(message: &str) -> String {
    message.chars().take(MAX_ERROR_CHARS).collect()
}

/// Cloudflare Vectorize over its REST API (v2).
pub struct VectorizeBackend {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl VectorizeBackend {
    pub fn new(
        api_base: &str,
        account_id: &str,
        index: &str,
        token: &str,
        timeout: Duration,
    ) -> Result<Self> {
        anyhow::ensure!(!token.trim().is_empty(), "Vectorize API token is empty");
        Ok(Self {
            client: provider_client_builder(api_base)
                .timeout(timeout)
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base: format!(
                "{}/accounts/{account_id}/vectorize/v2/indexes/{index}",
                api_base.trim_end_matches('/')
            ),
            token: token.trim().to_owned(),
        })
    }

    async fn call(&self, operation: &str, request: reqwest::RequestBuilder) -> Result<Value> {
        let response = request
            .bearer_auth(&self.token)
            .send()
            .await
            .with_context(|| format!("Vectorize {operation} request failed"))?;
        let status = response.status();
        let body = response
            .bytes()
            .await
            .with_context(|| format!("Vectorize {operation} response failed"))?;
        anyhow::ensure!(
            body.len() <= 16 * 1024 * 1024,
            "Vectorize {operation} response is too large"
        );
        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if !status.is_success() || value["success"] != Value::Bool(true) {
            let message = value["errors"]
                .as_array()
                .and_then(|errors| errors.first())
                .and_then(|error| error["message"].as_str())
                .unwrap_or("no error message");
            bail!(
                "Vectorize {operation} failed with HTTP {}: {}",
                status.as_u16(),
                bounded(message)
            );
        }
        Ok(value["result"].clone())
    }
}

#[async_trait]
impl VectorBackend for VectorizeBackend {
    fn name(&self) -> &'static str {
        "vectorize"
    }

    fn max_top_k(&self) -> usize {
        // The Vectorize limit for queries that return neither values nor
        // metadata.
        100
    }

    fn max_batch(&self) -> usize {
        500
    }

    async fn upsert(&self, records: &[RemoteVectorRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut body = String::new();
        for record in records {
            body.push_str(&serde_json::to_string(&json!({
                "id": record.remote_id,
                "values": record.vector,
                "namespace": record.namespace,
            }))?);
            body.push('\n');
        }
        self.call(
            "upsert",
            self.client
                .post(format!("{}/upsert", self.base))
                .header(reqwest::header::CONTENT_TYPE, "application/x-ndjson")
                .body(body),
        )
        .await?;
        Ok(())
    }

    async fn delete(&self, ids: &[(String, String)]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids = ids.iter().map(|(_, id)| id.as_str()).collect::<Vec<_>>();
        self.call(
            "delete",
            self.client
                .post(format!("{}/delete_by_ids", self.base))
                .json(&json!({ "ids": ids })),
        )
        .await?;
        Ok(())
    }

    async fn query(&self, namespace: &str, vector: &[f32], top_k: usize) -> Result<Vec<String>> {
        let result = self
            .call(
                "query",
                self.client
                    .post(format!("{}/query", self.base))
                    .json(&json!({
                        "vector": vector,
                        "topK": top_k.clamp(1, self.max_top_k()),
                        "namespace": namespace,
                        "returnValues": false,
                        "returnMetadata": "none",
                    })),
            )
            .await?;
        let matches = result["matches"]
            .as_array()
            .context("Vectorize query returned no matches list")?;
        Ok(matches
            .iter()
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect())
    }
}

/// PostgreSQL with pgvector: one table of (namespace, id, embedding).
pub struct PgVectorBackend {
    client: tokio_postgres::Client,
    table: String,
    dimension: usize,
}

/// Whether every host of a connection configuration is this machine.
fn local_only(config: &tokio_postgres::Config) -> bool {
    !config.get_hosts().is_empty()
        && config.get_hosts().iter().all(|host| match host {
            tokio_postgres::config::Host::Tcp(name) => {
                matches!(name.as_str(), "localhost" | "127.0.0.1" | "::1")
            }
            #[cfg(unix)]
            tokio_postgres::config::Host::Unix(_) => true,
        })
}

fn vector_literal(vector: &[f32]) -> Result<String> {
    anyhow::ensure!(
        vector.iter().all(|value| value.is_finite()),
        "vector has a non-finite value"
    );
    let mut text = String::with_capacity(vector.len() * 10 + 2);
    text.push('[');
    for (index, value) in vector.iter().enumerate() {
        if index > 0 {
            text.push(',');
        }
        text.push_str(&value.to_string());
    }
    text.push(']');
    Ok(text)
}

impl PgVectorBackend {
    /// Connect, and create the extension and table when missing. Hosts other
    /// than this machine are reached over TLS with the platform's
    /// certificate verification; plaintext is used only on loopback.
    pub async fn connect(
        url: &str,
        table: &str,
        dimension: usize,
        timeout: Duration,
    ) -> Result<Self> {
        anyhow::ensure!(
            (1..=16_000).contains(&dimension),
            "pgvector dimension must be between 1 and 16000"
        );
        anyhow::ensure!(
            !table.is_empty()
                && table.len() <= 63
                && table.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && table.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "pgvector table must be a plain SQL identifier"
        );
        let mut config: tokio_postgres::Config =
            url.parse().context("pgvector connection URL is invalid")?;
        config.connect_timeout(timeout);
        let client = if local_only(&config) {
            let (client, connection) = config
                .connect(tokio_postgres::NoTls)
                .await
                .context("could not connect to PostgreSQL")?;
            tokio::spawn(async move {
                if let Err(error) = connection.await {
                    tracing::warn!(%error, "pgvector connection closed");
                }
            });
            client
        } else {
            use rustls_platform_verifier::ConfigVerifierExt;
            let tls = rustls::ClientConfig::with_platform_verifier()
                .context("could not load the platform certificate verifier")?;
            let connector = tokio_postgres_rustls::MakeRustlsConnect::new(tls);
            config.ssl_mode(tokio_postgres::config::SslMode::Require);
            let (client, connection) = config
                .connect(connector)
                .await
                .context("could not connect to PostgreSQL over TLS")?;
            tokio::spawn(async move {
                if let Err(error) = connection.await {
                    tracing::warn!(%error, "pgvector connection closed");
                }
            });
            client
        };
        client
            .batch_execute(&format!(
                "CREATE EXTENSION IF NOT EXISTS vector;
                 CREATE TABLE IF NOT EXISTS {table} (
                     namespace text NOT NULL,
                     id text NOT NULL,
                     embedding vector({dimension}) NOT NULL,
                     PRIMARY KEY (namespace, id)
                 );"
            ))
            .await
            .context("could not prepare the pgvector table")?;
        Ok(Self {
            client,
            table: table.to_owned(),
            dimension,
        })
    }
}

#[async_trait]
impl VectorBackend for PgVectorBackend {
    fn name(&self) -> &'static str {
        "pgvector"
    }

    fn max_top_k(&self) -> usize {
        1_000
    }

    fn max_batch(&self) -> usize {
        500
    }

    async fn upsert(&self, records: &[RemoteVectorRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let statement = self
            .client
            .prepare(&format!(
                "INSERT INTO {} (namespace, id, embedding) VALUES ($1, $2, $3::text::vector)
                 ON CONFLICT (namespace, id) DO UPDATE SET embedding = excluded.embedding",
                self.table
            ))
            .await?;
        self.client.batch_execute("BEGIN").await?;
        let result = async {
            for record in records {
                anyhow::ensure!(
                    record.vector.len() == self.dimension,
                    "vector dimension {} does not match the pgvector table's {}",
                    record.vector.len(),
                    self.dimension
                );
                self.client
                    .execute(
                        &statement,
                        &[
                            &record.namespace,
                            &record.remote_id,
                            &vector_literal(&record.vector)?,
                        ],
                    )
                    .await?;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        match result {
            Ok(()) => self.client.batch_execute("COMMIT").await?,
            Err(error) => {
                let _ = self.client.batch_execute("ROLLBACK").await;
                return Err(error);
            }
        }
        Ok(())
    }

    async fn delete(&self, ids: &[(String, String)]) -> Result<()> {
        let statement = self
            .client
            .prepare(&format!(
                "DELETE FROM {} WHERE namespace = $1 AND id = $2",
                self.table
            ))
            .await?;
        for (namespace, id) in ids {
            self.client.execute(&statement, &[namespace, id]).await?;
        }
        Ok(())
    }

    async fn query(&self, namespace: &str, vector: &[f32], top_k: usize) -> Result<Vec<String>> {
        let limit = i64::try_from(top_k.clamp(1, self.max_top_k()))?;
        let rows = self
            .client
            .query(
                &format!(
                    "SELECT id FROM {} WHERE namespace = $1
                     ORDER BY embedding <=> $2::text::vector, id LIMIT $3",
                    self.table
                ),
                &[&namespace, &vector_literal(vector)?, &limit],
            )
            .await?;
        Ok(rows.iter().map(|row| row.get::<_, String>(0)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_backend_uses_the_credential_stored_in_the_private_env_file() {
        let backend: VectorBackendConfig = serde_json::from_value(json!({
            "kind": "vectorize",
            "account_id": "account",
            "index": "index",
            "api_token_env": "CORTANA_TEST_STORED_VECTOR_TOKEN",
        }))
        .unwrap();
        let mut config = Config::default();
        let error = connect(&config, &backend).await.err().unwrap();
        assert!(
            error
                .to_string()
                .contains("CORTANA_TEST_STORED_VECTOR_TOKEN")
        );
        config.environment.insert(
            "CORTANA_TEST_STORED_VECTOR_TOKEN".into(),
            "synthetic".into(),
        );
        assert_eq!(
            connect(&config, &backend).await.unwrap().name(),
            "vectorize"
        );
    }

    #[test]
    fn vector_literals_are_pgvector_text_and_refuse_non_finite_values() {
        assert_eq!(vector_literal(&[1.0, -0.5, 0.25]).unwrap(), "[1,-0.5,0.25]");
        assert!(vector_literal(&[f32::NAN]).is_err());
    }

    #[test]
    fn only_loopback_hosts_skip_tls() {
        let local: tokio_postgres::Config = "postgres://u@127.0.0.1:5432/db".parse().unwrap();
        let remote: tokio_postgres::Config = "postgres://u@db.example.test/db".parse().unwrap();
        let mixed: tokio_postgres::Config =
            "host=localhost,db.example.test user=u".parse().unwrap();
        assert!(local_only(&local));
        assert!(!local_only(&remote));
        assert!(!local_only(&mixed));
    }
}
