//! Bounded MemoryWriteProposal flow (`cortana.memory-proposal.v1`).
//!
//! An agent working through the co-located lane may *propose* a memory. The
//! proposal becomes provider memory only after Adea (Octy) records an
//! approval that binds the exact proposal digest, and only through an
//! idempotent write keyed by the proposal's idempotency key. A write whose
//! outcome is unknown moves the proposal to `reconciliation_required`;
//! automatic execution stops there until the authoritative write status says
//! whether the effect landed.
//!
//! The ledger is plain JSON under the add-on state directory, so removing the
//! add-on removes it too.

use std::{collections::BTreeMap, path::Path};

use anyhow::Result;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    contracts::stable_json_digest,
    integration::{ExternalWorkspaceMapping, IntegrationPrincipal, MappingStatus, PrincipalRole},
    memory::{MemoryAxes, MemoryContentType, MemoryInput, MemoryRetentionTier, MemoryScope},
    provider::{EffectStatus, MemoryWriteEffect, PROVIDER_CONTRACT_VERSION},
    store::Store,
};

pub const MEMORY_PROPOSAL_CONTRACT_VERSION: &str = "cortana.memory-proposal.v1";
pub const MAX_PROPOSAL_TITLE_BYTES: usize = 256;
pub const MAX_PROPOSAL_CONTENT_BYTES: usize = 8 * 1024;
pub const MAX_PROPOSAL_PROVENANCE_BYTES: usize = 4 * 1024;
pub const MAX_PENDING_PROPOSALS_PER_PROJECT: usize = 1_000;
pub const MAX_PROPOSAL_TTL: Duration = Duration::days(7);
/// Store dedupe-key prefix: the idempotency key namespaced so a proposal can
/// never collide with a dedupe key an owner chose by hand.
pub const PROPOSAL_DEDUPE_PREFIX: &str = "memory-proposal:";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryWriteProposalInput {
    pub mapping_ref: String,
    pub principal_ref: String,
    pub project_ref: String,
    pub idempotency_key: String,
    pub content_type: String,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub provenance: Value,
    pub acl: Vec<String>,
    pub expires_at: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryWriteProposal {
    pub contract_version: String,
    pub proposal_id: String,
    pub mapping_ref: String,
    pub principal_ref: String,
    pub project_ref: String,
    pub idempotency_key: String,
    pub content_type: String,
    pub title: String,
    pub content: String,
    pub provenance: Value,
    pub acl: Vec<String>,
    pub created_at: String,
    pub expires_at: String,
    /// SHA-256 over every field above. An approval must echo it.
    pub proposal_digest: String,
}

#[derive(Serialize)]
struct DigestInput<'a> {
    contract_version: &'a str,
    mapping_ref: &'a str,
    principal_ref: &'a str,
    project_ref: &'a str,
    idempotency_key: &'a str,
    content_type: &'a str,
    title: &'a str,
    content: &'a str,
    provenance: &'a Value,
    acl: &'a [String],
    expires_at: &'a str,
}

impl MemoryWriteProposal {
    fn compute_digest(&self) -> String {
        stable_json_digest(&DigestInput {
            contract_version: &self.contract_version,
            mapping_ref: &self.mapping_ref,
            principal_ref: &self.principal_ref,
            project_ref: &self.project_ref,
            idempotency_key: &self.idempotency_key,
            content_type: &self.content_type,
            title: &self.title,
            content: &self.content,
            provenance: &self.provenance,
            acl: &self.acl,
            expires_at: &self.expires_at,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approved,
    Rejected,
}

/// The Adea approval decision. `approver_ref` names an `integration_admin`
/// principal bound to the same mapping: the owner's Adea host, never the
/// proposing agent.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalApproval {
    pub proposal_id: String,
    pub proposal_digest: String,
    pub decision: ApprovalDecision,
    pub approver_ref: String,
    /// Adea's own approval record ID, for the audit join.
    pub approval_ref: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProposalState {
    PendingApproval,
    Approved {
        approver_ref: String,
        approval_ref: String,
    },
    Rejected {
        approver_ref: String,
        approval_ref: String,
    },
    Expired,
    /// A write was attempted and its outcome is unknown. Nothing runs again
    /// automatically until reconciliation returns an authoritative answer.
    ReconciliationRequired {
        approver_ref: String,
        approval_ref: String,
    },
    Applied {
        approver_ref: String,
        approval_ref: String,
        memory_id: String,
        memory_revision: u64,
    },
    /// The store refused the approved write (for example the ACL no longer
    /// permits it). Terminal; the agent may submit a new proposal.
    WriteRefused {
        approver_ref: String,
        approval_ref: String,
    },
}

impl ProposalState {
    #[cfg(test)]
    fn label(&self) -> &'static str {
        match self {
            Self::PendingApproval => "pending_approval",
            Self::Approved { .. } => "approved",
            Self::Rejected { .. } => "rejected",
            Self::Expired => "expired",
            Self::ReconciliationRequired { .. } => "reconciliation_required",
            Self::Applied { .. } => "applied",
            Self::WriteRefused { .. } => "write_refused",
        }
    }

    fn approval(&self) -> Option<(&str, &str)> {
        match self {
            Self::Approved {
                approver_ref,
                approval_ref,
            }
            | Self::Rejected {
                approver_ref,
                approval_ref,
            }
            | Self::ReconciliationRequired {
                approver_ref,
                approval_ref,
            }
            | Self::Applied {
                approver_ref,
                approval_ref,
                ..
            }
            | Self::WriteRefused {
                approver_ref,
                approval_ref,
            } => Some((approver_ref, approval_ref)),
            Self::PendingApproval | Self::Expired => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalRecord {
    pub proposal: MemoryWriteProposal,
    pub state: ProposalState,
    pub updated_at: String,
}

/// Stable failure codes for the proposal boundary.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalError {
    Invalid,
    OverBudget,
    Unauthorized,
    IdempotencyConflict,
    QueueFull,
    NotFound,
    DigestMismatch,
    ApproverInvalid,
    NotPending,
    NotApproved,
    Expired,
    /// The proposal is in `reconciliation_required`; call reconcile first.
    ReconciliationRequired,
}

impl std::fmt::Display for ProposalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = serde_json::to_value(self)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "proposal_error".into());
        formatter.write_str(&text)
    }
}

impl std::error::Error for ProposalError {}

/// The outcome of one write attempt, as the writer observed it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WriteAttempt {
    Applied {
        memory_id: String,
        revision: u64,
    },
    /// The store authoritatively refused the write; nothing landed.
    Refused,
    /// Unknown: the write may or may not have committed.
    Ambiguous,
}

/// The authoritative effect lookup used by reconciliation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WriteStatus {
    Landed { memory_id: String, revision: u64 },
    Absent,
    Unknown,
}

/// The provider-memory side of the flow. The Store implementation is below;
/// tests substitute writers that fail in controlled ways.
pub trait MemoryEffectWriter {
    fn write(&self, proposal: &MemoryWriteProposal) -> WriteAttempt;
    fn status(&self, proposal: &MemoryWriteProposal) -> WriteStatus;
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalLedger {
    pub contract_version: String,
    /// Keyed by proposal ID; BTreeMap keeps the persisted file deterministic.
    pub records: BTreeMap<String, ProposalRecord>,
}

impl ProposalLedger {
    pub fn new() -> Self {
        Self {
            contract_version: MEMORY_PROPOSAL_CONTRACT_VERSION.into(),
            records: BTreeMap::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let Some(ledger) = crate::addon::read_json_optional::<Self>(path)? else {
            return Ok(Self::new());
        };
        anyhow::ensure!(
            ledger.contract_version == MEMORY_PROPOSAL_CONTRACT_VERSION,
            "incompatible memory proposal ledger"
        );
        Ok(ledger)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::addon::write_json_atomic(path, self)
    }

    pub fn get(&self, proposal_id: &str) -> Option<&ProposalRecord> {
        self.records.get(proposal_id)
    }

    /// Accept a bounded proposal from a mapped agent principal. Retrying the
    /// same idempotency key with the same payload returns the existing record;
    /// the same key with a different payload is a conflict.
    pub fn submit(
        &mut self,
        input: MemoryWriteProposalInput,
        mapping: &ExternalWorkspaceMapping,
        principal: &IntegrationPrincipal,
        at: DateTime<Utc>,
    ) -> std::result::Result<ProposalRecord, ProposalError> {
        validate_input(&input, at)?;
        let at_text = format_time(at);
        if mapping.status != MappingStatus::Active
            || input.mapping_ref != mapping.mapping_id
            || input.principal_ref != principal.principal_id
            || principal.mapping_ref != mapping.mapping_id
            || input.project_ref != mapping.cortana_project_id
            || !principal.is_active_at(&at_text).unwrap_or(false)
            || !principal.can_write_memory()
            || principal.role == PrincipalRole::IntegrationAdmin
            || !input
                .acl
                .iter()
                .all(|label| principal.acl.contains(label) && mapping.permitted_acl.contains(label))
        {
            return Err(ProposalError::Unauthorized);
        }
        let mut proposal = MemoryWriteProposal {
            contract_version: MEMORY_PROPOSAL_CONTRACT_VERSION.into(),
            proposal_id: String::new(),
            mapping_ref: input.mapping_ref,
            principal_ref: input.principal_ref,
            project_ref: input.project_ref,
            idempotency_key: input.idempotency_key,
            content_type: input.content_type,
            title: input.title,
            content: input.content,
            provenance: input.provenance,
            acl: normalized_acl(input.acl),
            created_at: String::new(),
            expires_at: input.expires_at,
            proposal_digest: String::new(),
        };
        proposal.proposal_digest = proposal.compute_digest();
        if let Some(existing) = self.records.values().find(|record| {
            record.proposal.project_ref == proposal.project_ref
                && record.proposal.idempotency_key == proposal.idempotency_key
        }) {
            return if existing.proposal.proposal_digest == proposal.proposal_digest {
                Ok(existing.clone())
            } else {
                Err(ProposalError::IdempotencyConflict)
            };
        }
        self.expire(at);
        let pending = self
            .records
            .values()
            .filter(|record| {
                record.proposal.project_ref == proposal.project_ref
                    && record.state == ProposalState::PendingApproval
            })
            .count();
        if pending >= MAX_PENDING_PROPOSALS_PER_PROJECT {
            return Err(ProposalError::QueueFull);
        }
        proposal.proposal_id = format!("mwp_{}", &proposal.proposal_digest[..32]);
        proposal.created_at = at_text.clone();
        let record = ProposalRecord {
            proposal,
            state: ProposalState::PendingApproval,
            updated_at: at_text,
        };
        self.records
            .insert(record.proposal.proposal_id.clone(), record.clone());
        Ok(record)
    }

    /// Record Adea's decision. The approval must echo the proposal digest
    /// and come from an integration-admin principal on the same mapping that
    /// is not the proposer.
    pub fn decide(
        &mut self,
        approval: &ProposalApproval,
        approver: &IntegrationPrincipal,
        at: DateTime<Utc>,
    ) -> std::result::Result<ProposalRecord, ProposalError> {
        self.expire(at);
        let record = self
            .records
            .get_mut(&approval.proposal_id)
            .ok_or(ProposalError::NotFound)?;
        if approval.proposal_digest != record.proposal.proposal_digest {
            return Err(ProposalError::DigestMismatch);
        }
        if approver.principal_id != approval.approver_ref
            || approver.role != PrincipalRole::IntegrationAdmin
            || approver.mapping_ref != record.proposal.mapping_ref
            || approver.principal_id == record.proposal.principal_ref
            || !approver.is_active_at(&format_time(at)).unwrap_or(false)
            || !valid_ref(&approval.approval_ref)
        {
            return Err(ProposalError::ApproverInvalid);
        }
        match &record.state {
            ProposalState::PendingApproval => {}
            ProposalState::Expired => return Err(ProposalError::Expired),
            // A repeated identical decision is idempotent.
            state
                if matches!(state, ProposalState::Rejected { .. })
                    == (approval.decision == ApprovalDecision::Rejected)
                    && state.approval()
                        == Some((
                            approval.approver_ref.as_str(),
                            approval.approval_ref.as_str(),
                        )) =>
            {
                return Ok(record.clone());
            }
            _ => return Err(ProposalError::NotPending),
        }
        let approver_ref = approval.approver_ref.clone();
        let approval_ref = approval.approval_ref.clone();
        record.state = match approval.decision {
            ApprovalDecision::Approved => ProposalState::Approved {
                approver_ref,
                approval_ref,
            },
            ApprovalDecision::Rejected => ProposalState::Rejected {
                approver_ref,
                approval_ref,
            },
        };
        record.updated_at = format_time(at);
        Ok(record.clone())
    }

    /// Apply an approved proposal. Only `approved` proposals write;
    /// `applied` returns the recorded effect without writing again; an
    /// ambiguous outcome parks the proposal in `reconciliation_required`.
    pub fn apply(
        &mut self,
        proposal_id: &str,
        writer: &dyn MemoryEffectWriter,
        at: DateTime<Utc>,
    ) -> std::result::Result<ProposalRecord, ProposalError> {
        let record = self
            .records
            .get_mut(proposal_id)
            .ok_or(ProposalError::NotFound)?;
        let (approver_ref, approval_ref) = match &record.state {
            ProposalState::Applied { .. } => return Ok(record.clone()),
            ProposalState::ReconciliationRequired { .. } => {
                return Err(ProposalError::ReconciliationRequired);
            }
            ProposalState::Approved {
                approver_ref,
                approval_ref,
            } => (approver_ref.clone(), approval_ref.clone()),
            _ => return Err(ProposalError::NotApproved),
        };
        record.state = match writer.write(&record.proposal) {
            WriteAttempt::Applied {
                memory_id,
                revision,
            } => ProposalState::Applied {
                approver_ref,
                approval_ref,
                memory_id,
                memory_revision: revision,
            },
            WriteAttempt::Refused => ProposalState::WriteRefused {
                approver_ref,
                approval_ref,
            },
            WriteAttempt::Ambiguous => ProposalState::ReconciliationRequired {
                approver_ref,
                approval_ref,
            },
        };
        record.updated_at = format_time(at);
        Ok(record.clone())
    }

    /// Resolve `reconciliation_required` from the authoritative write status.
    /// A landed effect becomes `applied`; a confirmed absence returns the
    /// proposal to `approved` so a later apply retries the same idempotent
    /// write; an unknown status leaves it parked.
    pub fn reconcile(
        &mut self,
        proposal_id: &str,
        writer: &dyn MemoryEffectWriter,
        at: DateTime<Utc>,
    ) -> std::result::Result<ProposalRecord, ProposalError> {
        let record = self
            .records
            .get_mut(proposal_id)
            .ok_or(ProposalError::NotFound)?;
        let ProposalState::ReconciliationRequired {
            approver_ref,
            approval_ref,
        } = &record.state
        else {
            return Ok(record.clone());
        };
        let (approver_ref, approval_ref) = (approver_ref.clone(), approval_ref.clone());
        match writer.status(&record.proposal) {
            WriteStatus::Landed {
                memory_id,
                revision,
            } => {
                record.state = ProposalState::Applied {
                    approver_ref,
                    approval_ref,
                    memory_id,
                    memory_revision: revision,
                };
            }
            WriteStatus::Absent => {
                record.state = ProposalState::Approved {
                    approver_ref,
                    approval_ref,
                };
            }
            WriteStatus::Unknown => return Ok(record.clone()),
        }
        record.updated_at = format_time(at);
        Ok(record.clone())
    }

    /// The provider-contract view of a proposal's effect.
    pub fn effect(&self, proposal_id: &str) -> Option<MemoryWriteEffect> {
        let record = self.records.get(proposal_id)?;
        let (status, target_revision) = match &record.state {
            ProposalState::PendingApproval | ProposalState::Approved { .. } => {
                (EffectStatus::Pending, None)
            }
            ProposalState::Rejected { .. }
            | ProposalState::Expired
            | ProposalState::WriteRefused { .. } => (EffectStatus::Rejected, None),
            ProposalState::ReconciliationRequired { .. } => (EffectStatus::Ambiguous, None),
            ProposalState::Applied {
                memory_revision, ..
            } => (EffectStatus::Applied, Some(*memory_revision)),
        };
        Some(MemoryWriteEffect {
            contract_version: PROVIDER_CONTRACT_VERSION.into(),
            effect_id: record.proposal.proposal_id.clone(),
            idempotency_key: record.proposal.idempotency_key.clone(),
            status,
            target_revision,
            approving_principal_ref: record
                .state
                .approval()
                .map(|(approver, _)| approver.to_owned())
                .unwrap_or_default(),
            provenance_digest: stable_json_digest(&record.proposal.provenance),
        })
    }

    fn expire(&mut self, at: DateTime<Utc>) {
        let at_text = format_time(at);
        for record in self.records.values_mut() {
            if record.state == ProposalState::PendingApproval
                && parse_time(&record.proposal.expires_at).is_none_or(|expiry| expiry <= at)
            {
                record.state = ProposalState::Expired;
                record.updated_at = at_text.clone();
            }
        }
    }
}

/// Applies approved proposals through the canonical remember path, with the
/// idempotency key as the store dedupe key.
pub struct StoreMemoryWriter<'a> {
    store: &'a Store,
}

impl<'a> StoreMemoryWriter<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }
}

pub fn proposal_dedupe_key(proposal: &MemoryWriteProposal) -> String {
    format!("{PROPOSAL_DEDUPE_PREFIX}{}", proposal.idempotency_key)
}

impl MemoryEffectWriter for StoreMemoryWriter<'_> {
    fn write(&self, proposal: &MemoryWriteProposal) -> WriteAttempt {
        let Ok(content_type) = MemoryContentType::parse(&proposal.content_type) else {
            return WriteAttempt::Refused;
        };
        let input = MemoryInput {
            kind: content_type.as_str().into(),
            project: proposal.project_ref.clone(),
            title: proposal.title.clone(),
            content: proposal.content.clone(),
            source: "agent-hq-approved".into(),
            source_id: proposal.proposal_id.clone(),
            dedupe_key: Some(proposal_dedupe_key(proposal)),
            confidence: 1.0,
            importance: 0.5,
            acl: proposal.acl.clone(),
            provenance: serde_json::json!({
                "proposal_id": proposal.proposal_id,
                "proposal_digest": proposal.proposal_digest,
                "agent": proposal.provenance,
            }),
            supersedes_id: None,
            valid_until: None,
        };
        let axes = MemoryAxes {
            content_type,
            retention_tier: MemoryRetentionTier::Durable,
            scope: MemoryScope::Workspace,
        };
        match self
            .store
            .remember_scoped_with_axes(&input, &proposal.acl, false, axes)
        {
            Ok(record) => match self.store.memory_revision() {
                Ok(revision) => WriteAttempt::Applied {
                    memory_id: record.id,
                    revision,
                },
                Err(_) => WriteAttempt::Ambiguous,
            },
            // Validation refusals happen before the transaction; anything
            // else (I/O, lock, commit) may or may not have landed.
            Err(error) if is_validation_refusal(&error) => WriteAttempt::Refused,
            Err(_) => WriteAttempt::Ambiguous,
        }
    }

    fn status(&self, proposal: &MemoryWriteProposal) -> WriteStatus {
        match self
            .store
            .memory_by_dedupe_key(&proposal.project_ref, &proposal_dedupe_key(proposal))
        {
            Ok(Some(record)) => match self.store.memory_revision() {
                Ok(revision) => WriteStatus::Landed {
                    memory_id: record.id,
                    revision,
                },
                Err(_) => WriteStatus::Unknown,
            },
            Ok(None) => WriteStatus::Absent,
            Err(_) => WriteStatus::Unknown,
        }
    }
}

/// Store errors raised after the memory transaction committed. The write
/// landed (or may have), so these are never terminal refusals.
const POST_COMMIT_ERRORS: &[&str] = &["memory disappeared after commit"];

/// A refusal is a validation error the store raises before its transaction
/// commits. Anything carrying a SQLite or I/O error anywhere in its chain,
/// and the known post-commit errors, may or may not have landed and must be
/// reconciled as ambiguous instead.
fn is_validation_refusal(error: &anyhow::Error) -> bool {
    let storage_failure = error.chain().any(|cause| {
        cause.downcast_ref::<rusqlite::Error>().is_some()
            || cause.downcast_ref::<std::io::Error>().is_some()
    });
    if storage_failure {
        return false;
    }
    let message = error.to_string();
    !POST_COMMIT_ERRORS
        .iter()
        .any(|post_commit| message.contains(post_commit))
}

fn validate_input(
    input: &MemoryWriteProposalInput,
    at: DateTime<Utc>,
) -> std::result::Result<(), ProposalError> {
    for value in [
        &input.mapping_ref,
        &input.principal_ref,
        &input.project_ref,
        &input.idempotency_key,
    ] {
        if !valid_ref(value) {
            return Err(ProposalError::Invalid);
        }
    }
    if MemoryContentType::parse(&input.content_type).is_err()
        || input.title.trim().is_empty()
        || input.content.trim().is_empty()
        || input.acl.is_empty()
        || input
            .acl
            .iter()
            .any(|label| label.trim().is_empty() || label == "*" || label.len() > 128)
    {
        return Err(ProposalError::Invalid);
    }
    // The store applies the same rule after approval, when it is too late.
    if crate::memory::validate_text("title", &input.title, usize::MAX).is_err()
        || crate::memory::validate_multiline_text("content", &input.content, usize::MAX).is_err()
    {
        return Err(ProposalError::Invalid);
    }
    let provenance_bytes = serde_json::to_vec(&input.provenance)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX);
    if input.title.len() > MAX_PROPOSAL_TITLE_BYTES
        || input.content.len() > MAX_PROPOSAL_CONTENT_BYTES
        || provenance_bytes > MAX_PROPOSAL_PROVENANCE_BYTES
    {
        return Err(ProposalError::OverBudget);
    }
    let expiry = parse_time(&input.expires_at).ok_or(ProposalError::Invalid)?;
    if expiry <= at || expiry - at > MAX_PROPOSAL_TTL {
        return Err(ProposalError::Invalid);
    }
    Ok(())
}

fn valid_ref(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.len() == value.len()
        && value.len() <= 256
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains("://")
        && !value.chars().any(char::is_control)
}

fn normalized_acl(mut acl: Vec<String>) -> Vec<String> {
    acl.sort();
    acl.dedup();
    acl
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

fn format_time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    struct ScriptedWriter {
        attempts: RefCell<Vec<WriteAttempt>>,
        status: RefCell<Vec<WriteStatus>>,
        writes: RefCell<usize>,
    }

    impl ScriptedWriter {
        fn new(attempts: Vec<WriteAttempt>, status: Vec<WriteStatus>) -> Self {
            Self {
                attempts: RefCell::new(attempts),
                status: RefCell::new(status),
                writes: RefCell::new(0),
            }
        }
    }

    impl MemoryEffectWriter for ScriptedWriter {
        fn write(&self, _proposal: &MemoryWriteProposal) -> WriteAttempt {
            *self.writes.borrow_mut() += 1;
            self.attempts.borrow_mut().remove(0)
        }

        fn status(&self, _proposal: &MemoryWriteProposal) -> WriteStatus {
            self.status.borrow_mut().remove(0)
        }
    }

    fn at() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-31T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn fixture() -> (
        ExternalWorkspaceMapping,
        IntegrationPrincipal,
        IntegrationPrincipal,
    ) {
        let mut mapping = ExternalWorkspaceMapping::new(
            "adea-agent-hq",
            "workspace-a",
            "proj-a",
            "capability-a",
            vec!["proj-a".into()],
        )
        .unwrap();
        mapping.approve("owner").unwrap();
        let agent = IntegrationPrincipal::new(
            "agent-1",
            PrincipalRole::QueryAndMemory,
            &mapping.mapping_id,
            vec!["proj-a".into()],
            None,
        )
        .unwrap();
        let approver = IntegrationPrincipal::new(
            "octy-host",
            PrincipalRole::IntegrationAdmin,
            &mapping.mapping_id,
            vec!["proj-a".into()],
            None,
        )
        .unwrap();
        (mapping, agent, approver)
    }

    fn input(mapping: &ExternalWorkspaceMapping) -> MemoryWriteProposalInput {
        MemoryWriteProposalInput {
            mapping_ref: mapping.mapping_id.clone(),
            principal_ref: "agent-1".into(),
            project_ref: "proj-a".into(),
            idempotency_key: "turn-42-fact-1".into(),
            content_type: "semantic".into(),
            title: "Deploy target".into(),
            content: "The staging deploy runs from the VPS.".into(),
            provenance: serde_json::json!({"turn": "turn-42"}),
            acl: vec!["proj-a".into()],
            expires_at: "2026-11-02T12:00:00Z".into(),
        }
    }

    fn approve(
        ledger: &mut ProposalLedger,
        record: &ProposalRecord,
        approver: &IntegrationPrincipal,
    ) -> ProposalRecord {
        ledger
            .decide(
                &ProposalApproval {
                    proposal_id: record.proposal.proposal_id.clone(),
                    proposal_digest: record.proposal.proposal_digest.clone(),
                    decision: ApprovalDecision::Approved,
                    approver_ref: approver.principal_id.clone(),
                    approval_ref: "approval-1".into(),
                },
                approver,
                at(),
            )
            .unwrap()
    }

    #[test]
    fn proposals_are_bounded_and_scoped() {
        let (mapping, agent, approver) = fixture();
        let mut ledger = ProposalLedger::new();
        let mut big = input(&mapping);
        big.content = "x".repeat(MAX_PROPOSAL_CONTENT_BYTES + 1);
        assert_eq!(
            ledger.submit(big, &mapping, &agent, at()),
            Err(ProposalError::OverBudget)
        );
        let mut wide = input(&mapping);
        wide.acl = vec!["proj-b".into()];
        assert_eq!(
            ledger.submit(wide, &mapping, &agent, at()),
            Err(ProposalError::Unauthorized)
        );
        let mut far = input(&mapping);
        far.expires_at = "2026-12-31T00:00:00Z".into();
        assert_eq!(
            ledger.submit(far, &mapping, &agent, at()),
            Err(ProposalError::Invalid)
        );
        // The approver role cannot propose: proposer and approver stay distinct.
        let mut by_admin = input(&mapping);
        by_admin.principal_ref = "octy-host".into();
        assert_eq!(
            ledger.submit(by_admin, &mapping, &approver, at()),
            Err(ProposalError::Unauthorized)
        );
        assert!(ledger.records.is_empty());
    }

    #[test]
    fn idempotent_submission_and_conflicting_reuse() {
        let (mapping, agent, _) = fixture();
        let mut ledger = ProposalLedger::new();
        let first = ledger
            .submit(input(&mapping), &mapping, &agent, at())
            .unwrap();
        let again = ledger
            .submit(input(&mapping), &mapping, &agent, at())
            .unwrap();
        assert_eq!(first, again);
        let mut changed = input(&mapping);
        changed.content = "Different content".into();
        assert_eq!(
            ledger.submit(changed, &mapping, &agent, at()),
            Err(ProposalError::IdempotencyConflict)
        );
        assert_eq!(ledger.records.len(), 1);
    }

    #[test]
    fn only_approved_proposals_write_and_approval_binds_the_digest() {
        let (mapping, agent, approver) = fixture();
        let mut ledger = ProposalLedger::new();
        let record = ledger
            .submit(input(&mapping), &mapping, &agent, at())
            .unwrap();
        let writer = ScriptedWriter::new(Vec::new(), Vec::new());
        assert_eq!(
            ledger.apply(&record.proposal.proposal_id, &writer, at()),
            Err(ProposalError::NotApproved)
        );
        let mut forged = ProposalApproval {
            proposal_id: record.proposal.proposal_id.clone(),
            proposal_digest: "0".repeat(64),
            decision: ApprovalDecision::Approved,
            approver_ref: "octy-host".into(),
            approval_ref: "approval-1".into(),
        };
        assert_eq!(
            ledger.decide(&forged, &approver, at()),
            Err(ProposalError::DigestMismatch)
        );
        forged.proposal_digest = record.proposal.proposal_digest.clone();
        forged.approver_ref = "agent-1".into();
        assert_eq!(
            ledger.decide(&forged, &agent, at()),
            Err(ProposalError::ApproverInvalid)
        );
        assert_eq!(*writer.writes.borrow(), 0);
    }

    #[test]
    fn rejected_and_expired_proposals_never_write() {
        let (mapping, agent, approver) = fixture();
        let mut ledger = ProposalLedger::new();
        let record = ledger
            .submit(input(&mapping), &mapping, &agent, at())
            .unwrap();
        let rejected = ledger
            .decide(
                &ProposalApproval {
                    proposal_id: record.proposal.proposal_id.clone(),
                    proposal_digest: record.proposal.proposal_digest.clone(),
                    decision: ApprovalDecision::Rejected,
                    approver_ref: "octy-host".into(),
                    approval_ref: "approval-2".into(),
                },
                &approver,
                at(),
            )
            .unwrap();
        assert_eq!(rejected.state.label(), "rejected");
        let writer = ScriptedWriter::new(Vec::new(), Vec::new());
        assert_eq!(
            ledger.apply(&record.proposal.proposal_id, &writer, at()),
            Err(ProposalError::NotApproved)
        );

        let mut other = input(&mapping);
        other.idempotency_key = "turn-43".into();
        let pending = ledger.submit(other, &mapping, &agent, at()).unwrap();
        let later = at() + Duration::days(3);
        assert_eq!(
            ledger.decide(
                &ProposalApproval {
                    proposal_id: pending.proposal.proposal_id.clone(),
                    proposal_digest: pending.proposal.proposal_digest.clone(),
                    decision: ApprovalDecision::Approved,
                    approver_ref: "octy-host".into(),
                    approval_ref: "approval-3".into(),
                },
                &approver,
                later,
            ),
            Err(ProposalError::Expired)
        );
        assert_eq!(*writer.writes.borrow(), 0);
    }

    #[test]
    fn ambiguous_write_parks_in_reconciliation_and_resolves_authoritatively() {
        let (mapping, agent, approver) = fixture();
        let mut ledger = ProposalLedger::new();
        let record = ledger
            .submit(input(&mapping), &mapping, &agent, at())
            .unwrap();
        let id = record.proposal.proposal_id.clone();
        approve(&mut ledger, &record, &approver);
        let writer = ScriptedWriter::new(
            vec![WriteAttempt::Ambiguous],
            vec![
                WriteStatus::Unknown,
                WriteStatus::Landed {
                    memory_id: "mem-1".into(),
                    revision: 7,
                },
            ],
        );
        let parked = ledger.apply(&id, &writer, at()).unwrap();
        assert_eq!(parked.state.label(), "reconciliation_required");
        assert_eq!(ledger.effect(&id).unwrap().status, EffectStatus::Ambiguous);
        // Automatic execution stops: no second write while parked.
        assert_eq!(
            ledger.apply(&id, &writer, at()),
            Err(ProposalError::ReconciliationRequired)
        );
        assert_eq!(
            ledger.reconcile(&id, &writer, at()).unwrap().state.label(),
            "reconciliation_required"
        );
        let applied = ledger.reconcile(&id, &writer, at()).unwrap();
        assert_eq!(applied.state.label(), "applied");
        assert_eq!(*writer.writes.borrow(), 1);
        let effect = ledger.effect(&id).unwrap();
        assert_eq!(effect.status, EffectStatus::Applied);
        assert_eq!(effect.target_revision, Some(7));
        assert_eq!(effect.approving_principal_ref, "octy-host");
        // Applying an applied proposal is a no-op.
        assert_eq!(ledger.apply(&id, &writer, at()).unwrap(), applied);
        assert_eq!(*writer.writes.borrow(), 1);
    }

    #[test]
    fn confirmed_absence_returns_to_approved_for_one_idempotent_retry() {
        let (mapping, agent, approver) = fixture();
        let mut ledger = ProposalLedger::new();
        let record = ledger
            .submit(input(&mapping), &mapping, &agent, at())
            .unwrap();
        let id = record.proposal.proposal_id.clone();
        approve(&mut ledger, &record, &approver);
        let writer = ScriptedWriter::new(
            vec![
                WriteAttempt::Ambiguous,
                WriteAttempt::Applied {
                    memory_id: "mem-2".into(),
                    revision: 3,
                },
            ],
            vec![WriteStatus::Absent],
        );
        ledger.apply(&id, &writer, at()).unwrap();
        assert_eq!(
            ledger.reconcile(&id, &writer, at()).unwrap().state.label(),
            "approved"
        );
        assert_eq!(
            ledger.apply(&id, &writer, at()).unwrap().state.label(),
            "applied"
        );
        assert_eq!(*writer.writes.borrow(), 2);
    }

    #[test]
    fn store_writer_is_idempotent_and_reconciles_from_the_store() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
        let (mapping, agent, approver) = fixture();
        let mut ledger = ProposalLedger::new();
        let record = ledger
            .submit(input(&mapping), &mapping, &agent, at())
            .unwrap();
        let writer = StoreMemoryWriter::new(&store);
        assert_eq!(writer.status(&record.proposal), WriteStatus::Absent);
        approve(&mut ledger, &record, &approver);
        let id = record.proposal.proposal_id.clone();
        let applied = ledger.apply(&id, &writer, at()).unwrap();
        let ProposalState::Applied { memory_id, .. } = &applied.state else {
            panic!("expected applied, got {:?}", applied.state);
        };
        let revision = store.memory_revision().unwrap();
        // A second raw write of the same proposal is a store-level no-op.
        assert_eq!(
            writer.write(&record.proposal),
            WriteAttempt::Applied {
                memory_id: memory_id.clone(),
                revision
            }
        );
        assert_eq!(store.memory_revision().unwrap(), revision);
        assert_eq!(
            writer.status(&record.proposal),
            WriteStatus::Landed {
                memory_id: memory_id.clone(),
                revision
            }
        );
        let stored = store.memory(memory_id).unwrap().unwrap();
        assert_eq!(stored.acl, vec!["proj-a".to_string()]);
        assert_eq!(stored.provenance["proposal_id"], id);

        let path = directory.path().join("ledger.json");
        ledger.save(&path).unwrap();
        assert_eq!(ProposalLedger::load(&path).unwrap(), ledger);
    }

    #[test]
    fn only_pre_commit_validation_errors_are_refusals() {
        assert!(is_validation_refusal(&anyhow::anyhow!(
            "content must not be empty"
        )));
        assert!(!is_validation_refusal(&anyhow::anyhow!(
            "memory disappeared after commit"
        )));
        let wrapped_sqlite = anyhow::Error::from(rusqlite::Error::QueryReturnedNoRows)
            .context("failed to apply memory write");
        assert!(!is_validation_refusal(&wrapped_sqlite));
        let wrapped_io = anyhow::Error::from(std::io::Error::other("disk"))
            .context("failed to apply memory write");
        assert!(!is_validation_refusal(&wrapped_io));
    }

    #[test]
    fn a_changed_decision_is_not_a_repeat_of_the_first_one() {
        let (mapping, agent, approver) = fixture();
        let mut ledger = ProposalLedger::new();
        let record = ledger
            .submit(input(&mapping), &mapping, &agent, at())
            .unwrap();
        let first = approve(&mut ledger, &record, &approver);
        assert_eq!(approve(&mut ledger, &record, &approver), first);
        let reversal = ProposalApproval {
            proposal_id: record.proposal.proposal_id.clone(),
            proposal_digest: record.proposal.proposal_digest.clone(),
            decision: ApprovalDecision::Rejected,
            approver_ref: approver.principal_id.clone(),
            approval_ref: "approval-1".into(),
        };
        assert_eq!(
            ledger.decide(&reversal, &approver, at()),
            Err(ProposalError::NotPending)
        );
    }

    #[test]
    fn text_the_store_refuses_is_refused_before_the_owner_is_asked() {
        let (mapping, agent, _) = fixture();
        let mut ledger = ProposalLedger::new();
        let mut title = input(&mapping);
        title.title = "Deploy\ntarget".into();
        let mut content = input(&mapping);
        content.content = "ran \u{1b}[31mdeploy\u{1b}[0m".into();
        for refused in [title, content] {
            assert_eq!(
                ledger.submit(refused, &mapping, &agent, at()),
                Err(ProposalError::Invalid)
            );
        }
        let mut lines = input(&mapping);
        lines.content = "first line\n\tsecond line".into();
        assert!(ledger.submit(lines, &mapping, &agent, at()).is_ok());
    }
}
