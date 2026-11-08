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
        .map(|deadline| deadline.with_timezone(&Utc) - now)
        .ok()
        .and_then(|delta| delta.to_std().ok())
        .unwrap_or(Duration::ZERO);
    // Give the query embedding at most half the remaining time. A missing or
    // slow embedding service then degrades to lexical retrieval inside the
    // deadline instead of turning every lane call into a timeout.
    let embedding_budget = remaining / 2;
    match tokio::time::timeout(
        remaining,
        build_lane_bundle(&state, &scope, embedding_budget),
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
) -> anyhow::Result<ContextBundle> {
    let (evidence, mode, warning) = if scope.include_evidence {
        let retrieval = retrieval::retrieve_scoped_within(
            &state.store,
            &state.embedder,
            &scope.query,
            Some(&scope.project),
            None,
            LANE_EVIDENCE_LIMIT,
            &scope.acl,
            state.retrieval_tuning,
            embedding_budget,
        )
        .await?;
        (
            retrieval.evidence,
            retrieval.mode.as_str().to_string(),
            retrieval.warning,
        )
    } else {
        (Vec::new(), "memory-only".to_string(), None)
    };
    let memories = if scope.include_memory {
        state.store.recall_memories(
            &scope.query,
            Some(&scope.project),
            None,
            crate::memory::MAX_MEMORY_RECALL_LIMIT,
            &scope.acl,
        )?
    } else {
        Vec::new()
    };
    let memory_revision = scope
        .include_memory
        .then(|| state.store.memory_revision())
        .transpose()?;
    Ok(context_bundle::build_with_retrieval_and_memory(
        &scope.query,
        &evidence,
        &memories,
        scope.maximum_tokens,
        &mode,
        warning.as_deref(),
    )
    .with_metadata(context_bundle::metadata(
        context_bundle::ContextMetadataInput {
            token_budget: scope.maximum_tokens,
            corpus_revision: state.store.corpus_revision()?,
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

/// Run one ledger transition under the ledger lock: load, mutate, persist.
fn with_ledger(
    state: &AppState,
    transition: impl FnOnce(
        &mut ProposalLedger,
        &LocalLaneRegistry,
    ) -> Result<ProposalRecord, ProposalError>,
) -> Response {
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
    let record = match transition(&mut ledger, &registry) {
        Ok(record) => record,
        Err(error) => return proposal_error(error),
    };
    if ledger.save(&runtime.ledger_path()).is_err() {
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
    with_ledger(&state, |ledger, registry| {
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
}

/// Agent HQ records its decision. The HTTP caller must be the bearer-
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
    with_ledger(&state, |ledger, registry| {
        if id != approval.proposal_id || !token_policy || caller.name != approval.approver_ref {
            return Err(ProposalError::ApproverInvalid);
        }
        let approver = registry
            .principal(&approval.approver_ref)
            .ok_or(ProposalError::ApproverInvalid)?;
        ledger.decide(&approval, approver, now)
    })
}

async fn apply_proposal(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> Response {
    let now = Utc::now();
    let store = state.store.clone();
    with_ledger(&state, |ledger, _| {
        ledger.apply(&id, &StoreMemoryWriter::new(&store), now)
    })
}

async fn reconcile_proposal(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let now = Utc::now();
    let store = state.store.clone();
    with_ledger(&state, |ledger, _| {
        ledger.reconcile(&id, &StoreMemoryWriter::new(&store), now)
    })
}

async fn proposal_status(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    with_ledger(&state, |ledger, _| {
        ledger.get(&id).cloned().ok_or(ProposalError::NotFound)
    })
}

/// Agent HQ's review queue: every proposal on the mappings the caller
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
