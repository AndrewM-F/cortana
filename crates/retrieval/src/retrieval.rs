use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use serde::Serialize;

use crate::embed::Embedder;
use crate::model::{Evidence, StoredChunk};
use crate::store::Store;

const INTERACTIVE_EMBEDDING_TIMEOUT: Duration = Duration::from_secs(5);
const INTERACTIVE_RERANKING_TIMEOUT: Duration = Duration::from_secs(5);
const NEIGHBOR_RADIUS: usize = 1;
pub(crate) const EXACT_CODE_SCORE_BONUS: f32 = 10.0;
const MAX_EXPANDED_CONTENT_BYTES: usize = 16 * 1024;
pub const MAX_QUERY_BYTES: usize = 16 * 1024;
/// Bump this when ranking inputs or weights change. It is included in query
/// cache keys so a new ranking policy cannot reuse an old answer.
pub const RETRIEVAL_RANKING_VERSION: &str = "cortana.retrieval.ranking.v2";
pub(crate) const RERANKER_FALLBACK_DETAIL: &str =
    "local model reranking unavailable; using local heuristic reranking";

// The tuning type and shared result cap live in cortana-core so `config` and
// `store` can reach them without an upward edge into this crate. The re-export
// keeps the historical `retrieval::` paths stable for every caller.
pub use crate::config::RetrievalTuning;
pub use crate::model::MAX_RESULT_LIMIT;

#[derive(Clone, Debug, Default, Serialize)]
pub struct RetrievalDiagnostics {
    pub contract_version: &'static str,
    pub candidate_limit: usize,
    pub semantic_candidates: usize,
    pub lexical_candidates: usize,
    pub fused_candidates: usize,
    pub deduplicated_candidates: usize,
    pub returned: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetrievalMode {
    Hybrid,
    LexicalFallback,
    RerankFallback,
}

impl RetrievalMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::LexicalFallback => "lexical-fallback",
            Self::RerankFallback => "rerank-fallback",
        }
    }
}

#[derive(Debug)]
pub struct RetrievalOutcome {
    pub evidence: Vec<Evidence>,
    pub mode: RetrievalMode,
    pub warning: Option<String>,
    pub diagnostics: RetrievalDiagnostics,
}

impl RetrievalOutcome {
    pub fn degraded(&self) -> bool {
        self.mode != RetrievalMode::Hybrid
    }
}

pub async fn retrieve_scoped(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
) -> Result<Vec<Evidence>> {
    Ok(retrieve_scoped_with_status(
        store,
        embedder,
        query,
        project,
        source,
        limit,
        principal_acl,
    )
    .await?
    .evidence)
}

pub async fn retrieve_scoped_with_status(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
) -> Result<RetrievalOutcome> {
    retrieve_with_timeout_status(
        store,
        embedder,
        query,
        project,
        source,
        limit,
        INTERACTIVE_EMBEDDING_TIMEOUT,
        principal_acl,
        RetrievalTuning::default(),
        false,
    )
    .await
}

#[cfg(test)]
pub async fn retrieve_sources_scoped(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    sources: &[String],
    limit: usize,
    principal_acl: &[String],
) -> Result<Vec<Evidence>> {
    Ok(retrieve_sources_scoped_with_status(
        store,
        embedder,
        query,
        project,
        sources,
        limit,
        principal_acl,
        RetrievalTuning::default(),
    )
    .await?
    .evidence)
}

#[allow(clippy::too_many_arguments)]
pub async fn retrieve_sources_scoped_with_status(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    sources: &[String],
    limit: usize,
    principal_acl: &[String],
    tuning: RetrievalTuning,
) -> Result<RetrievalOutcome> {
    retrieve_sources_with_symbol_policy(
        store,
        embedder,
        query,
        project,
        sources,
        limit,
        principal_acl,
        tuning,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn retrieve_sources_with_symbol_policy(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    sources: &[String],
    limit: usize,
    principal_acl: &[String],
    tuning: RetrievalTuning,
    allow_leading_identifier: bool,
) -> Result<RetrievalOutcome> {
    validate_query(query)?;
    let mut unique_sources = sources
        .iter()
        .map(|source| source.trim())
        .filter(|source| !source.is_empty())
        .collect::<Vec<_>>();
    unique_sources.sort_unstable();
    unique_sources.dedup();
    unique_sources.truncate(32);
    if unique_sources.is_empty() {
        return Ok(RetrievalOutcome {
            evidence: Vec::new(),
            mode: RetrievalMode::Hybrid,
            warning: None,
            diagnostics: RetrievalDiagnostics {
                contract_version: RETRIEVAL_RANKING_VERSION,
                ..RetrievalDiagnostics::default()
            },
        });
    }
    let (query_embedding, warning) =
        query_embedding(embedder, query, INTERACTIVE_EMBEDDING_TIMEOUT).await;
    let result_limit = limit.min(MAX_RESULT_LIMIT);
    let unique_sources = unique_sources
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let store = store.clone();
    let query = query.to_owned();
    let project = project.map(str::to_owned);
    let principal_acl = principal_acl.to_vec();
    let (fused, mut diagnostics, warning) = run_blocking(move || {
        let mut warning = warning;
        let mut fused = FusedEvidence::new();
        let mut diagnostics = RetrievalDiagnostics {
            contract_version: RETRIEVAL_RANKING_VERSION,
            ..RetrievalDiagnostics::default()
        };
        for source in &unique_sources {
            let rows = match rank_with_tuning(
                &store,
                &query,
                query_embedding.as_deref(),
                project.as_deref(),
                Some(source),
                result_limit,
                &principal_acl,
                tuning,
            ) {
                Ok(rows) => rows,
                Err(error) if query_embedding.is_some() => {
                    tracing::warn!(
                        %error,
                        "semantic source retrieval failed; using lexical retrieval"
                    );
                    warning = Some("semantic retrieval unavailable; using lexical retrieval");
                    rank_with_tuning(
                        &store,
                        &query,
                        None,
                        project.as_deref(),
                        Some(source),
                        result_limit,
                        &principal_acl,
                        tuning,
                    )?
                }
                Err(error) => return Err(error),
            };
            diagnostics.candidate_limit = diagnostics.candidate_limit.max(rows.1.candidate_limit);
            diagnostics.semantic_candidates += rows.1.semantic_candidates;
            diagnostics.lexical_candidates += rows.1.lexical_candidates;
            let evidence = promote_exact_code_symbols(
                &store,
                &query,
                project.as_deref(),
                Some(source),
                &principal_acl,
                result_limit,
                rows.0,
                allow_leading_identifier,
            )?;
            add_ranked(&mut fused, evidence);
        }
        Ok((fused, diagnostics, warning))
    })
    .await?;
    let mut rows = ranked_by_fused_score(fused);
    let fused_candidates = rows.len();
    rows.truncate(result_limit);
    diagnostics.fused_candidates = fused_candidates;
    diagnostics.returned = rows.len();
    Ok(RetrievalOutcome {
        evidence: rows,
        mode: if warning.is_some() {
            RetrievalMode::LexicalFallback
        } else {
            RetrievalMode::Hybrid
        },
        warning: warning.map(str::to_string),
        diagnostics,
    })
}

// The public tuned entry point mirrors the stable retrieval call shape while
// accepting the bounded policy inputs needed by evaluation and configuration.
#[allow(clippy::too_many_arguments)]
pub async fn retrieve_scoped_with_status_tuned(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
    tuning: RetrievalTuning,
) -> Result<RetrievalOutcome> {
    retrieve_with_timeout_status(
        store,
        embedder,
        query,
        project,
        source,
        limit,
        INTERACTIVE_EMBEDDING_TIMEOUT,
        principal_acl,
        tuning,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn retrieve_scoped_with_reranker(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
    tuning: RetrievalTuning,
    reranker: Option<&dyn crate::rerank::Reranker>,
) -> Result<RetrievalOutcome> {
    retrieve_scoped_with_reranking_policy(
        store,
        embedder,
        query,
        project,
        source,
        limit,
        principal_acl,
        tuning,
        reranker,
        INTERACTIVE_EMBEDDING_TIMEOUT,
        INTERACTIVE_RERANKING_TIMEOUT,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn retrieve_scoped_with_reranker_within(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
    tuning: RetrievalTuning,
    reranker: Option<&dyn crate::rerank::Reranker>,
    embedding_budget: Duration,
    reranking_budget: Duration,
) -> Result<RetrievalOutcome> {
    retrieve_scoped_with_reranking_policy(
        store,
        embedder,
        query,
        project,
        source,
        limit,
        principal_acl,
        tuning,
        reranker,
        embedding_budget,
        reranking_budget,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn retrieve_scoped_with_reranking_policy(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
    tuning: RetrievalTuning,
    reranker: Option<&dyn crate::rerank::Reranker>,
    embedding_budget: Duration,
    reranking_budget: Duration,
    interactive: bool,
) -> Result<RetrievalOutcome> {
    let limit = limit.min(MAX_RESULT_LIMIT);
    let candidates = if reranker.is_some() && limit > 0 {
        if interactive {
            limit.max(crate::rerank::MODEL_CANDIDATE_LIMIT)
        } else {
            MAX_RESULT_LIMIT
        }
    } else {
        limit
    };
    let outcome = retrieve_with_timeout_status(
        store,
        embedder,
        query,
        project,
        source,
        candidates,
        embedding_budget.min(INTERACTIVE_EMBEDDING_TIMEOUT),
        principal_acl,
        tuning,
        reranker.is_some() && interactive,
    )
    .await?;
    finish_model_reranking(
        store,
        principal_acl,
        query,
        outcome,
        limit,
        reranker,
        reranking_budget,
        tuning,
        interactive,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn retrieve_sources_scoped_with_reranker(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    sources: &[String],
    limit: usize,
    principal_acl: &[String],
    tuning: RetrievalTuning,
    reranker: Option<&dyn crate::rerank::Reranker>,
) -> Result<RetrievalOutcome> {
    let limit = limit.min(MAX_RESULT_LIMIT);
    let candidates = if reranker.is_some() && limit > 0 {
        limit.max(crate::rerank::MODEL_CANDIDATE_LIMIT)
    } else {
        limit
    };
    let outcome = retrieve_sources_with_symbol_policy(
        store,
        embedder,
        query,
        project,
        sources,
        candidates,
        principal_acl,
        tuning,
        reranker.is_some(),
    )
    .await?;
    finish_model_reranking(
        store,
        principal_acl,
        query,
        outcome,
        limit,
        reranker,
        INTERACTIVE_RERANKING_TIMEOUT,
        tuning,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn finish_model_reranking(
    store: &Store,
    principal_acl: &[String],
    query: &str,
    mut outcome: RetrievalOutcome,
    limit: usize,
    reranker: Option<&dyn crate::rerank::Reranker>,
    reranking_budget: Duration,
    tuning: RetrievalTuning,
    interactive: bool,
) -> Result<RetrievalOutcome> {
    if let Some(reranker) = reranker.filter(|_| !outcome.evidence.is_empty() && limit > 0) {
        let succeeded = {
            let rerank = async {
                if interactive {
                    let ids = outcome
                        .evidence
                        .iter()
                        .take(crate::rerank::MODEL_CANDIDATE_LIMIT)
                        .map(|item| item.chunk_id.clone())
                        .collect::<Vec<_>>();
                    let store = store.clone();
                    let principal_acl = principal_acl.to_vec();
                    let passages =
                        run_blocking(move || store.chunks_by_ids_scoped(&ids, &principal_acl))
                            .await?
                            .into_iter()
                            .map(|chunk| (chunk.id, chunk.content))
                            .collect();
                    crate::rerank::rerank_interactive_evidence(
                        reranker,
                        query,
                        &passages,
                        &mut outcome.evidence,
                        limit,
                    )
                    .await
                } else {
                    crate::rerank::rerank_evidence(reranker, query, &mut outcome.evidence, limit)
                        .await
                }
            };
            !reranking_budget.is_zero()
                && matches!(
                    tokio::time::timeout(
                        reranking_budget.min(INTERACTIVE_RERANKING_TIMEOUT),
                        rerank,
                    )
                    .await,
                    Ok(Ok(()))
                )
        };
        if !succeeded {
            if !tuning.reranker_enabled || outcome.mode == RetrievalMode::LexicalFallback {
                heuristic_rerank_evidence(query, &mut outcome.evidence);
            }
            if outcome.mode == RetrievalMode::Hybrid {
                outcome.mode = RetrievalMode::RerankFallback;
            }
            outcome.warning = Some(match outcome.warning {
                Some(warning) => format!("{warning}; {RERANKER_FALLBACK_DETAIL}"),
                None => RERANKER_FALLBACK_DETAIL.into(),
            });
        }
    }
    outcome.evidence.truncate(limit);
    outcome.diagnostics.returned = outcome.evidence.len();
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
async fn retrieve_with_timeout_status(
    store: &Store,
    embedder: &Arc<dyn Embedder>,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    embedding_timeout: Duration,
    principal_acl: &[String],
    tuning: RetrievalTuning,
    allow_leading_identifier: bool,
) -> Result<RetrievalOutcome> {
    validate_query(query)?;
    let (query_embedding, warning) = query_embedding(embedder, query, embedding_timeout).await;
    let tuning = tuning.bounded();
    let limit = limit.min(MAX_RESULT_LIMIT);
    let store = store.clone();
    let query = query.to_owned();
    let project = project.map(str::to_owned);
    let source = source.map(str::to_owned);
    let principal_acl = principal_acl.to_vec();
    let (evidence, diagnostics, warning) = run_blocking(move || {
        let mut warning = warning;
        let (evidence, diagnostics) = match rank_with_tuning(
            &store,
            &query,
            query_embedding.as_deref(),
            project.as_deref(),
            source.as_deref(),
            limit,
            &principal_acl,
            tuning,
        ) {
            Ok(result) => result,
            Err(error) if query_embedding.is_some() => {
                tracing::warn!(%error, "semantic retrieval failed; using lexical retrieval");
                warning = Some("semantic retrieval unavailable; using lexical retrieval");
                rank_with_tuning(
                    &store,
                    &query,
                    None,
                    project.as_deref(),
                    source.as_deref(),
                    limit,
                    &principal_acl,
                    tuning,
                )?
            }
            Err(error) => return Err(error),
        };
        let evidence = promote_exact_code_symbols(
            &store,
            &query,
            project.as_deref(),
            source.as_deref(),
            &principal_acl,
            limit,
            evidence,
            allow_leading_identifier,
        )?;
        Ok((evidence, diagnostics, warning))
    })
    .await?;
    let mode = if warning.is_some() {
        RetrievalMode::LexicalFallback
    } else {
        RetrievalMode::Hybrid
    };
    Ok(RetrievalOutcome {
        evidence,
        mode,
        warning: warning.map(str::to_string),
        diagnostics,
    })
}

/// Run synchronous store work on Tokio's blocking pool. Ranking performs
/// full-scope SQLite scans that take tens of milliseconds on a large corpus;
/// on an async worker they stall every other request scheduled there and keep
/// callers' deadline timers from firing. A panic in the closure is resumed
/// on the caller so failures look the same as before.
pub(crate) async fn run_blocking<T, F>(work: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => Err(anyhow::anyhow!("retrieval task was cancelled: {error}")),
    }
}

/// Whether `query` could equal a code symbol's name or qualified name: one
/// bounded token without whitespace that contains an identifier character.
fn could_name_a_symbol(query: &str) -> bool {
    let query = query.trim();
    !query.is_empty()
        && query.len() <= 256
        && !query.chars().any(char::is_whitespace)
        && query
            .chars()
            .any(|character| character.is_alphanumeric() || character == '_')
}

// Prose can start with a distinctive code identifier followed by context,
// such as "build_index cache refresh". Ordinary words keep the hybrid rank.
fn leading_code_identifier(query: &str) -> Option<&str> {
    let identifier = query.split_whitespace().next()?.trim_matches('`');
    let mut bytes = identifier.bytes();
    if !bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        || !could_name_a_symbol(identifier)
    {
        return None;
    }
    let mixed_case = identifier
        .bytes()
        .skip(1)
        .any(|byte| byte.is_ascii_uppercase())
        && identifier.bytes().any(|byte| byte.is_ascii_lowercase());
    (identifier.contains('_') || mixed_case).then_some(identifier)
}

#[allow(clippy::too_many_arguments)]
fn promote_exact_code_symbols(
    store: &Store,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    principal_acl: &[String],
    limit: usize,
    mut evidence: Vec<Evidence>,
    allow_leading_identifier: bool,
) -> Result<Vec<Evidence>> {
    let leading = !could_name_a_symbol(query);
    let query = if leading {
        let Some(identifier) = allow_leading_identifier
            .then_some(query)
            .and_then(leading_code_identifier)
        else {
            return Ok(evidence);
        };
        identifier
    } else {
        query
    };
    // Promotion is an enhancement: a corpus past the symbol-scan budget, or
    // any other symbol-index failure, must not fail the retrieval itself.
    let hits = match store.search_code_symbols(
        query,
        project,
        source,
        &crate::code_intelligence::CodeSymbolFilters::default(),
        principal_acl,
        limit.max(1),
    ) {
        Ok(hits) => hits,
        Err(error) => {
            tracing::debug!(%error, "exact code-symbol promotion skipped");
            return Ok(evidence);
        }
    };
    let exact = hits
        .into_iter()
        .filter(|hit| {
            hit.exact
                && (!leading
                    || (!hit.ambiguous
                        && hit.symbol.role == crate::code_intelligence::SymbolRole::Definition))
        })
        .collect::<Vec<_>>();
    if exact.is_empty() {
        return Ok(evidence);
    }
    for hit in exact.into_iter().rev() {
        let symbol = hit.symbol;
        let marker = serde_json::json!({
            "symbol_id": symbol.id,
            "qualified_name": symbol.qualified_name,
            "repository_id": symbol.repository_id,
            "revision": symbol.revision,
            "file": symbol.file,
            "span": symbol.span,
            "exact": true,
            "ambiguous": hit.ambiguous,
        });
        if let Some(position) = evidence.iter().position(|row| {
            row.source_id == symbol.file
                && (!leading
                    || (row.metadata["code"]["repository_id"].as_str()
                        == symbol.repository_id.as_deref()
                        && row.metadata["code"]["revision"].as_str() == symbol.revision.as_deref()))
        }) {
            let mut row = evidence.remove(position);
            row.score += EXACT_CODE_SCORE_BONUS;
            row.metadata["code_evidence"] = marker;
            evidence.insert(0, row);
            continue;
        }
        if leading {
            continue;
        }
        let Some(document) =
            store.code_document_in_source_scoped(&symbol.file, project, source, principal_acl)?
        else {
            continue;
        };
        if symbol.span.end_byte > document.content.len()
            || symbol.span.start_byte > symbol.span.end_byte
            || document.metadata["code"]["repository_id"].as_str()
                != symbol.repository_id.as_deref()
            || document.metadata["code"]["revision"].as_str() != symbol.revision.as_deref()
        {
            continue;
        }
        let mut start = symbol.span.start_byte.saturating_sub(512);
        while start > 0 && !document.content.is_char_boundary(start) {
            start -= 1;
        }
        let mut end = symbol
            .span
            .end_byte
            .saturating_add(512)
            .min(document.content.len());
        while end < document.content.len() && !document.content.is_char_boundary(end) {
            end += 1;
        }
        let mut metadata = sanitize_evidence_metadata(&document.metadata);
        metadata["code_evidence"] = marker;
        evidence.insert(
            0,
            Evidence {
                chunk_id: format!("symbol:{}", symbol.id),
                source: document.source,
                source_id: document.source_id,
                title: document.title,
                uri: document.uri,
                content: document.content[start..end].to_string(),
                score: EXACT_CODE_SCORE_BONUS,
                semantic_rank: None,
                lexical_rank: None,
                updated_at: document.updated_at,
                metadata,
            },
        );
    }
    let mut seen = HashSet::new();
    evidence.retain(|row| seen.insert(evidence_dedupe_key(row)));
    evidence.truncate(limit);
    Ok(evidence)
}

fn validate_query(query: &str) -> Result<()> {
    anyhow::ensure!(!query.trim().is_empty(), "query must not be empty");
    anyhow::ensure!(
        query.len() <= MAX_QUERY_BYTES,
        "query exceeds {MAX_QUERY_BYTES} bytes"
    );
    Ok(())
}

async fn query_embedding(
    embedder: &Arc<dyn Embedder>,
    query: &str,
    embedding_timeout: Duration,
) -> (Option<Vec<f32>>, Option<&'static str>) {
    // Keep the lexical query untouched, but collapse insignificant whitespace
    // before embedding so equivalent UI/MCP inputs reuse one cache entry.
    let embedding_query = query.split_whitespace().collect::<Vec<_>>().join(" ");
    match tokio::time::timeout(embedding_timeout, embedder.embed(&[embedding_query])).await {
        Ok(Ok(vectors)) => match vectors.into_iter().next() {
            // A zero vector is equally near to everything, so ranking by it
            // would return unrelated documents as if they matched.
            Some(vector)
                if vector.iter().all(|value| value.is_finite())
                    && vector.iter().any(|value| *value != 0.0) =>
            {
                (Some(vector), None)
            }
            None => {
                tracing::warn!("query embedding returned no vector; using lexical retrieval");
                (
                    None,
                    Some("query embedding unavailable; using lexical retrieval"),
                )
            }
            Some(_) => {
                tracing::warn!(
                    "query embedding returned an invalid vector; using lexical retrieval"
                );
                (
                    None,
                    Some("query embedding unavailable; using lexical retrieval"),
                )
            }
        },
        Ok(Err(error)) => {
            tracing::warn!(%error, "query embedding unavailable; using lexical retrieval");
            (
                None,
                Some("query embedding unavailable; using lexical retrieval"),
            )
        }
        Err(_) => {
            tracing::warn!(
                timeout_seconds = embedding_timeout.as_secs_f32(),
                "query embedding saturated; using lexical retrieval"
            );
            (
                None,
                Some("query embedding timed out; using lexical retrieval"),
            )
        }
    }
}

pub fn search(
    store: &Store,
    query: &str,
    query_embedding: &[f32],
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
) -> Result<Vec<Evidence>> {
    rank(
        store,
        query,
        Some(query_embedding),
        project,
        source,
        limit,
        &["*".into()],
    )
}

fn rank(
    store: &Store,
    query: &str,
    query_embedding: Option<&[f32]>,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
) -> Result<Vec<Evidence>> {
    Ok(rank_with_tuning(
        store,
        query,
        query_embedding,
        project,
        source,
        limit,
        principal_acl,
        RetrievalTuning::default(),
    )?
    .0)
}

// Keep the low-level ranking helper explicit: each scope and ranking input is
// independently audited and the call sites remain easy to compare in tests.
#[allow(clippy::too_many_arguments)]
fn rank_with_tuning(
    store: &Store,
    query: &str,
    query_embedding: Option<&[f32]>,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
    tuning: RetrievalTuning,
) -> Result<(Vec<Evidence>, RetrievalDiagnostics)> {
    let tuning = tuning.bounded();
    let candidate_limit = limit.saturating_mul(tuning.candidate_multiplier).max(32);
    let lexical_ids =
        || store.lexical_ids_scoped(query, project, source, candidate_limit, principal_acl);
    let (semantic, lexical) = match query_embedding {
        // The vector scan and the FTS ranking are independent reads, and the
        // store has two pooled readers: run them side by side so a hybrid
        // query costs the slower of the two instead of their sum (16k
        // documents: about 74 ms + 28 ms).
        Some(embedding) => std::thread::scope(|scope| {
            let lexical = scope.spawn(lexical_ids);
            let semantic = store.semantic_ids_scoped(
                embedding,
                project,
                source,
                candidate_limit,
                principal_acl,
            );
            let lexical = lexical
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (semantic, lexical)
        }),
        None => (Ok(Vec::new()), lexical_ids()),
    };
    let semantic = semantic?;
    let lexical = lexical?;
    let candidate_ids = semantic
        .iter()
        .map(|(id, _)| id.clone())
        .chain(lexical.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let chunks = store.chunks_by_ids_scoped(&candidate_ids, principal_acl)?;
    let semantic_ranks = semantic
        .iter()
        .enumerate()
        .map(|(rank, (id, _))| (id.clone(), rank + 1))
        .collect::<HashMap<_, _>>();
    let lexical_ranks = lexical
        .iter()
        .enumerate()
        .map(|(rank, id)| (id.clone(), rank + 1))
        .collect::<HashMap<_, _>>();
    let semantic_candidate_count = semantic_ranks.len();
    let lexical_candidate_count = lexical_ranks.len();
    let by_id = chunks
        .iter()
        .map(|chunk| (chunk.id.as_str(), chunk))
        .collect::<HashMap<_, _>>();
    let mut scores = HashMap::<String, f32>::new();
    for (id, rank) in &semantic_ranks {
        *scores.entry(id.clone()).or_default() += tuning.semantic_weight / (60.0 + *rank as f32);
    }
    for (id, rank) in &lexical_ranks {
        *scores.entry(id.clone()).or_default() += tuning.lexical_weight / (60.0 + *rank as f32);
    }
    let now = Utc::now();
    let idf_scores = idf_overlap(query, &chunks);
    let semantic_scores = semantic.into_iter().collect::<HashMap<_, _>>();
    let fused_candidate_count = scores.len();
    let rerank = tuning.reranker_enabled.then(|| local_reranker(query));
    let mut ranked = scores
        .into_iter()
        .filter_map(|(id, score)| {
            let chunk = by_id.get(id.as_str())?;
            let age_days = (now - chunk.updated_at).num_days().max(0) as f32;
            let recency = 1.0 / (1.0 + age_days / 180.0);
            let semantic = semantic_scores.get(&id).copied().unwrap_or_default();
            let idf = idf_scores.get(&id).copied().unwrap_or_default();
            let reranked = score + 0.01 * semantic.max(0.0) + tuning.idf_weight * idf;
            let recency_adjusted =
                reranked * (1.0 - tuning.recency_weight + tuning.recency_weight * recency);
            let score = if let Some(rerank) = &rerank {
                rerank(&chunk.title, &chunk.content, recency_adjusted)
            } else {
                recency_adjusted
            };
            Some((chunk, score))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            // HashMap-backed candidate collection has no stable iteration
            // order. Keep equal-score results deterministic for UI state,
            // answer caching, and agent replayability.
            .then_with(|| a.0.id.cmp(&b.0.id))
    });
    let ranked_candidate_count = ranked.len();
    let mut seen_documents = HashSet::new();
    let deduplicated = ranked
        .into_iter()
        .filter(|(chunk, _)| seen_documents.insert(dedupe_key(chunk)))
        .collect::<Vec<_>>();
    let deduplicated_candidates = ranked_candidate_count.saturating_sub(deduplicated.len());
    let selected = deduplicated.into_iter().take(limit).collect::<Vec<_>>();
    let selected_ids = selected
        .iter()
        .map(|(chunk, _)| chunk.id.clone())
        .collect::<Vec<_>>();
    let neighboring_content = store.neighboring_content_scoped(
        &selected_ids,
        NEIGHBOR_RADIUS,
        MAX_EXPANDED_CONTENT_BYTES,
        principal_acl,
    )?;
    let evidence = selected
        .into_iter()
        .map(|(chunk, score)| {
            evidence(
                chunk,
                neighboring_content.get(&chunk.id),
                score,
                &semantic_ranks,
                &lexical_ranks,
            )
        })
        .collect::<Vec<_>>();
    let returned = evidence.len();
    Ok((
        evidence,
        RetrievalDiagnostics {
            contract_version: RETRIEVAL_RANKING_VERSION,
            candidate_limit,
            semantic_candidates: semantic_candidate_count,
            lexical_candidates: lexical_candidate_count,
            fused_candidates: fused_candidate_count,
            deduplicated_candidates,
            returned,
        },
    ))
}

/// Apply a small deterministic second-pass score to the bounded candidate set.
/// This deliberately uses only local title/content terms, so enabling it never
/// introduces provider latency, secrets, or a new failure mode. The boost is
/// capped and is included in the ranking version/cache key through tuning.
fn local_reranker(query: &str) -> impl Fn(&str, &str, f32) -> f32 {
    let normalized_query = query.split_whitespace().collect::<Vec<_>>().join(" ");
    let terms = tokenize(&normalized_query);
    let query_lower = normalized_query.to_ascii_lowercase();
    move |title, content, score| {
        if query_lower.is_empty() {
            return score;
        }
        let title = title.to_ascii_lowercase();
        let content = content.to_ascii_lowercase();
        let phrase_boost = if content.contains(&query_lower) {
            0.08
        } else {
            0.0
        };
        let title_boost = if title.contains(&query_lower) {
            0.06
        } else {
            0.0
        };
        let exact_term_count = terms
            .iter()
            .filter(|term| title.contains(term.as_str()) || content.contains(term.as_str()))
            .count()
            .min(16);
        let coverage_boost = (exact_term_count as f32 * 0.01).min(0.16);
        score + phrase_boost + title_boost + coverage_boost
    }
}

pub(crate) fn heuristic_rerank_evidence(query: &str, evidence: &mut Vec<Evidence>) {
    let rerank = local_reranker(query);
    let mut ranked: Vec<_> = evidence
        .drain(..)
        .map(|item| {
            let score = rerank(&item.title, &item.content, item.score);
            (item, score)
        })
        .collect();
    ranked.sort_by(|left, right| right.1.total_cmp(&left.1));
    evidence.extend(ranked.into_iter().map(|(item, _)| item));
}

fn dedupe_key(chunk: &StoredChunk) -> (&str, &str) {
    (
        chunk.source.as_str(),
        chunk.uri.as_deref().unwrap_or(chunk.source_id.as_str()),
    )
}

/// Reciprocal-rank fusion accumulator keyed by document, so the same document
/// reached through different chunks or result sets is boosted once instead of
/// occupying several slots.
pub(crate) type FusedEvidence = HashMap<String, (Evidence, f32)>;

const RRF_K: f32 = 60.0;

/// Add one ranked result set. A document keeps its first (best-ranked) chunk
/// and accumulates the reciprocal rank of every appearance.
pub(crate) fn add_ranked(fused: &mut FusedEvidence, rows: Vec<Evidence>) {
    for (rank, evidence) in rows.into_iter().enumerate() {
        let contribution = 1.0 / (RRF_K + rank as f32 + 1.0);
        fused
            .entry(evidence_dedupe_key(&evidence))
            .and_modify(|(_, score)| *score += contribution)
            .or_insert((evidence, contribution));
    }
}

/// Fused rows, best first, with the fused score as each row's score.
pub(crate) fn ranked_by_fused_score(fused: FusedEvidence) -> Vec<Evidence> {
    let mut rows = fused
        .into_values()
        .map(|(mut evidence, fused_score)| {
            evidence.score = fused_score;
            evidence
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.chunk_id.cmp(&right.chunk_id))
    });
    rows
}

fn evidence_dedupe_key(evidence: &Evidence) -> String {
    format!(
        "{}\u{0}{}",
        evidence.source,
        evidence.uri.as_deref().unwrap_or(&evidence.source_id)
    )
}

fn idf_overlap(query: &str, chunks: &[StoredChunk]) -> HashMap<String, f32> {
    let query_terms = tokenize(query);
    if query_terms.is_empty() || chunks.is_empty() {
        return HashMap::new();
    }
    // Keep only terms that can affect this query's score. Ordinary lowercase
    // ASCII words are borrowed. Use the same normalization and weight order
    // as for the query.
    let chunk_terms = chunks
        .iter()
        .map(|chunk| {
            normalized_terms(&chunk.title)
                .chain(normalized_terms(&chunk.content))
                .filter_map(|term| query_terms.get(term.as_ref()).map(String::as_str))
                .collect::<HashSet<_>>()
        })
        .collect::<Vec<_>>();
    let mut document_frequency = HashMap::<&str, usize>::new();
    for term in &query_terms {
        document_frequency.insert(
            term,
            chunk_terms
                .iter()
                .filter(|terms| terms.contains(term.as_str()))
                .count(),
        );
    }
    let count = chunks.len() as f32;
    let weights = query_terms
        .iter()
        .map(|term| {
            let frequency = *document_frequency.get(term.as_str()).unwrap_or(&0) as f32;
            (term, ((count + 1.0) / (frequency + 1.0)).ln() + 1.0)
        })
        .collect::<Vec<_>>();
    let denominator = weights.iter().map(|(_, weight)| *weight).sum::<f32>();
    chunks
        .iter()
        .zip(chunk_terms)
        .map(|(chunk, terms)| {
            let matched = weights
                .iter()
                .filter(|(term, _)| terms.contains(term.as_str()))
                .map(|(_, weight)| *weight)
                .sum::<f32>();
            (chunk.id.clone(), matched / denominator)
        })
        .collect()
}

fn tokenize(value: &str) -> HashSet<String> {
    normalized_terms(value)
        .map(std::borrow::Cow::into_owned)
        .collect()
}

fn normalized_terms(value: &str) -> impl Iterator<Item = std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;

    const STOPWORDS: [&str; 32] = [
        "a", "an", "and", "are", "be", "can", "did", "do", "does", "for", "from", "how", "i", "in",
        "is", "it", "my", "of", "on", "or", "our", "should", "the", "this", "to", "was", "were",
        "what", "when", "with", "you", "your",
    ];
    value
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|token| token.len() > 1)
        .map(|token| {
            if token
                .bytes()
                .all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase())
            {
                Cow::Borrowed(token)
            } else {
                Cow::Owned(token.to_lowercase())
            }
        })
        .filter(|token| !STOPWORDS.contains(&token.as_ref()))
        .map(|token| {
            if token.len() > 4 && token.ends_with("ly") {
                let length = token.len() - 2;
                match token {
                    Cow::Borrowed(word) => Cow::Borrowed(&word[..length]),
                    Cow::Owned(mut word) => {
                        word.truncate(length);
                        Cow::Owned(word)
                    }
                }
            } else {
                token
            }
        })
}

fn evidence(
    chunk: &StoredChunk,
    expanded_content: Option<&String>,
    score: f32,
    semantic: &HashMap<String, usize>,
    lexical: &HashMap<String, usize>,
) -> Evidence {
    Evidence {
        chunk_id: chunk.id.clone(),
        source: chunk.source.clone(),
        source_id: chunk.source_id.clone(),
        title: chunk.title.clone(),
        uri: chunk.uri.clone(),
        content: expanded_content
            .cloned()
            .unwrap_or_else(|| chunk.content.clone()),
        score,
        semantic_rank: semantic.get(&chunk.id).copied(),
        lexical_rank: lexical.get(&chunk.id).copied(),
        updated_at: chunk.updated_at,
        metadata: sanitize_evidence_metadata(&chunk.metadata),
    }
}

const MAX_EVIDENCE_METADATA_BYTES: usize = 16 * 1024;
const MAX_EVIDENCE_METADATA_DEPTH: usize = 8;
const MAX_EVIDENCE_METADATA_ITEMS: usize = 64;
const MAX_EVIDENCE_METADATA_STRING_BYTES: usize = 4 * 1024;

pub fn sanitize_evidence_metadata(value: &serde_json::Value) -> serde_json::Value {
    fn sensitive(key: &str) -> bool {
        let key = key
            .chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>();
        [
            "accesskey",
            "apikey",
            "authorization",
            "cookie",
            "credential",
            "password",
            "privatekey",
            "refreshtoken",
            "secret",
            "token",
        ]
        .iter()
        .any(|marker| key.contains(marker))
    }

    fn visit(value: &serde_json::Value, depth: usize) -> serde_json::Value {
        if depth >= MAX_EVIDENCE_METADATA_DEPTH {
            return serde_json::Value::String("[truncated]".into());
        }
        match value {
            serde_json::Value::Object(map) => serde_json::Value::Object(
                map.iter()
                    .filter(|(key, _)| !sensitive(key))
                    .take(MAX_EVIDENCE_METADATA_ITEMS)
                    .map(|(key, value)| (key.clone(), visit(value, depth + 1)))
                    .collect(),
            ),
            serde_json::Value::Array(values) => serde_json::Value::Array(
                values
                    .iter()
                    .take(MAX_EVIDENCE_METADATA_ITEMS)
                    .map(|value| visit(value, depth + 1))
                    .collect(),
            ),
            serde_json::Value::String(value) => serde_json::Value::String(
                value
                    .char_indices()
                    .take_while(|(index, _)| *index < MAX_EVIDENCE_METADATA_STRING_BYTES)
                    .map(|(_, character)| character)
                    .collect(),
            ),
            _ => value.clone(),
        }
    }

    let sanitized = visit(value, 0);
    if serde_json::to_vec(&sanitized)
        .is_ok_and(|encoded| encoded.len() <= MAX_EVIDENCE_METADATA_BYTES)
    {
        sanitized
    } else {
        serde_json::json!({"metadata_truncated": true})
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use anyhow::bail;
    use async_trait::async_trait;
    use chrono::Utc;
    use serde_json::json;
    use tempfile::tempdir;

    use super::*;
    use crate::model::Document;

    struct UnavailableEmbedder;
    struct InvalidEmbedder;
    struct SlowEmbedder;
    struct CountingEmbedder(Arc<AtomicUsize>);
    struct RecordingEmbedder(Arc<Mutex<Vec<String>>>);

    #[async_trait]
    impl Embedder for UnavailableEmbedder {
        fn fingerprint(&self) -> String {
            "unavailable:2".into()
        }

        async fn embed(&self, _input: &[String]) -> Result<Vec<Vec<f32>>> {
            bail!("embedding backend unavailable")
        }
    }

    #[async_trait]
    impl Embedder for InvalidEmbedder {
        fn fingerprint(&self) -> String {
            "invalid:0".into()
        }

        async fn embed(&self, _input: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(vec![vec![f32::NAN]])
        }
    }

    #[async_trait]
    impl Embedder for SlowEmbedder {
        fn fingerprint(&self) -> String {
            "slow:2".into()
        }

        async fn embed(&self, _input: &[String]) -> Result<Vec<Vec<f32>>> {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(vec![vec![1.0, 0.0]])
        }
    }

    #[async_trait]
    impl Embedder for CountingEmbedder {
        fn fingerprint(&self) -> String {
            "counting:2".into()
        }

        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(input.iter().map(|_| vec![1.0, 0.0]).collect())
        }
    }

    #[async_trait]
    impl Embedder for RecordingEmbedder {
        fn fingerprint(&self) -> String {
            "recording:2".into()
        }

        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            self.0
                .lock()
                .expect("recording lock")
                .extend(input.iter().cloned());
            Ok(input.iter().map(|_| vec![1.0, 0.0]).collect())
        }
    }

    fn chunk(id: &str, title: &str, content: &str) -> StoredChunk {
        StoredChunk {
            id: id.into(),
            source: "test".into(),
            source_id: id.into(),
            title: title.into(),
            uri: None,
            content: content.into(),
            acl: Vec::new(),
            embedding: vec![1.0, 0.0],
            updated_at: Utc::now(),
            metadata: serde_json::Value::Null,
            strategy: None,
            parent_key: None,
            previous_key: None,
            next_key: None,
        }
    }

    #[test]
    fn idf_overlap_counts_each_matching_term_once_and_preserves_normalization() {
        let chunks = [
            chunk("all", "FAST ΟΣ", "fast fast speedily and unrelated content"),
            chunk("common", "fast", "fast FAST"),
            chunk("none", "Elsewhere", "unrelated text"),
        ];
        let scores = idf_overlap("fast ΟΣ speedily and", &chunks);
        let common = (4.0_f32 / 3.0).ln() + 1.0;
        let rare = (4.0_f32 / 2.0).ln() + 1.0;
        assert_eq!(scores["all"], 1.0);
        assert!((scores["common"] - common / (common + 2.0 * rare)).abs() < 1e-6);
        assert_eq!(scores["none"], 0.0);
        assert!(idf_overlap("and the", &chunks).is_empty());
        // Stopwords are removed before suffix stemming, just as before.
        assert_eq!(
            idf_overlap("withly", &[chunk("match", "", "withly")])["match"],
            1.0
        );
        assert_eq!(
            idf_overlap("withly", &[chunk("miss", "", "with")])["miss"],
            0.0
        );
        assert_eq!(
            tokenize("ΟΔΥΣΣΕΎΣ").into_iter().collect::<Vec<_>>(),
            ["οδυσσεύς"]
        );
    }

    #[test]
    fn idf_overlap_rewards_rare_exact_terms() {
        let chunks = vec![
            chunk("specific", "Qwen setup", "qwen embeddings cache"),
            chunk("general", "Embedding setup", "embeddings cache"),
            chunk("other", "Unrelated", "release checklist"),
        ];
        let scores = idf_overlap("qwen embeddings", &chunks);
        assert!(scores["specific"] > scores["general"]);
        assert_eq!(scores["other"], 0.0);
    }

    #[test]
    fn canonical_uri_deduplicates_source_records() {
        let mut first = chunk("message-1", "First", "same thread");
        first.source = "gmail".into();
        first.uri = Some("https://mail.google.com/mail/u/0/#all/thread-1".into());
        let mut second = chunk("message-2", "Second", "same thread");
        second.source = "gmail".into();
        second.uri.clone_from(&first.uri);

        assert_eq!(dedupe_key(&first), dedupe_key(&second));
    }

    #[test]
    fn evidence_metadata_is_secret_free_and_bounded() {
        let metadata = json!({
            "repository": "safe",
            "access_token": "must-not-escape",
            "apiKey": "camel-api-secret",
            "privateKey": "camel-private-secret",
            "nested": {"client_secret": "hidden", "branch": "main"},
            "large": "x".repeat(MAX_EVIDENCE_METADATA_BYTES * 2),
        });
        let sanitized = sanitize_evidence_metadata(&metadata);
        let encoded = serde_json::to_string(&sanitized).expect("metadata JSON");
        assert!(!encoded.contains("must-not-escape"));
        assert!(!encoded.contains("hidden"));
        assert!(!encoded.contains("camel-api-secret"));
        assert!(!encoded.contains("camel-private-secret"));
        assert!(encoded.len() <= MAX_EVIDENCE_METADATA_BYTES);
    }

    #[tokio::test]
    async fn unavailable_embeddings_fall_back_to_lexical_evidence() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let document = Document {
            source: "notes".into(),
            source_id: "qwen-runbook".into(),
            title: "Qwen runbook".into(),
            content: "Cortana owns the Qwen embedding service.".into(),
            uri: None,
            updated_at: Utc::now(),
            project: "cortana".into(),
            acl: Vec::new(),
            metadata: json!({}),
        };
        store
            .upsert(
                &document,
                &[(
                    "Cortana owns the Qwen embedding service.".into(),
                    vec![1.0, 0.0],
                )],
            )
            .expect("upsert");

        let outcome = retrieve_scoped_with_status(
            &store,
            &(Arc::new(UnavailableEmbedder) as Arc<dyn Embedder>),
            "Qwen",
            Some("cortana"),
            None,
            10,
            &["*".into()],
        )
        .await
        .expect("lexical fallback");

        assert_eq!(outcome.mode, RetrievalMode::LexicalFallback);
        assert_eq!(
            outcome.warning.as_deref(),
            Some("query embedding unavailable; using lexical retrieval")
        );
        let evidence = outcome.evidence;
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].title, "Qwen runbook");
        assert_eq!(evidence[0].semantic_rank, None);
        assert_eq!(evidence[0].lexical_rank, Some(1));
    }

    #[tokio::test]
    async fn exact_code_symbol_is_promoted_with_canonical_span_metadata() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let content = "fn unrelated() {}\npub fn exact_symbol() -> usize { 7 }\n";
        let document = Document {
            source: "code".into(),
            source_id: "repo:src/lib.rs".into(),
            title: "src/lib.rs".into(),
            content: content.into(),
            uri: Some("cortana://code/repo/src/lib.rs".into()),
            updated_at: Utc::now(),
            project: "cortana".into(),
            acl: vec!["work".into()],
            metadata: json!({"code": {
                "repository_id": "repo",
                "revision": "abc:main:committed"
            }}),
        };
        store
            .upsert(&document, &[(content.into(), vec![1.0, 0.0])])
            .expect("upsert");
        let outcome = retrieve_scoped_with_status(
            &store,
            &(Arc::new(UnavailableEmbedder) as Arc<dyn Embedder>),
            "exact_symbol",
            Some("cortana"),
            Some("code"),
            10,
            &["work".into()],
        )
        .await
        .expect("code retrieval");
        assert_eq!(outcome.evidence[0].source_id, "repo:src/lib.rs");
        assert_eq!(
            outcome.evidence[0].metadata["code_evidence"]["qualified_name"],
            "exact_symbol"
        );
        assert_eq!(outcome.evidence[0].metadata["code_evidence"]["exact"], true);
        assert!(outcome.evidence[0].content.contains("pub fn exact_symbol"));
    }

    #[test]
    fn leading_code_identifier_leaves_ordinary_prose_unpinned() {
        for (query, identifier) in [
            ("CacheSnapshot refresh behavior", "CacheSnapshot"),
            ("_read_blob validation path", "_read_blob"),
            ("`build_index` retry behavior", "build_index"),
        ] {
            assert_eq!(leading_code_identifier(query), Some(identifier));
        }
        for query in [
            "How does cache work?",
            "HTTP transport",
            "collect entries",
            "",
        ] {
            assert_eq!(leading_code_identifier(query), None);
        }
    }

    #[test]
    fn only_single_identifier_tokens_reach_the_symbol_scan() {
        for query in ["exact_symbol", "crate::store::Store", "Foo.bar", "x"] {
            assert!(could_name_a_symbol(query), "{query}");
        }
        for query in ["", "   ", "how does sync work", "a b", "---", "::"] {
            assert!(!could_name_a_symbol(query), "{query:?}");
        }
        assert!(!could_name_a_symbol(&"a".repeat(257)));
    }

    #[tokio::test]
    async fn a_failing_symbol_scan_leaves_retrieval_intact() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let evidence = vec![Evidence {
            chunk_id: "chunk".into(),
            source: "notes".into(),
            source_id: "note".into(),
            title: "Note".into(),
            uri: None,
            content: "body".into(),
            score: 1.0,
            semantic_rank: None,
            lexical_rank: Some(1),
            updated_at: Utc::now(),
            metadata: json!({}),
        }];
        // A corrupt code index makes the symbol scan fail; the evidence that
        // ranking already found must come back unchanged.
        rusqlite::Connection::open(directory.path().join("store.sqlite3"))
            .expect("second connection")
            .execute_batch("DROP TABLE code_indexes")
            .expect("break the code index");
        let promoted = promote_exact_code_symbols(
            &store,
            "exact_symbol",
            None,
            None,
            &["work".into()],
            10,
            evidence.clone(),
            false,
        )
        .expect("promotion is best-effort");
        assert_eq!(promoted.len(), 1);
        assert_eq!(promoted[0].chunk_id, "chunk");
    }

    #[tokio::test]
    async fn selected_evidence_includes_bounded_neighboring_context() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let document = Document {
            source: "notes".into(),
            source_id: "decision-record".into(),
            title: "Architecture decision".into(),
            content: "before context decision phrase after context".into(),
            uri: None,
            updated_at: Utc::now(),
            project: "cortana".into(),
            acl: vec!["work".into()],
            metadata: json!({}),
        };
        store
            .upsert(
                &document,
                &[
                    ("before context".into(), vec![1.0, 0.0]),
                    ("decision phrase".into(), vec![1.0, 0.0]),
                    ("after context".into(), vec![1.0, 0.0]),
                ],
            )
            .expect("upsert");

        let evidence = retrieve_scoped(
            &store,
            &(Arc::new(UnavailableEmbedder) as Arc<dyn Embedder>),
            "decision phrase",
            Some("cortana"),
            None,
            10,
            &["work".into()],
        )
        .await
        .expect("expanded lexical evidence");

        assert_eq!(evidence.len(), 1);
        assert_eq!(
            evidence[0].content,
            "before context\n\ndecision phrase\n\nafter context"
        );
    }

    /// Prefers the text that names the restart command and records its input.
    struct RecordingReranker(std::sync::Mutex<Vec<String>>);

    #[async_trait]
    impl crate::rerank::Reranker for RecordingReranker {
        async fn rerank(
            &self,
            _query: &str,
            documents: &[String],
        ) -> Result<Vec<crate::rerank::RerankedDocument>> {
            *self.0.lock().expect("lock") = documents.to_vec();
            Ok((0..documents.len())
                .map(|index| crate::rerank::RerankedDocument { index, score: 0.0 })
                .collect())
        }

        fn fingerprint(&self) -> String {
            "recording".into()
        }
    }

    #[tokio::test]
    async fn the_interactive_reranker_judges_the_passage_that_matched() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let passages = [
            "Holiday schedule for the office. ".repeat(30),
            "Restart the gateway with the blue switch. ".repeat(20),
            "Lunch menu. ".repeat(30),
        ];
        let document = Document {
            source: "notes".into(),
            source_id: "handbook".into(),
            title: "Handbook".into(),
            content: passages.join("\n\n"),
            uri: None,
            updated_at: Utc::now(),
            project: "cortana".into(),
            acl: vec!["work".into()],
            metadata: json!({}),
        };
        store
            .upsert(
                &document,
                &passages
                    .iter()
                    .map(|passage| (passage.clone(), vec![1.0, 0.0]))
                    .collect::<Vec<_>>(),
            )
            .expect("upsert");
        let reranker = RecordingReranker(Default::default());

        let outcome = retrieve_scoped_with_reranker(
            &store,
            &(Arc::new(UnavailableEmbedder) as Arc<dyn Embedder>),
            "restart gateway switch",
            Some("cortana"),
            None,
            5,
            &["work".into()],
            RetrievalTuning::default(),
            Some(&reranker),
        )
        .await
        .expect("retrieve");

        assert_eq!(outcome.evidence.len(), 1);
        let judged = reranker.0.lock().expect("lock").clone();
        assert!(
            judged[0].starts_with("Handbook\nRestart the gateway"),
            "{judged:?}"
        );
    }

    #[tokio::test]
    async fn multi_source_retrieval_embeds_once_and_fuses_scoped_results() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        for source in ["code-work", "code-personal"] {
            let document = Document {
                source: source.into(),
                source_id: format!("{source}-runbook"),
                title: format!("{source} runbook"),
                content: "shared symbol implementation".into(),
                uri: Some(format!("file:///{source}/runbook.rs")),
                updated_at: Utc::now(),
                project: "cortana".into(),
                acl: vec!["work".into()],
                metadata: json!({}),
            };
            store
                .upsert(
                    &document,
                    &[("shared symbol implementation".into(), vec![1.0, 0.0])],
                )
                .expect("upsert");
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let embedder: Arc<dyn Embedder> = Arc::new(CountingEmbedder(calls.clone()));

        let empty = retrieve_sources_scoped(
            &store,
            &embedder,
            "shared symbol",
            Some("cortana"),
            &[],
            10,
            &["work".into()],
        )
        .await
        .expect("empty source group");
        assert!(empty.is_empty());
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        let evidence = retrieve_sources_scoped(
            &store,
            &embedder,
            "shared symbol",
            Some("cortana"),
            &["code-personal".into(), "code-work".into()],
            10,
            &["work".into()],
        )
        .await
        .expect("multi-source retrieval");

        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(evidence.len(), 2);
        assert!(evidence.iter().all(|item| item.score > 0.0));
    }

    #[tokio::test]
    async fn query_embedding_collapses_insignificant_whitespace_for_cache_reuse() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let queries = Arc::new(Mutex::new(Vec::new()));
        let embedder: Arc<dyn Embedder> = Arc::new(RecordingEmbedder(queries.clone()));

        retrieve_sources_scoped(
            &store,
            &embedder,
            "  release\n\tplaybook  ",
            None,
            &["notes".into()],
            10,
            &["*".into()],
        )
        .await
        .expect("retrieval with no indexed rows");

        assert_eq!(
            queries.lock().expect("recording lock").as_slice(),
            ["release playbook"]
        );
    }

    #[tokio::test]
    async fn oversized_queries_fail_before_calling_the_embedding_provider() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let calls = Arc::new(AtomicUsize::new(0));
        let embedder: Arc<dyn Embedder> = Arc::new(CountingEmbedder(calls.clone()));

        let error = retrieve_scoped(
            &store,
            &embedder,
            &"x".repeat(MAX_QUERY_BYTES + 1),
            None,
            None,
            10,
            &["*".into()],
        )
        .await
        .expect_err("oversized query");

        assert!(error.to_string().contains("query exceeds"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn saturated_embeddings_respect_the_interactive_latency_budget() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let document = Document {
            source: "notes".into(),
            source_id: "release-runbook".into(),
            title: "Release runbook".into(),
            content: "Use the blue green release procedure.".into(),
            uri: None,
            updated_at: Utc::now(),
            project: "cortana".into(),
            acl: Vec::new(),
            metadata: json!({}),
        };
        store
            .upsert(
                &document,
                &[(
                    "Use the blue green release procedure.".into(),
                    vec![1.0, 0.0],
                )],
            )
            .expect("upsert");

        let evidence = retrieve_with_timeout_status(
            &store,
            &(Arc::new(SlowEmbedder) as Arc<dyn Embedder>),
            "blue green",
            Some("cortana"),
            None,
            10,
            Duration::from_millis(1),
            &["*".into()],
            RetrievalTuning::default(),
            false,
        )
        .await
        .expect("timeout fallback")
        .evidence;

        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].semantic_rank, None);
        assert_eq!(evidence[0].lexical_rank, Some(1));
    }

    #[tokio::test]
    async fn invalid_embedding_vectors_fall_back_without_failing_the_query() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let document = Document {
            source: "notes".into(),
            source_id: "invalid-vector-runbook".into(),
            title: "Invalid vector runbook".into(),
            content: "Lexical fallback remains available.".into(),
            uri: None,
            updated_at: Utc::now(),
            project: "cortana".into(),
            acl: Vec::new(),
            metadata: json!({}),
        };
        store
            .upsert(
                &document,
                &[("Lexical fallback remains available.".into(), vec![1.0, 0.0])],
            )
            .expect("upsert");

        let outcome = retrieve_scoped_with_status(
            &store,
            &(Arc::new(InvalidEmbedder) as Arc<dyn Embedder>),
            "fallback",
            Some("cortana"),
            None,
            10,
            &["*".into()],
        )
        .await
        .expect("invalid vector fallback");

        assert_eq!(outcome.mode, RetrievalMode::LexicalFallback);
        assert_eq!(outcome.evidence.len(), 1);
        assert_eq!(outcome.evidence[0].semantic_rank, None);
        assert_eq!(outcome.evidence[0].lexical_rank, Some(1));
        assert!(outcome.diagnostics.candidate_limit >= 32);
    }

    #[test]
    fn tuning_is_bounded_and_cache_safe() {
        let tuning = RetrievalTuning {
            candidate_multiplier: 999,
            semantic_weight: -1.0,
            lexical_weight: 9.0,
            idf_weight: f32::NAN,
            recency_weight: 2.0,
            reranker_enabled: true,
            minimum_fused_score: None,
        }
        .bounded();
        assert_eq!(tuning.candidate_multiplier, 32);
        assert_eq!(tuning.semantic_weight, 0.0);
        assert_eq!(tuning.lexical_weight, 4.0);
        assert_eq!(tuning.idf_weight, 0.08);
        assert_eq!(tuning.recency_weight, 1.0);
        assert!(tuning.reranker_enabled);
    }

    #[test]
    #[ignore = "benchmark; run explicitly in release mode"]
    fn local_reranker_benchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        let query = "  Project   launch\tplan for kernel latency and cache updates ";
        let candidates = (0..128)
            .map(|i| {
                let title = format!("Project {i} launch");
                let content = format!(
                    "Kernel latency report {i}. {}",
                    "A cache update for this project. ".repeat(16)
                );
                (title, content)
            })
            .collect::<Vec<_>>();
        for count in [8, 32, 128] {
            let mut times = Vec::new();
            for _ in 0..101 {
                let start = Instant::now();
                for _ in 0..16 {
                    let rerank = local_reranker(black_box(query));
                    for (title, content) in &candidates[..count] {
                        black_box(rerank(title, content, 0.1));
                    }
                }
                times.push(start.elapsed() / 16);
            }
            times.sort();
            println!("{count} candidates p50 {:?} p95 {:?}", times[50], times[95]);
        }
    }

    #[test]
    fn local_reranker_is_bounded_and_prefers_exact_title_phrase() {
        let exact = chunk(
            "exact",
            "Qwen embedding setup",
            "Configure the Qwen embedding cache.",
        );
        let distractor = chunk(
            "distractor",
            "Embedding notes",
            "General provider guidance.",
        );
        let base = 0.1;
        let rerank = local_reranker("Qwen embedding setup");
        assert!(
            rerank(&exact.title, &exact.content, base)
                > rerank(&distractor.title, &distractor.content, base)
        );
        assert!(rerank(&exact.title, &exact.content, base) < base + 0.31);
    }

    #[test]
    fn fallback_reranking_preserves_input_order_on_ties_and_original_scores() {
        let ranks = HashMap::new();
        let mut rows = [("z", "other"), ("a", "other"), ("hit", "launch")]
            .map(|(id, title)| evidence(&chunk(id, title, ""), None, 0.25, &ranks, &ranks))
            .to_vec();
        heuristic_rerank_evidence("  LAUNCH ", &mut rows);
        assert_eq!(
            rows.iter()
                .map(|row| row.chunk_id.as_str())
                .collect::<Vec<_>>(),
            ["hit", "z", "a"]
        );
        assert!(rows.iter().all(|row| row.score == 0.25));
    }

    #[test]
    fn local_reranker_reuses_only_query_terms_across_candidates() {
        let rerank = local_reranker("  CACHE\tcache   and quickly  ");
        let phrase = "cache CACHE and quickly";
        let base = 0.125;
        assert_eq!(rerank(phrase, phrase, base), base + 0.08 + 0.06 + 0.02);
        assert_eq!(rerank("quick", "other", base), base + 0.01);
        assert_eq!(rerank("other", "unrelated", base), base);
        assert_eq!(rerank("", phrase, base), base + 0.08 + 0.02);
        assert_eq!(local_reranker("  \n")("", "", base), base);
        let many = (0..24)
            .map(|i| format!("token{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(local_reranker(&many)("", &many, base), base + 0.08 + 0.16);
    }

    #[tokio::test]
    async fn scoped_retrieval_filters_both_semantic_and_lexical_candidates() {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        let mut private = Document {
            source: "notes".into(),
            source_id: "private".into(),
            title: "Private launch".into(),
            content: "private launch sequence".into(),
            uri: None,
            updated_at: Utc::now(),
            project: "demo".into(),
            acl: vec!["personal".into()],
            metadata: json!({}),
        };
        store
            .upsert(
                &private,
                &[("private launch sequence".into(), vec![1.0, 0.0])],
            )
            .expect("private document");
        private.source_id = "public".into();
        private.title = "Public launch".into();
        private.content = "public launch checklist".into();
        private.acl.clear();
        store
            .upsert(
                &private,
                &[("public launch checklist".into(), vec![1.0, 0.0])],
            )
            .expect("public document");

        let work = retrieve_scoped(
            &store,
            &(Arc::new(UnavailableEmbedder) as Arc<dyn Embedder>),
            "launch",
            Some("demo"),
            None,
            10,
            &["work".into()],
        )
        .await
        .expect("work retrieval");
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].source_id, "public");

        let personal = retrieve_scoped(
            &store,
            &(Arc::new(UnavailableEmbedder) as Arc<dyn Embedder>),
            "launch",
            Some("demo"),
            None,
            10,
            &["personal".into()],
        )
        .await
        .expect("personal retrieval");
        assert_eq!(personal.len(), 2);
    }
}

#[cfg(test)]
mod model_reranking_tests {
    use super::*;
    use crate::{
        embed::DeterministicEmbedder,
        model::Document,
        rerank::{RerankedDocument, Reranker},
    };
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PendingReranker(AtomicUsize);
    #[async_trait]
    impl Reranker for PendingReranker {
        async fn rerank(
            &self,
            _query: &str,
            _documents: &[String],
        ) -> Result<Vec<RerankedDocument>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::future::pending().await
        }
        fn fingerprint(&self) -> String {
            "synthetic-pending-reranker".into()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn model_reranking_deadline_preserves_evidence_and_empty_results_skip_the_model() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
        let content = "deployment guidance";
        let embedding = embedder.embed(&[content.into()]).await.unwrap().remove(0);
        store
            .upsert(
                &Document {
                    source: "notes".into(),
                    source_id: "deadline".into(),
                    title: content.into(),
                    content: content.into(),
                    uri: None,
                    updated_at: Utc::now(),
                    project: "work".into(),
                    acl: vec![],
                    metadata: serde_json::json!({}),
                },
                &[(content.into(), embedding)],
            )
            .unwrap();
        let reranker = PendingReranker(AtomicUsize::new(0));
        for (project, limit) in [("work", 0), ("missing", 1)] {
            let result = retrieve_scoped_with_reranker(
                &store,
                &embedder,
                content,
                Some(project),
                None,
                limit,
                &["*".into()],
                RetrievalTuning::default(),
                Some(&reranker),
            )
            .await
            .unwrap();
            assert!(result.evidence.is_empty());
            assert!(!result.degraded());
        }
        assert_eq!(reranker.0.load(Ordering::SeqCst), 0);
        let exhausted = retrieve_scoped_with_reranker_within(
            &store,
            &embedder,
            content,
            Some("work"),
            None,
            1,
            &["*".into()],
            RetrievalTuning::default(),
            Some(&reranker),
            Duration::from_secs(1),
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(exhausted.mode, RetrievalMode::RerankFallback);
        assert_eq!(exhausted.evidence.len(), 1);
        assert_eq!(reranker.0.load(Ordering::SeqCst), 0);
        let result = tokio::time::timeout(
            Duration::from_secs(7),
            retrieve_scoped_with_reranker(
                &store,
                &embedder,
                content,
                Some("work"),
                None,
                1,
                &["*".into()],
                RetrievalTuning::default(),
                Some(&reranker),
            ),
        )
        .await
        .expect("bounded caller budget")
        .unwrap();
        assert_eq!(result.mode, RetrievalMode::RerankFallback);
        assert!(result.degraded());
        assert_eq!(result.evidence.len(), 1);
        assert_eq!(result.evidence[0].source_id, "deadline");
        assert_eq!(result.diagnostics.returned, 1);
        assert_eq!(reranker.0.load(Ordering::SeqCst), 1);
    }

    struct ZeroEmbedder;

    #[async_trait]
    impl Embedder for ZeroEmbedder {
        fn fingerprint(&self) -> String {
            "zero:2".into()
        }

        async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>> {
            Ok(input.iter().map(|_| vec![0.0, 0.0]).collect())
        }
    }

    #[tokio::test]
    async fn a_zero_query_vector_falls_back_to_lexical_retrieval() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        for (id, content) in [
            ("a-parking", "Parking permits renew in spring."),
            ("b-release", "Zephyr release checklist."),
        ] {
            store
                .upsert(
                    &Document {
                        source: "test".into(),
                        source_id: id.into(),
                        title: id.into(),
                        content: content.into(),
                        uri: None,
                        updated_at: Utc::now(),
                        project: "demo".into(),
                        acl: Vec::new(),
                        metadata: serde_json::json!({}),
                    },
                    &[(content.into(), vec![1.0, 0.0])],
                )
                .unwrap();
        }
        let embedder: Arc<dyn Embedder> = Arc::new(ZeroEmbedder);
        let outcome =
            retrieve_scoped_with_status(&store, &embedder, "zephyr", None, None, 5, &["*".into()])
                .await
                .unwrap();
        assert_eq!(outcome.mode, RetrievalMode::LexicalFallback);
        assert_eq!(outcome.evidence.len(), 1, "unrelated rows have no match");
        assert_eq!(outcome.evidence[0].source_id, "b-release");
    }
}
