//! Loopback routes for the App Library add-on: the local co-located context
//! lane and the MemoryWriteProposal flow. They exist only when the server was
//! started from an installed add-on root, and they refuse to serve on a
//! non-loopback listener: the add-on is `direct_local` only.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Extension, Path as AxumPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use serde::Serialize;

use super::AppState;
use crate::{
    addon::AddonHost,
    auth::Principal,
    context::{self as context_bundle, ContextBundle},
    integration::PrincipalRole,
    local_lane::{
        LOCAL_CONTEXT_PATH, LaneScope, LocalContextRequest, LocalLaneRegistry,
        authorize_local_request, project_bundle,
    },
    memory_proposal::{
        MemoryWriteProposalInput, ProposalApproval, ProposalError, ProposalLedger, ProposalRecord,
        StoreMemoryWriter,
    },
    provider::{MemoryWriteEffect, ProviderOutcome, ProviderOutcomeCode, TransportProfile},
    retrieval,
};

pub(super) const PROPOSALS_PATH: &str = "/v1/provider/local/memory-proposals";
const LANE_FILE: &str = "lane.json";
const LEDGER_FILE: &str = "memory-proposals.json";
const LANE_EVIDENCE_LIMIT: usize = 20;

/// Add-on state for this server process. Registry and ledger are read from
/// the add-on root on each request so host-side changes (approving a mapping,
/// revoking a principal, disabling the add-on) take effect immediately.
pub struct AddonRuntime {
    host: AddonHost,
    ledger_lock: Mutex<()>,
}

impl AddonRuntime {
    pub fn new(data_root: impl Into<PathBuf>) -> Self {
        Self {
            host: AddonHost::new(data_root),
            ledger_lock: Mutex::new(()),
        }
    }

    fn registry(&self) -> anyhow::Result<LocalLaneRegistry> {
        LocalLaneRegistry::load(&self.host.state_dir().join(LANE_FILE))
    }

    fn ledger_path(&self) -> PathBuf {
        self.host.state_dir().join(LEDGER_FILE)
    }
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(LOCAL_CONTEXT_PATH, post(local_context))
        .route(PROPOSALS_PATH, post(submit_proposal).get(list_proposals))
        .route(&format!("{PROPOSALS_PATH}/{{id}}"), get(proposal_status))
        .route(
            &format!("{PROPOSALS_PATH}/{{id}}/decision"),
            post(decide_proposal),
        )
        .route(
            &format!("{PROPOSALS_PATH}/{{id}}/apply"),
            post(apply_proposal),
        )
        .route(
            &format!("{PROPOSALS_PATH}/{{id}}/reconcile"),
            post(reconcile_proposal),
        )
}

fn outcome_status(code: ProviderOutcomeCode) -> StatusCode {
    match code {
        ProviderOutcomeCode::Ok | ProviderOutcomeCode::Degraded => StatusCode::OK,
        ProviderOutcomeCode::Unauthorized => StatusCode::FORBIDDEN,
        ProviderOutcomeCode::Incompatible => StatusCode::BAD_REQUEST,
        ProviderOutcomeCode::OverBudget => StatusCode::PAYLOAD_TOO_LARGE,
        ProviderOutcomeCode::Insufficient => StatusCode::UNPROCESSABLE_ENTITY,
        ProviderOutcomeCode::TimedOut => StatusCode::GATEWAY_TIMEOUT,
        ProviderOutcomeCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ProviderOutcomeCode::Stale | ProviderOutcomeCode::AmbiguousWrite => StatusCode::CONFLICT,
        ProviderOutcomeCode::Cancelled
        | ProviderOutcomeCode::Unavailable
        | ProviderOutcomeCode::HostOffline => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn outcome_response<T: Serialize>(outcome: ProviderOutcome<T>) -> Response {
    (outcome_status(outcome.code), Json(outcome)).into_response()
}

fn failure(code: ProviderOutcomeCode, message: &str) -> Response {
    outcome_response(ProviderOutcome::<()>::failure(
        TransportProfile::DirectLocal,
        code,
        message,
    ))
}

/// The lane exists only for an add-on server on a loopback listener.
fn lane_runtime(state: &AppState) -> Result<Arc<AddonRuntime>, Box<Response>> {
    let Some(runtime) = state.addon.clone() else {
        return Err(Box::new(failure(
            ProviderOutcomeCode::Unavailable,
            "Cortana add-on is not installed",
        )));
    };
    if state.auth_snapshot().remote_listener {
        return Err(Box::new(failure(
            ProviderOutcomeCode::Incompatible,
            "the local lane is served on loopback only",
        )));
    }
    Ok(runtime)
}

/// With a token policy the bearer-authenticated caller must be the
/// principal the request names; without one, loopback is owner-trusted like
/// every other local Cortana route.
fn caller_matches(state: &AppState, caller: &Principal, principal_ref: &str) -> bool {
    !state.auth_snapshot().policy.requires_token() || caller.name == principal_ref
}

async fn local_context(
    State(state): State<AppState>,
    Extension(caller): Extension<Principal>,
    Json(request): Json<LocalContextRequest>,
) -> Response {
    let runtime = match lane_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return *response,
    };
    if !caller_matches(&state, &caller, &request.principal_ref) {
        return failure(
            ProviderOutcomeCode::Unauthorized,
            "caller is not the requesting principal",
        );
    }
    let Ok(registry) = runtime.registry() else {
        return failure(
            ProviderOutcomeCode::Unavailable,
            "Cortana add-on state is unreadable",
        );
    };
    let now = Utc::now();
    let scope = match authorize_local_request(&request, &registry, runtime.host.availability(), now)
    {
        Ok(scope) => scope,
        Err(outcome) => return outcome_response(*outcome),
    };
    let remaining = chrono::DateTime::parse_from_rfc3339(&request.deadline)
        .map(|deadline| deadline.with_timezone(&Utc) - Utc::now())
        .ok()
        .and_then(|delta| delta.to_std().ok())
        .unwrap_or(Duration::ZERO);
    // Give the query embedding at most half the remaining time. A missing or
    // slow embedding service then degrades to lexical retrieval inside the
    // deadline instead of turning every lane call into a timeout.
    let embedding_budget = remaining / 2;
    // Reserve another quarter for reranking so stalled models can return
    // the retrieved baseline before the complete request expires.
    match tokio::time::timeout(
        remaining,
        build_lane_bundle(&state, &scope, embedding_budget, remaining / 4),
    )
    .await
    {
        Ok(Ok(bundle)) => (StatusCode::OK, Json(project_bundle(&bundle, &scope))).into_response(),
        Ok(Err(error)) => {
            tracing::warn!(%error, "local lane retrieval failed");
            failure(ProviderOutcomeCode::Unavailable, "retrieval failed")
        }
        Err(_) => failure(ProviderOutcomeCode::TimedOut, "deadline reached"),
    }
}

/// Retrieval for the lane: scoped to the mapping's project and the agent
/// principal's ACL. Retrieval is read-only; it never writes evidence, memory,
/// or consumer state.
async fn build_lane_bundle(
    state: &AppState,
    scope: &LaneScope,
    embedding_budget: Duration,
    reranking_budget: Duration,
) -> anyhow::Result<ContextBundle> {
    // Recall and revision reads are synchronous SQLite work that does not
    // depend on retrieval: run them on the blocking pool while retrieval
    // embeds the query.
    let memory_work = {
        let store = state.store.clone();
        let include_memory = scope.include_memory;
        let query = scope.query.clone();
        let project = scope.project.clone();
        let acl = scope.acl.clone();
        super::run_store(move || -> anyhow::Result<_> {
            let memories = if include_memory {
                store.recall_memories(
                    &query,
                    Some(&project),
                    None,
                    crate::memory::MAX_MEMORY_RECALL_LIMIT,
                    &acl,
                )?
            } else {
                Vec::new()
            };
            let memory_revision = include_memory
                .then(|| store.memory_revision())
                .transpose()?;
            Ok((memories, memory_revision, store.corpus_revision()?))
        })
    };
    let evidence_work = async {
        if !scope.include_evidence {
            return Ok((Vec::new(), "memory-only".to_string(), None));
        }
        let retrieval = retrieval::retrieve_scoped_with_reranker_within(
            &state.store,
            &state.embedder,
            &scope.query,
            Some(&scope.project),
            None,
            LANE_EVIDENCE_LIMIT,
            &scope.acl,
            state.retrieval_tuning,
            state.reranker.as_deref(),
            embedding_budget,
            reranking_budget,
        )
        .await?;
        anyhow::Ok((
            retrieval.evidence,
            retrieval.mode.as_str().to_string(),
            retrieval.warning,
        ))
    };
    let (evidence, memory) = tokio::join!(evidence_work, memory_work);
    let (evidence, mode, warning) = evidence?;
    let (memories, memory_revision, corpus_revision) = memory?;
    Ok(context_bundle::build_with_score_floor(
        &scope.query,
        &evidence,
        &memories,
        scope.maximum_tokens,
        &mode,
        warning.as_deref(),
        state.retrieval_tuning.minimum_fused_score,
    )
    .with_metadata(context_bundle::metadata(
        context_bundle::ContextMetadataInput {
            token_budget: scope.maximum_tokens,
            corpus_revision,
            memory_revision,
            embedding_fingerprint: Some(state.embedder.fingerprint()),
            project: Some(&scope.project),
            source: None,
            acl: &scope.acl,
            retrieval_warning: warning.as_deref(),
        },
    )))
}

#[derive(Serialize)]
struct ProposalView {
    record: ProposalRecord,
    effect: Option<MemoryWriteEffect>,
}

fn proposal_error(error: ProposalError) -> Response {
    let status = match error {
        ProposalError::NotFound => StatusCode::NOT_FOUND,
        ProposalError::Unauthorized | ProposalError::ApproverInvalid => StatusCode::FORBIDDEN,
        ProposalError::OverBudget => StatusCode::PAYLOAD_TOO_LARGE,
        ProposalError::QueueFull => StatusCode::TOO_MANY_REQUESTS,
        ProposalError::Invalid => StatusCode::BAD_REQUEST,
        ProposalError::IdempotencyConflict
        | ProposalError::DigestMismatch
        | ProposalError::NotPending
        | ProposalError::NotApproved
        | ProposalError::Expired
        | ProposalError::ReconciliationRequired => StatusCode::CONFLICT,
    };
    (
        status,
        Json(serde_json::json!({ "error": error.to_string() })),
    )
        .into_response()
}

/// Who may act on one existing proposal. With a token policy that is the
/// principal that submitted it, or an `integration_admin` of its mapping
/// (the same rule as the review queue); an owner-trusted loopback server
/// without tokens allows every caller. Anyone else gets `NotFound`, so a
/// proposal ID never confirms that a proposal exists.
fn proposal_access(
    token_policy: bool,
    caller: &Principal,
    registry: &LocalLaneRegistry,
    record: &ProposalRecord,
) -> Result<(), ProposalError> {
    if !token_policy || caller.is_owner() || record.proposal.principal_ref == caller.name {
        return Ok(());
    }
    match registry.principal(&caller.name) {
        Some(principal)
            if principal.role == PrincipalRole::IntegrationAdmin
                && principal.mapping_ref == record.proposal.mapping_ref =>
        {
            Ok(())
        }
        _ => Err(ProposalError::NotFound),
    }
}

/// Like [`proposal_access`], for a transition on the proposal `id`.
fn authorize_proposal(
    ledger: &ProposalLedger,
    registry: &LocalLaneRegistry,
    token_policy: bool,
    caller: &Principal,
    id: &str,
) -> Result<(), ProposalError> {
    let record = ledger.get(id).ok_or(ProposalError::NotFound)?;
    proposal_access(token_policy, caller, registry, record)
}

/// Run one ledger transition under the ledger lock on the blocking pool:
/// load, mutate, and persist only when the transition changed the ledger, so
/// a status read never rewrites (and fsyncs) the file.
async fn with_ledger<F>(state: &AppState, transition: F) -> Response
where
    F: FnOnce(&mut ProposalLedger, &LocalLaneRegistry) -> Result<ProposalRecord, ProposalError>
        + Send
        + 'static,
{
    let runtime = match lane_runtime(state) {
        Ok(runtime) => runtime,
        Err(response) => return *response,
    };
    if !runtime.host.availability().serves_requests() {
        return failure(
            ProviderOutcomeCode::Unavailable,
            "Cortana add-on is not active",
        );
    }
    super::run_store(move || ledger_transition(&runtime, transition)).await
}

fn ledger_transition(
    runtime: &AddonRuntime,
    transition: impl FnOnce(
        &mut ProposalLedger,
        &LocalLaneRegistry,
    ) -> Result<ProposalRecord, ProposalError>,
) -> Response {
    let _guard = runtime
        .ledger_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (Ok(registry), Ok(mut ledger)) = (
        runtime.registry(),
        ProposalLedger::load(&runtime.ledger_path()),
    ) else {
        return failure(
            ProviderOutcomeCode::Unavailable,
            "Cortana add-on state is unreadable",
        );
    };
    let before = ledger.clone();
    let record = match transition(&mut ledger, &registry) {
        Ok(record) => record,
        Err(error) => return proposal_error(error),
    };
    if ledger != before && ledger.save(&runtime.ledger_path()).is_err() {
        return failure(
            ProviderOutcomeCode::Unavailable,
            "Cortana add-on state is unwritable",
        );
    }
    let effect = ledger.effect(&record.proposal.proposal_id);
    (StatusCode::OK, Json(ProposalView { record, effect })).into_response()
}

async fn submit_proposal(
    State(state): State<AppState>,
    Extension(caller): Extension<Principal>,
    Json(input): Json<MemoryWriteProposalInput>,
) -> Response {
    let now = Utc::now();
    let caller_ok = caller_matches(&state, &caller, &input.principal_ref);
    with_ledger(&state, move |ledger, registry| {
        if !caller_ok {
            return Err(ProposalError::Unauthorized);
        }
        let principal = registry
            .principal(&input.principal_ref)
            .ok_or(ProposalError::Unauthorized)?;
        let binding = registry
            .binding_for(&principal.mapping_ref)
            .ok_or(ProposalError::Unauthorized)?;
        ledger.submit(input, &binding.mapping, principal, now)
    })
    .await
}

/// Adea records its decision. The HTTP caller must be the bearer-
/// authenticated approver principal itself: on loopback an agent process
/// could otherwise post an approval in the owner's name, so decisions require
/// a configured token policy.
async fn decide_proposal(
    State(state): State<AppState>,
    Extension(caller): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
    Json(approval): Json<ProposalApproval>,
) -> Response {
    let now = Utc::now();
    let token_policy = state.auth_snapshot().policy.requires_token();
    with_ledger(&state, move |ledger, registry| {
        if id != approval.proposal_id || !token_policy || caller.name != approval.approver_ref {
            return Err(ProposalError::ApproverInvalid);
        }
        let approver = registry
            .principal(&approval.approver_ref)
            .ok_or(ProposalError::ApproverInvalid)?;
        ledger.decide(&approval, approver, now)
    })
    .await
}

/// Audits an apply or reconcile attempt with its HTTP outcome.
fn audit_transition(
    state: &AppState,
    caller: &Principal,
    action: &str,
    response: &Response,
    started: std::time::Instant,
) {
    let outcome = if response.status().is_success() {
        "ok".to_string()
    } else {
        format!("error:{}", response.status().as_u16())
    };
    super::record_audit(state, caller, action, None, None, &outcome, None, started);
}

async fn apply_proposal(
    State(state): State<AppState>,
    Extension(caller): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let started = std::time::Instant::now();
    let now = Utc::now();
    let token_policy = state.auth_snapshot().policy.requires_token();
    let store = state.store.clone();
    let principal = caller.clone();
    let response = with_ledger(&state, move |ledger, registry| {
        authorize_proposal(ledger, registry, token_policy, &principal, &id)?;
        ledger.apply(&id, &StoreMemoryWriter::new(&store), now)
    })
    .await;
    audit_transition(&state, &caller, "memory_proposal_apply", &response, started);
    response
}

async fn reconcile_proposal(
    State(state): State<AppState>,
    Extension(caller): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let started = std::time::Instant::now();
    let now = Utc::now();
    let token_policy = state.auth_snapshot().policy.requires_token();
    let store = state.store.clone();
    let principal = caller.clone();
    let response = with_ledger(&state, move |ledger, registry| {
        authorize_proposal(ledger, registry, token_policy, &principal, &id)?;
        ledger.reconcile(&id, &StoreMemoryWriter::new(&store), now)
    })
    .await;
    audit_transition(
        &state,
        &caller,
        "memory_proposal_reconcile",
        &response,
        started,
    );
    response
}

async fn proposal_status(
    State(state): State<AppState>,
    Extension(caller): Extension<Principal>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let token_policy = state.auth_snapshot().policy.requires_token();
    with_ledger(&state, move |ledger, registry| {
        authorize_proposal(ledger, registry, token_policy, &caller, &id)?;
        ledger.get(&id).cloned().ok_or(ProposalError::NotFound)
    })
    .await
}

/// Adea's review queue: every proposal on the mappings the caller
/// approves for. With a token policy only an `integration_admin` principal
/// may read it, and it sees its own mappings' proposals; an owner-trusted
/// loopback server without tokens lists them all.
async fn list_proposals(
    State(state): State<AppState>,
    Extension(caller): Extension<Principal>,
) -> Response {
    let runtime = match lane_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return *response,
    };
    if !runtime.host.availability().serves_requests() {
        return failure(
            ProviderOutcomeCode::Unavailable,
            "Cortana add-on is not active",
        );
    }
    let token_policy = state.auth_snapshot().policy.requires_token();
    super::run_store(move || list_proposals_blocking(&runtime, token_policy, &caller)).await
}

fn list_proposals_blocking(
    runtime: &AddonRuntime,
    token_policy: bool,
    caller: &Principal,
) -> Response {
    let _guard = runtime
        .ledger_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (Ok(registry), Ok(ledger)) = (
        runtime.registry(),
        ProposalLedger::load(&runtime.ledger_path()),
    ) else {
        return failure(
            ProviderOutcomeCode::Unavailable,
            "Cortana add-on state is unreadable",
        );
    };
    let mapping = if token_policy {
        match registry.principal(&caller.name) {
            Some(principal) if principal.role == PrincipalRole::IntegrationAdmin => {
                Some(principal.mapping_ref.clone())
            }
            _ => return proposal_error(ProposalError::ApproverInvalid),
        }
    } else {
        None
    };
    let views: Vec<ProposalView> = ledger
        .records
        .values()
        .filter(|record| {
            mapping
                .as_deref()
                .is_none_or(|mapping| record.proposal.mapping_ref == mapping)
        })
        .map(|record| ProposalView {
            record: record.clone(),
            effect: ledger.effect(&record.proposal.proposal_id),
        })
        .collect();
    (StatusCode::OK, Json(views)).into_response()
}
