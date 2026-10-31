//! The local co-located lane (`direct_local`).
//!
//! When the add-on is active, the Control Plane on the same machine (a
//! desktop or the user's VPS: one Local composition) reads ContextBundles
//! from Cortana over loopback HTTP. There is no Runtime Gateway and no cloud
//! round trip. The wire shape is the Control Plane Cortana adapter's
//! `contractVersion: "1.0.0"` request and bundle, so the existing consumer
//! validates Cortana's output without importing Cortana code.
//!
//! Authorization is the intersection of: an active add-on, an active
//! `ExternalWorkspaceMapping` mapping one Agent HQ workspace to one approved
//! Cortana project, an active agent principal bound to that mapping, and the
//! consumer scope digest recorded when the owner approved the mapping.

use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{
    addon::AddonAvailability,
    context::{ContextBundle, MAX_CONTEXT_TOKENS, MIN_CONTEXT_TOKENS, estimate_tokens},
    integration::{ExternalWorkspaceMapping, IntegrationPrincipal, MappingStatus},
    provider::{ProviderOutcome, ProviderOutcomeCode, TransportProfile},
};

pub const LOCAL_LANE_CONTRACT_VERSION: &str = "cortana.local-lane.v1";
/// The Control Plane Cortana adapter's bundle contract version.
pub const LOCAL_BUNDLE_CONTRACT_VERSION: &str = "1.0.0";
pub const LOCAL_CONTEXT_PATH: &str = "/v1/provider/local/context";
pub const MAX_LOCAL_SLICES: usize = 64;
const MAX_OBJECTIVE_BYTES: usize = 16_384;
const MAX_SLICE_CONTENT_BYTES: usize = 131_072;

/// The request the Control Plane's `CortanaHttpClient` POSTs.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LocalContextRequest {
    pub objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub transport: String,
    pub mapped_project_ref: String,
    pub scope_digest: String,
    pub principal_ref: String,
    pub maximum_tokens: usize,
    pub deadline: String,
    pub include_evidence: bool,
    pub include_memory: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LocalSlice {
    pub slice_id: String,
    pub content: String,
    pub token_count: usize,
    pub content_digest: String,
    pub source_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<String>,
}

/// The bundle the Control Plane's `CortanaContextBundleSchema` accepts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LocalContextBundle {
    pub contract_version: String,
    pub bundle_id: String,
    pub bundle_digest: String,
    pub scope_digest: String,
    pub corpus_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_version: Option<String>,
    pub retrieval_version: String,
    pub created_at: String,
    pub token_count: usize,
    pub degraded: bool,
    pub omitted_count: usize,
    pub evidence: Vec<LocalSlice>,
    pub memories: Vec<LocalSlice>,
}

impl LocalContextBundle {
    /// `sha256:` over the Control Plane canonical JSON (code-point sorted
    /// keys, no whitespace, absent optionals omitted) of every field except
    /// `bundleDigest`.
    pub fn compute_digest(&self) -> String {
        let mut value = serde_json::to_value(self).expect("bundle serializes");
        if let Value::Object(map) = &mut value {
            map.remove("bundleDigest");
        }
        prefixed_sha256(canonical_json(&value).as_bytes())
    }
}

/// One owner-approved workspace mapping and the consumer scope digest the
/// Control Plane will present for it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LaneBinding {
    pub mapping: ExternalWorkspaceMapping,
    pub consumer_scope_digest: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalLaneRegistry {
    pub contract_version: String,
    pub bindings: Vec<LaneBinding>,
    /// Agent principals and the Agent HQ approver principal.
    pub principals: Vec<IntegrationPrincipal>,
}

impl Default for LocalLaneRegistry {
    fn default() -> Self {
        Self {
            contract_version: LOCAL_LANE_CONTRACT_VERSION.into(),
            bindings: Vec::new(),
            principals: Vec::new(),
        }
    }
}

impl LocalLaneRegistry {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let registry: Self = crate::addon::read_json(path)?;
        anyhow::ensure!(
            registry.contract_version == LOCAL_LANE_CONTRACT_VERSION,
            "incompatible local lane registry"
        );
        Ok(registry)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::addon::write_json_atomic(path, self)
    }

    pub fn principal(&self, principal_ref: &str) -> Option<&IntegrationPrincipal> {
        self.principals
            .iter()
            .find(|principal| principal.principal_id == principal_ref)
    }

    pub fn binding_for(&self, mapping_ref: &str) -> Option<&LaneBinding> {
        self.bindings
            .iter()
            .find(|binding| binding.mapping.mapping_id == mapping_ref)
    }
}

/// The approved retrieval scope a request resolved to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaneScope {
    pub project: String,
    pub acl: Vec<String>,
    pub query: String,
    pub include_evidence: bool,
    pub include_memory: bool,
    pub maximum_tokens: usize,
    pub scope_digest: String,
}

pub type LaneFailure = ProviderOutcome<LocalContextBundle>;

fn fail(code: ProviderOutcomeCode, message: &str) -> LaneFailure {
    ProviderOutcome::failure(TransportProfile::DirectLocal, code, message)
}

/// Resolve and authorize a lane request. Every rejection is an explicit
/// provider outcome; nothing widens scope or falls back to another project.
pub fn authorize_local_request(
    request: &LocalContextRequest,
    registry: &LocalLaneRegistry,
    availability: AddonAvailability,
    now: DateTime<Utc>,
) -> std::result::Result<LaneScope, Box<LaneFailure>> {
    if !availability.serves_requests() {
        return Err(Box::new(fail(
            ProviderOutcomeCode::Unavailable,
            "Cortana add-on is not active",
        )));
    }
    if request.transport != "http" {
        return Err(Box::new(fail(
            ProviderOutcomeCode::Incompatible,
            "the local lane serves the http transport",
        )));
    }
    if request.objective.trim().is_empty()
        || request.objective.len() > MAX_OBJECTIVE_BYTES
        || !is_prefixed_digest(&request.scope_digest)
        || request.mapped_project_ref.is_empty()
        || request.principal_ref.is_empty()
    {
        return Err(Box::new(fail(
            ProviderOutcomeCode::Incompatible,
            "malformed local context request",
        )));
    }
    let Some(deadline) = DateTime::parse_from_rfc3339(&request.deadline)
        .ok()
        .map(|time| time.with_timezone(&Utc))
    else {
        return Err(Box::new(fail(
            ProviderOutcomeCode::Incompatible,
            "malformed local context deadline",
        )));
    };
    if deadline <= now {
        return Err(Box::new(fail(
            ProviderOutcomeCode::TimedOut,
            "deadline already passed",
        )));
    }
    if request.maximum_tokens < MIN_CONTEXT_TOKENS {
        return Err(Box::new(fail(
            ProviderOutcomeCode::OverBudget,
            "token budget is below the smallest bundle",
        )));
    }
    if !request.include_evidence && !request.include_memory {
        return Err(Box::new(fail(
            ProviderOutcomeCode::Insufficient,
            "request asks for neither evidence nor memory",
        )));
    }
    let at = now.to_rfc3339();
    let unauthorized = || {
        Box::new(fail(
            ProviderOutcomeCode::Unauthorized,
            "principal is not approved for this workspace mapping",
        ))
    };
    let principal = registry
        .principal(&request.principal_ref)
        .ok_or_else(unauthorized)?;
    let binding = registry
        .binding_for(&principal.mapping_ref)
        .ok_or_else(unauthorized)?;
    let mapping = &binding.mapping;
    let needs = [
        (request.include_evidence, "query"),
        (request.include_memory, "memory"),
    ];
    if mapping.status != MappingStatus::Active
        || mapping.cortana_project_id != request.mapped_project_ref
        || binding.consumer_scope_digest != request.scope_digest
        || !principal.is_active_at(&at).unwrap_or(false)
        || !principal
            .acl
            .iter()
            .all(|label| mapping.permitted_acl.contains(label))
        || needs
            .iter()
            .any(|(wanted, scope)| *wanted && !principal.scopes.iter().any(|held| held == scope))
    {
        return Err(unauthorized());
    }
    Ok(LaneScope {
        project: mapping.cortana_project_id.clone(),
        acl: principal.acl.clone(),
        query: request.objective.clone(),
        include_evidence: request.include_evidence,
        include_memory: request.include_memory,
        maximum_tokens: request.maximum_tokens.min(MAX_CONTEXT_TOKENS),
        scope_digest: request.scope_digest.clone(),
    })
}

/// Project an internal ContextBundle onto the lane wire shape. Evidence
/// keeps citations; memory never carries one, so the consumer can always tell
/// evidence from memory. Slices that would exceed the caller's budget are
/// omitted from the tail and counted.
pub fn project_bundle(bundle: &ContextBundle, scope: &LaneScope) -> LocalContextBundle {
    let mut omitted = bundle.metrics.omitted + bundle.metrics.memories_omitted;
    let mut budget = scope.maximum_tokens;
    let take = |slice: LocalSlice, budget: &mut usize, omitted: &mut usize| {
        if slice.token_count <= *budget {
            *budget -= slice.token_count;
            Some(slice)
        } else {
            *omitted += 1;
            None
        }
    };
    let mut memories = Vec::new();
    if scope.include_memory {
        for memory in bundle.memories.iter().take(MAX_LOCAL_SLICES) {
            let record = &memory.memory;
            if let Some(slice) = slice(
                &record.id,
                &record.content,
                &format!("memory:{}", record.id),
                None,
            )
            .and_then(|slice| take(slice, &mut budget, &mut omitted))
            {
                memories.push(slice);
            }
        }
        omitted += bundle.memories.len().saturating_sub(MAX_LOCAL_SLICES);
    }
    let mut evidence = Vec::new();
    if scope.include_evidence {
        for item in bundle.evidence.iter().take(MAX_LOCAL_SLICES) {
            let citation = item
                .uri
                .clone()
                .unwrap_or_else(|| format!("{}: {}", item.source, item.title));
            let source_ref = format!("{}:{}", item.source, item.source_id);
            if let Some(slice) = slice(&item.chunk_id, &item.content, &source_ref, Some(citation))
                .and_then(|slice| take(slice, &mut budget, &mut omitted))
            {
                evidence.push(slice);
            }
        }
        omitted += bundle.evidence.len().saturating_sub(MAX_LOCAL_SLICES);
    }
    let token_count = evidence
        .iter()
        .chain(memories.iter())
        .map(|slice| slice.token_count)
        .sum();
    let mut local = LocalContextBundle {
        contract_version: LOCAL_BUNDLE_CONTRACT_VERSION.into(),
        bundle_id: bundle.context_bundle_id.clone(),
        bundle_digest: String::new(),
        scope_digest: scope.scope_digest.clone(),
        corpus_revision: bundle.corpus_revision.to_string(),
        memory_revision: scope
            .include_memory
            .then_some(bundle.memory_revision)
            .flatten()
            .map(|revision| revision.to_string()),
        embedding_version: bundle
            .embedding_fingerprint
            .clone()
            .filter(|value| !value.is_empty() && value.len() <= 128),
        retrieval_version: bundle.retrieval_contract_version.clone(),
        created_at: bundle.created_at.clone(),
        token_count,
        degraded: bundle.degradation.is_some(),
        omitted_count: omitted,
        evidence,
        memories,
    };
    local.bundle_digest = local.compute_digest();
    local
}

fn slice(
    id: &str,
    content: &str,
    source_ref: &str,
    citation: Option<String>,
) -> Option<LocalSlice> {
    let content = truncate_utf8(content, MAX_SLICE_CONTENT_BYTES);
    if content.trim().is_empty() || id.is_empty() {
        return None;
    }
    Some(LocalSlice {
        slice_id: truncate_utf8(id, 256).into(),
        content: content.into(),
        token_count: estimate_tokens(content),
        content_digest: prefixed_sha256(content.as_bytes()),
        source_ref: truncate_utf8(source_ref, 1_024).into(),
        citation: citation.map(|value| truncate_utf8(&value, 2_048).to_string()),
    })
}

fn truncate_utf8(value: &str, max: usize) -> &str {
    if value.len() <= max {
        return value;
    }
    let mut end = max;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn is_prefixed_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .chars()
                .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character))
    })
}

pub fn prefixed_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

/// Canonical JSON matching the Control Plane `canonicalJsonStringify`: object
/// keys sorted by code point, no whitespace, nulls kept as `null`.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => canonical_object(map),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).expect("scalar serializes"),
    }
}

fn canonical_object(map: &Map<String, Value>) -> String {
    let mut keys: Vec<&String> = map.keys().collect();
    // Keys here are ASCII; byte order equals UTF-16 code-unit order.
    keys.sort();
    let parts: Vec<String> = keys
        .into_iter()
        .map(|key| {
            format!(
                "{}:{}",
                serde_json::to_string(key).expect("key serializes"),
                canonical_json(&map[key])
            )
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_matches_the_control_plane_fixture() {
        // Fixture from control-plane packages/contracts canonical-json.test.ts.
        let value = serde_json::json!({"a-b": 1, "ab": 2, "a_b": 3, "Aa": 4, "a!": 5});
        assert_eq!(
            canonical_json(&value),
            r#"{"Aa":4,"a!":5,"a-b":1,"a_b":3,"ab":2}"#
        );
        let nested = serde_json::json!({"b": [1, {"d": null, "c": "x\ny"}], "a": true});
        assert_eq!(
            canonical_json(&nested),
            r#"{"a":true,"b":[1,{"c":"x\ny","d":null}]}"#
        );
    }

    #[test]
    fn prefixed_digest_is_lowercase_sha256() {
        assert_eq!(
            prefixed_sha256(b"abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(is_prefixed_digest(&prefixed_sha256(b"abc")));
        assert!(!is_prefixed_digest("sha256:ABC"));
    }
}
