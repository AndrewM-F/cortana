//! Cortana App Library add-on certification (cortana#2336, adea#478).
//!
//! These are the certification lanes that moved out of the adea M13 gate and
//! the control-plane release gate. They run against the real router, store,
//! and add-on root, with the lane served the way the co-located Control Plane
//! reads it: loopback HTTP, `direct_local`, no gateway or cloud hop. A desktop
//! and a user's VPS run the same Local composition, so one harness covers
//! both.
//!
//! Suites:
//! - packaging: signed manifest, install opt-in, removal leaves no residue
//! - context-provider + context-bundle: the Control Plane adapter accepts
//!   Cortana's bundle byte-for-byte (digest, content digests, token sums)
//! - identity/scope: mapping, principal, scope digest, cross-workspace
//! - local deployment: loopback-only lane, same composition everywhere
//! - failure matrix: disabled, unavailable, corrupt, degraded, stale,
//!   incompatible, over-budget, timed-out
//! - provenance and non-mutation: evidence vs memory, retrieval never writes
//! - memory-write: propose, Adea approval, idempotent apply,
//!   reconciliation

use std::{collections::BTreeSet, fs, path::Path, sync::Arc};

use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{Duration, Utc};
use cortana::{
    addon::{
        AddonAvailability, AddonHost, AddonManifest, AddonSigningKeyConfig, SignedAddonManifest,
        TrustedAddonKey, VerifiedAddonManifest, verify_signed_manifest,
    },
    api::{self, AppState},
    auth::AuthPolicy,
    config::{AuthTokenConfig, Config},
    embed::{DeterministicEmbedder, Embedder},
    integration::{ExternalWorkspaceMapping, IntegrationPrincipal, PrincipalRole},
    local_lane::{
        LOCAL_CONTEXT_PATH, LaneBinding, LocalContextBundle, LocalLaneRegistry, canonical_json,
        prefixed_sha256,
    },
    model::Document,
    provider::{CapabilityDescriptor, TransportProfile},
    store::Store,
};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use tower::ServiceExt;

const AGENT_TOKEN: &str = "agent-token-for-tests";
const ADEA_TOKEN: &str = "adea-host-token-for-tests";
const OTHER_TOKEN: &str = "other-agent-token-for-tests";

fn release_key() -> SigningKey {
    SigningKey::from_bytes(&[42; 32])
}

fn trusted_keys() -> Vec<TrustedAddonKey> {
    vec![TrustedAddonKey {
        key_id: "cortana-release-test".into(),
        public_key: release_key().verifying_key().to_bytes(),
    }]
}

fn signed_manifest() -> SignedAddonManifest {
    let manifest = AddonManifest::current("0.0.0-test", &"c".repeat(64));
    let signature = release_key().sign(manifest.digest().as_bytes());
    SignedAddonManifest {
        manifest,
        key_id: "cortana-release-test".into(),
        signature: BASE64.encode(signature.to_bytes()),
    }
}

fn scope_digest(workspace: &str) -> String {
    prefixed_sha256(format!("adea-scope:{workspace}").as_bytes())
}

struct Machine {
    _root: tempfile::TempDir,
    data_root: std::path::PathBuf,
    host: AddonHost,
    verified: VerifiedAddonManifest,
    store: Store,
    embedder: Arc<dyn Embedder>,
    mapping_a: ExternalWorkspaceMapping,
}

/// Install + activate the add-on on a fresh data root with the Adea
/// baseline already present, seed two workspaces, and approve mapping A
/// (and B, for the cross-workspace checks).
async fn machine() -> Machine {
    let root = tempfile::tempdir().unwrap();
    let data_root = root.path().to_path_buf();
    fs::create_dir_all(data_root.join("adea")).unwrap();
    fs::write(data_root.join("adea/baseline.json"), "{\"baseline\":true}").unwrap();
    let host = AddonHost::new(&data_root);
    let verified = verify_signed_manifest(&signed_manifest(), &trusted_keys()).unwrap();
    host.install(
        &verified,
        &verified.manifest().requested_permissions.clone(),
    )
    .unwrap();
    host.activate(&verified).unwrap();

    let store = Store::open(&host.store_dir().join("cortana.sqlite3")).unwrap();
    let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder::new(16));
    for (project, title, content) in [
        (
            "proj-a",
            "Deploy runbook",
            "The release deploy for workspace A runs from the staging host after the smoke suite passes.",
        ),
        (
            "proj-b",
            "Private plan",
            "Workspace B secret deploy plan that workspace A must never see.",
        ),
    ] {
        let document = Document {
            source: "notes".into(),
            source_id: format!("{project}-runbook"),
            title: title.into(),
            content: content.into(),
            uri: Some(format!("cortana://notes/{project}/runbook")),
            updated_at: Utc::now(),
            project: project.into(),
            acl: vec![project.into()],
            metadata: Value::Null,
        };
        let vector = embedder.embed(&[content.to_string()]).await.unwrap();
        store
            .upsert(&document, &[(content.to_string(), vector[0].clone())])
            .unwrap();
    }

    let mut registry = LocalLaneRegistry::default();
    let mut mapping_a = None;
    for (workspace, project, agent) in [
        ("workspace-a", "proj-a", "agent-a"),
        ("workspace-b", "proj-b", "agent-b"),
    ] {
        let mut mapping = ExternalWorkspaceMapping::new(
            "adea-agent-hq",
            workspace,
            project,
            &format!("capability-{workspace}"),
            vec![project.into()],
        )
        .unwrap();
        mapping.approve("owner").unwrap();
        registry.principals.push(
            IntegrationPrincipal::new(
                agent,
                PrincipalRole::QueryAndMemory,
                &mapping.mapping_id,
                vec![project.into()],
                None,
            )
            .unwrap(),
        );
        if project == "proj-a" {
            registry.principals.push(
                IntegrationPrincipal::new(
                    "octy-host",
                    PrincipalRole::IntegrationAdmin,
                    &mapping.mapping_id,
                    vec![project.into()],
                    None,
                )
                .unwrap(),
            );
            mapping_a = Some(mapping.clone());
        }
        registry.bindings.push(LaneBinding {
            mapping,
            consumer_scope_digest: scope_digest(workspace),
        });
    }
    registry.save(&host.state_dir().join("lane.json")).unwrap();
    Machine {
        _root: root,
        data_root,
        host,
        verified,
        store,
        embedder,
        mapping_a: mapping_a.unwrap(),
    }
}

fn token_policy() -> AuthPolicy {
    let mut config = Config::default();
    let mut tokens = Vec::new();
    for (principal, env, token) in [
        ("agent-a", "AGENT_TOKEN", AGENT_TOKEN),
        ("octy-host", "ADEA_TOKEN", ADEA_TOKEN),
        ("agent-b", "OTHER_TOKEN", OTHER_TOKEN),
    ] {
        config.environment.insert(env.into(), token.into());
        tokens.push(AuthTokenConfig {
            principal: principal.into(),
            token_env: env.into(),
            scopes: vec!["query".into(), "status".into(), "memory".into()],
            acl: Vec::new(),
        });
    }
    config.auth.tokens = tokens;
    config.auth.allowed_hosts = vec!["127.0.0.1".into()];
    AuthPolicy::from_config(&config).unwrap()
}

fn lane_app(machine: &Machine, remote_listener: bool) -> Router {
    api::router(
        AppState::new(machine.store.clone(), machine.embedder.clone())
            .with_auth_policy_for_listener(token_policy(), remote_listener)
            .with_addon_root(&machine.data_root),
    )
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
    token: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "127.0.0.1")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&value).unwrap())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"text": String::from_utf8_lossy(&bytes)}));
    (status, value)
}

fn context_request(workspace: &str, project: &str, agent: &str) -> Value {
    json!({
        "objective": "how does the release deploy run",
        "operationId": "operation-0000000001",
        "transport": "http",
        "mappedProjectRef": project,
        "scopeDigest": scope_digest(workspace),
        "principalRef": agent,
        "maximumTokens": 2048,
        "deadline": (Utc::now() + Duration::seconds(30)).to_rfc3339(),
        "includeEvidence": true,
        "includeMemory": true,
    })
}

/// A port of control-plane `validateCortanaContextBundle`: the consumer's
/// acceptance rules, applied to Cortana's actual output.
fn control_plane_accepts(raw: &Value, request: &Value) -> Result<LocalContextBundle, &'static str> {
    let bundle: LocalContextBundle =
        serde_json::from_value(raw.clone()).map_err(|_| "CORTANA_BUNDLE_INVALID")?;
    if bundle.contract_version != "1.0.0"
        || bundle.evidence.len() > 64
        || bundle.memories.len() > 64
        || bundle.memories.iter().any(|slice| slice.citation.is_some())
        || chrono::DateTime::parse_from_rfc3339(&bundle.created_at).is_err()
        || !bundle.created_at.ends_with('Z')
    {
        return Err("CORTANA_BUNDLE_INVALID");
    }
    if bundle.scope_digest != request["scopeDigest"].as_str().unwrap() {
        return Err("CORTANA_SCOPE_MISMATCH");
    }
    let mut without = raw.clone();
    without.as_object_mut().unwrap().remove("bundleDigest");
    if bundle.bundle_digest != prefixed_sha256(canonical_json(&without).as_bytes()) {
        return Err("CORTANA_DIGEST_MISMATCH");
    }
    let slices = bundle.evidence.iter().chain(bundle.memories.iter());
    if slices
        .clone()
        .any(|slice| slice.content_digest != prefixed_sha256(slice.content.as_bytes()))
    {
        return Err("CORTANA_CONTENT_DIGEST_MISMATCH");
    }
    if slices.map(|slice| slice.token_count).sum::<usize>() != bundle.token_count {
        return Err("CORTANA_TOKEN_MISMATCH");
    }
    if bundle.token_count > request["maximumTokens"].as_u64().unwrap() as usize {
        return Err("CORTANA_BUDGET_EXCEEDED");
    }
    if !request["includeEvidence"].as_bool().unwrap() && !bundle.evidence.is_empty() {
        return Err("CORTANA_EVIDENCE_NOT_AUTHORIZED");
    }
    if !request["includeMemory"].as_bool().unwrap() && !bundle.memories.is_empty() {
        return Err("CORTANA_MEMORY_NOT_AUTHORIZED");
    }
    Ok(bundle)
}

fn tree(root: &Path) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(&path).unwrap().flatten() {
            let path = entry.path();
            paths.insert(path.strip_prefix(root).unwrap().display().to_string());
            if path.is_dir() {
                pending.push(path);
            }
        }
    }
    paths
}

// ---- packaging ------------------------------------------------------------

#[test]
fn packaging_manifest_template_decodes_and_matches_this_build() {
    let template: Value = serde_json::from_str(
        &fs::read_to_string("packaging/app-library/cortana.addon.json").unwrap(),
    )
    .unwrap();
    let mut manifest: AddonManifest = serde_json::from_value(template["manifest"].clone()).unwrap();
    // The release lane fills the artifact digest when it signs.
    assert_eq!(manifest.artifact_digest, "0".repeat(64));
    manifest.artifact_digest = "c".repeat(64);
    manifest.version = "0.0.0-test".into();
    assert_eq!(
        manifest,
        AddonManifest::current("0.0.0-test", &"c".repeat(64))
    );
    assert!(manifest.validate().is_ok());
}

#[tokio::test]
async fn packaging_install_is_the_opt_in_and_removal_leaves_no_residue() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("adea")).unwrap();
    fs::write(root.path().join("adea/baseline.json"), "{}").unwrap();
    let before = tree(root.path());

    let host = AddonHost::new(root.path());
    assert_eq!(host.availability(), AddonAvailability::NotInstalled);
    let verified = verify_signed_manifest(&signed_manifest(), &trusted_keys()).unwrap();
    host.install(
        &verified,
        &verified.manifest().requested_permissions.clone(),
    )
    .unwrap();
    host.activate(&verified).unwrap();
    // Exercise every state file the add-on writes: store, lane, ledger.
    let store = Store::open(&host.store_dir().join("cortana.sqlite3")).unwrap();
    LocalLaneRegistry::default()
        .save(&host.state_dir().join("lane.json"))
        .unwrap();
    cortana::memory_proposal::ProposalLedger::new()
        .save(&host.state_dir().join("memory-proposals.json"))
        .unwrap();
    drop(store);
    assert_ne!(tree(root.path()), before);

    host.deactivate().unwrap();
    let report = host.uninstall().unwrap();
    assert!(report.removed && report.residue.is_empty());
    assert_eq!(tree(root.path()), before, "uninstall left residue");
    assert_eq!(host.availability(), AddonAvailability::NotInstalled);
}

#[test]
fn packaging_unsigned_or_foreign_manifests_never_install() {
    let mut forged = signed_manifest();
    forged.manifest.requested_permissions.pop();
    assert!(verify_signed_manifest(&forged, &trusted_keys()).is_err());
    let other_key = SigningKey::from_bytes(&[9; 32]);
    let mut self_signed = signed_manifest();
    self_signed.signature = BASE64.encode(
        other_key
            .sign(self_signed.manifest.digest().as_bytes())
            .to_bytes(),
    );
    assert!(verify_signed_manifest(&self_signed, &trusted_keys()).is_err());
}

#[test]
fn packaging_release_key_config_trusts_only_its_published_public_key() {
    let config: AddonSigningKeyConfig = serde_json::from_str(
        &fs::read_to_string("packaging/app-library/signing-key.json").unwrap(),
    )
    .unwrap();
    assert_eq!(config.key_id, "cortana-addon-2026");
    // The release key is published: its config yields exactly that trusted key.
    assert!(!config.public_key.is_empty());
    let trusted = config.trusted_key().unwrap();
    assert_eq!(trusted.key_id, config.key_id);
    // A manifest signed by any other key under the release key ID is refused.
    let mut forged = signed_manifest();
    forged.key_id = config.key_id.clone();
    assert!(verify_signed_manifest(&forged, &[trusted]).is_err());
}

// ---- context provider / context bundle -----------------------------------

#[tokio::test]
async fn context_provider_serves_a_bundle_the_control_plane_adapter_accepts() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let request = context_request("workspace-a", "proj-a", "agent-a");
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bundle = control_plane_accepts(&body, &request).unwrap();
    assert!(!bundle.evidence.is_empty());
    assert!(
        bundle
            .evidence
            .iter()
            .all(|slice| slice.content.contains("workspace A"))
    );
    assert!(!bundle.degraded);
    assert_eq!(
        bundle.corpus_revision,
        machine.store.corpus_revision().unwrap().to_string()
    );
    assert!(
        CapabilityDescriptor::current()
            .transports
            .contains(&TransportProfile::DirectLocal)
    );
}

#[tokio::test]
async fn context_bundle_never_carries_redacted_memory_or_another_workspace_secret() {
    let machine = machine().await;
    let marker = "redacted-release-secret-7f3a";
    let input: cortana::memory::MemoryInput = serde_json::from_value(json!({
        "kind": "semantic",
        "project": "proj-a",
        "title": "Release deploy credential",
        "content": format!("The release deploy runs from the staging host with {marker}."),
        "acl": ["proj-a"],
    }))
    .unwrap();
    let memory = machine.store.remember(&input).unwrap();
    let app = lane_app(&machine, false);
    let request = context_request("workspace-a", "proj-a", "agent-a");
    let bundle_text = |body: &Value| body.to_string();

    // Before redaction the memory is in scope and reaches the bundle.
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(bundle_text(&body).contains(marker), "{body}");

    // After redaction no slice, citation or digest input carries it.
    assert!(machine.store.forget_memory(&memory.id).unwrap());
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bundle = control_plane_accepts(&body, &request).unwrap();
    assert!(!bundle_text(&body).contains(marker), "{body}");
    assert!(
        bundle
            .memories
            .iter()
            .all(|slice| !slice.content.contains(marker))
    );
    // Workspace B's private document never crosses into workspace A's bundle.
    assert!(!bundle_text(&body).contains("must never see"), "{body}");
}

#[tokio::test]
async fn context_bundle_identity_is_stable_and_respects_request_flags_and_budget() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let request = context_request("workspace-a", "proj-a", "agent-a");
    let (_, first) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    let (_, second) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(first["bundleId"], second["bundleId"]);

    let mut memory_only = request.clone();
    memory_only["includeEvidence"] = json!(false);
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(memory_only.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bundle = control_plane_accepts(&body, &memory_only).unwrap();
    assert!(bundle.evidence.is_empty());

    let mut tight = request;
    tight["maximumTokens"] = json!(256);
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(tight.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(control_plane_accepts(&body, &tight).unwrap().token_count <= 256);
}

// ---- identity / scope -----------------------------------------------------

#[tokio::test]
async fn identity_scope_maps_one_workspace_to_one_approved_scope() {
    let machine = machine().await;
    let app = lane_app(&machine, false);

    // Agent A asking for workspace B's project is refused, not narrowed.
    let cross = context_request("workspace-b", "proj-b", "agent-a");
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(cross),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "unauthorized");

    // A scope digest other than the one approved for the mapping.
    let mut digest = context_request("workspace-a", "proj-a", "agent-a");
    digest["scopeDigest"] = json!(scope_digest("workspace-z"));
    let (status, _) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(digest),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A bearer for one principal cannot speak as another.
    let impersonation = context_request("workspace-a", "proj-a", "agent-a");
    let (status, _) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(impersonation),
        OTHER_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Workspace B's own principal sees only B.
    let own = context_request("workspace-b", "proj-b", "agent-b");
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(own.clone()),
        OTHER_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bundle = control_plane_accepts(&body, &own).unwrap();
    assert!(
        bundle
            .evidence
            .iter()
            .all(|slice| !slice.content.contains("workspace A runs"))
    );

    // Revoking the mapping denies immediately.
    let lane_path = machine.host.state_dir().join("lane.json");
    let mut registry = LocalLaneRegistry::load(&lane_path).unwrap();
    registry.bindings[0].mapping.revoke("owner").unwrap();
    registry.save(&lane_path).unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(context_request("workspace-a", "proj-a", "agent-a")),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(machine.mapping_a.cortana_project_id, "proj-a");
}

// ---- local deployment -----------------------------------------------------

#[tokio::test]
async fn local_deployment_lane_is_loopback_only_and_absent_without_the_addon() {
    let machine = machine().await;
    // The same composition bound to a non-loopback listener refuses the lane.
    let remote = lane_app(&machine, true);
    let (status, body) = call(
        &remote,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(context_request("workspace-a", "proj-a", "agent-a")),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "incompatible");
    assert_eq!(body["transport"], "direct_local");

    // A Cortana server not started from an add-on root has no lane.
    let plain = api::router(
        AppState::new(machine.store.clone(), machine.embedder.clone())
            .with_auth_policy(token_policy()),
    );
    let (status, body) = call(
        &plain,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(context_request("workspace-a", "proj-a", "agent-a")),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "unavailable");
}

// ---- failure matrix -------------------------------------------------------

struct FailingEmbedder;

#[async_trait]
impl Embedder for FailingEmbedder {
    fn fingerprint(&self) -> String {
        "failing:16".into()
    }

    async fn embed(&self, _input: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        anyhow::bail!("embedding backend unavailable")
    }
}

#[tokio::test]
async fn failure_matrix_disabled_unavailable_and_corrupt_are_explicit() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let request = context_request("workspace-a", "proj-a", "agent-a");

    machine.host.deactivate().unwrap();
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable"))
    );
    assert_eq!(body["retryable"], true);
    assert!(body.get("result").is_none());

    machine.host.activate(&machine.verified).unwrap();
    fs::write(machine.host.addon_root().join("install.json"), "{broken").unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    // Uninstall follows service shutdown, which releases the SQLite handles.
    drop(app);
    let Machine {
        _root,
        data_root,
        host,
        store,
        embedder,
        ..
    } = machine;
    drop(store);
    let removal = host.uninstall().unwrap();
    assert!(removal.removed && removal.residue.is_empty());
    assert_eq!(host.availability(), AddonAvailability::NotInstalled);
    assert!(!host.addon_root().exists());

    // Keep the HTTP availability probe independent of the removed add-on store.
    let probe_store = Store::open(&_root.path().join("uninstalled-lane-probe.sqlite3")).unwrap();
    let app = api::router(
        AppState::new(probe_store, embedder)
            .with_auth_policy_for_listener(token_policy(), false)
            .with_addon_root(&data_root),
    );
    let (status, _) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!host.addon_root().exists());
}

#[tokio::test]
async fn failure_matrix_degraded_is_flagged_never_hidden() {
    let machine = machine().await;
    let app = api::router(
        AppState::new(machine.store.clone(), Arc::new(FailingEmbedder))
            .with_auth_policy_for_listener(token_policy(), false)
            .with_addon_root(&machine.data_root),
    );
    let request = context_request("workspace-a", "proj-a", "agent-a");
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bundle = control_plane_accepts(&body, &request).unwrap();
    assert!(
        bundle.degraded,
        "lexical fallback must be reported as degraded"
    );
}

/// An embedding service that never answers, like the default loopback
/// endpoint with nothing listening and the client retrying.
struct HangingEmbedder;

#[async_trait]
impl Embedder for HangingEmbedder {
    fn fingerprint(&self) -> String {
        "hanging:16".into()
    }

    async fn embed(&self, _input: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn failure_matrix_unreachable_embedding_degrades_inside_a_short_deadline() {
    let machine = machine().await;
    let app = api::router(
        AppState::new(machine.store.clone(), Arc::new(HangingEmbedder))
            .with_auth_policy_for_listener(token_policy(), false)
            .with_addon_root(&machine.data_root),
    );
    // The Pi host gives the lane about 1.5 seconds.
    let mut request = context_request("workspace-a", "proj-a", "agent-a");
    request["deadline"] = json!((Utc::now() + Duration::milliseconds(1500)).to_rfc3339());
    let (status, body) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bundle = control_plane_accepts(&body, &request).unwrap();
    assert!(
        bundle.degraded,
        "lexical fallback must be reported as degraded"
    );
    assert!(
        !bundle.evidence.is_empty(),
        "lexical retrieval still finds evidence"
    );
}

#[tokio::test]
async fn failure_matrix_incompatible_over_budget_insufficient_and_timed_out() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let base = context_request("workspace-a", "proj-a", "agent-a");
    let cases: [(&str, Value, StatusCode, &str); 5] = [
        (
            "transport",
            json!("mcp"),
            StatusCode::BAD_REQUEST,
            "incompatible",
        ),
        (
            "scopeDigest",
            json!("sha256:NOT-HEX"),
            StatusCode::BAD_REQUEST,
            "incompatible",
        ),
        (
            "maximumTokens",
            json!(64),
            StatusCode::PAYLOAD_TOO_LARGE,
            "over_budget",
        ),
        (
            "deadline",
            json!((Utc::now() - Duration::seconds(1)).to_rfc3339()),
            StatusCode::GATEWAY_TIMEOUT,
            "timed_out",
        ),
        (
            "includeEvidence",
            json!(false),
            StatusCode::UNPROCESSABLE_ENTITY,
            "insufficient",
        ),
    ];
    for (field, value, expected_status, expected_code) in cases {
        let mut request = base.clone();
        request[field] = value;
        if field == "includeEvidence" {
            request["includeMemory"] = json!(false);
        }
        let (status, body) = call(
            &app,
            Method::POST,
            LOCAL_CONTEXT_PATH,
            Some(request),
            AGENT_TOKEN,
        )
        .await;
        assert_eq!(status, expected_status, "{field}: {body}");
        assert_eq!(body["code"], expected_code, "{field}");
    }
    // Unknown fields are a contract violation, not silently ignored.
    let mut extra = base;
    extra["endpoint"] = json!("http://example.invalid");
    let (status, _) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(extra),
        AGENT_TOKEN,
    )
    .await;
    assert!(status.is_client_error());
}

#[tokio::test]
async fn failure_matrix_stale_pins_are_detectable_by_the_consumer() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let request = context_request("workspace-a", "proj-a", "agent-a");
    let (_, before) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request.clone()),
        AGENT_TOKEN,
    )
    .await;
    let pinned_corpus = before["corpusRevision"].clone();
    let content = "A new runbook revision for workspace A.";
    let vector = machine
        .embedder
        .embed(&[content.to_string()])
        .await
        .unwrap();
    machine
        .store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: "proj-a-update".into(),
                title: "Runbook update".into(),
                content: content.into(),
                uri: None,
                updated_at: Utc::now(),
                project: "proj-a".into(),
                acl: vec!["proj-a".into()],
                metadata: Value::Null,
            },
            &[(content.to_string(), vector[0].clone())],
        )
        .unwrap();
    let (_, after) = call(
        &app,
        Method::POST,
        LOCAL_CONTEXT_PATH,
        Some(request),
        AGENT_TOKEN,
    )
    .await;
    // The adapter's expectedCorpusRevision pin now mismatches: stale is
    // visible, never papered over with the old bundle.
    assert_ne!(after["corpusRevision"], pinned_corpus);
    assert_ne!(after["bundleDigest"], before["bundleDigest"]);
}

// ---- provenance and non-mutation -----------------------------------------

#[tokio::test]
async fn provenance_and_retrieval_never_mutate_state() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    // Seed one approved memory through the proposal flow.
    let proposal = submit(&app, "fact-1").await;
    decide(&app, &proposal, "approved", ADEA_TOKEN).await;
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("{}/apply", proposal_path(&proposal)),
        None,
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let ledger_path = machine.host.state_dir().join("memory-proposals.json");
    let ledger_before = fs::read(&ledger_path).unwrap();
    let revisions = (
        machine.store.corpus_revision().unwrap(),
        machine.store.memory_revision().unwrap(),
    );
    let request = context_request("workspace-a", "proj-a", "agent-a");
    let mut seen_memory = false;
    for _ in 0..3 {
        let (status, body) = call(
            &app,
            Method::POST,
            LOCAL_CONTEXT_PATH,
            Some(request.clone()),
            AGENT_TOKEN,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let bundle = control_plane_accepts(&body, &request).unwrap();
        assert!(bundle.evidence.iter().all(|slice| slice.citation.is_some()));
        assert!(
            bundle
                .memories
                .iter()
                .all(|slice| slice.citation.is_none() && slice.source_ref.starts_with("memory:"))
        );
        assert!(
            bundle
                .evidence
                .iter()
                .all(|slice| !slice.source_ref.starts_with("memory:"))
        );
        seen_memory |= !bundle.memories.is_empty();
    }
    assert!(seen_memory, "the approved memory should be recallable");
    assert_eq!(
        (
            machine.store.corpus_revision().unwrap(),
            machine.store.memory_revision().unwrap()
        ),
        revisions,
        "retrieval mutated Cortana state"
    );
    assert_eq!(fs::read(&ledger_path).unwrap(), ledger_before);
}

// ---- memory write ---------------------------------------------------------

fn proposal_path(record: &Value) -> String {
    format!(
        "/v1/provider/local/memory-proposals/{}",
        record["record"]["proposal"]["proposal_id"]
            .as_str()
            .unwrap()
    )
}

fn proposal_body(key: &str) -> Value {
    // Mapping refs are derived from (consumer, workspace, project).
    let mapping_ref = ExternalWorkspaceMapping::new(
        "adea-agent-hq",
        "workspace-a",
        "proj-a",
        "capability-workspace-a",
        vec!["proj-a".into()],
    )
    .unwrap()
    .mapping_id;
    json!({
        "mapping_ref": mapping_ref,
        "principal_ref": "agent-a",
        "project_ref": "proj-a",
        "idempotency_key": key,
        "content_type": "semantic",
        "title": "Release deploy",
        "content": "The release deploy runs from the staging host.",
        "provenance": {"turn": key},
        "acl": ["proj-a"],
        // Deterministic within a day so a resubmission is byte-identical.
        "expires_at": format!("{}T00:00:00Z", (Utc::now() + Duration::days(2)).date_naive()),
    })
}

async fn submit(app: &Router, key: &str) -> Value {
    let (status, body) = call(
        app,
        Method::POST,
        "/v1/provider/local/memory-proposals",
        Some(proposal_body(key)),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn decide(app: &Router, record: &Value, decision: &str, token: &str) -> (StatusCode, Value) {
    let proposal = &record["record"]["proposal"];
    call(
        app,
        Method::POST,
        &format!("{}/decision", proposal_path(record)),
        Some(json!({
            "proposal_id": proposal["proposal_id"],
            "proposal_digest": proposal["proposal_digest"],
            "decision": decision,
            "approver_ref": "octy-host",
            "approval_ref": "agent-hq-approval-1",
        })),
        token,
    )
    .await
}

#[tokio::test]
async fn memory_write_only_agent_hq_approved_idempotent_writes_land() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let revision_start = machine.store.memory_revision().unwrap();

    let proposal = submit(&app, "fact-approve").await;
    assert_eq!(proposal["record"]["state"]["state"], "pending_approval");
    assert_eq!(proposal["effect"]["status"], "pending");
    let resubmitted = submit(&app, "fact-approve").await;
    assert_eq!(resubmitted["record"], proposal["record"]);

    // Nothing writes before approval.
    let apply = format!("{}/apply", proposal_path(&proposal));
    let (status, body) = call(&app, Method::POST, &apply, None, AGENT_TOKEN).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("not_approved"))
    );
    assert_eq!(machine.store.memory_revision().unwrap(), revision_start);

    // The agent cannot approve its own proposal, even naming the approver.
    let (status, _) = decide(&app, &proposal, "approved", AGENT_TOKEN).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, decided) = decide(&app, &proposal, "approved", ADEA_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["record"]["state"]["state"], "approved");

    let (status, applied) = call(&app, Method::POST, &apply, None, AGENT_TOKEN).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(applied["record"]["state"]["state"], "applied");
    assert_eq!(applied["effect"]["status"], "applied");
    assert_eq!(applied["effect"]["approving_principal_ref"], "octy-host");
    let revision_after = machine.store.memory_revision().unwrap();
    assert_eq!(revision_after, revision_start + 1);

    let (_, again) = call(&app, Method::POST, &apply, None, AGENT_TOKEN).await;
    assert_eq!(again["record"], applied["record"]);
    assert_eq!(machine.store.memory_revision().unwrap(), revision_after);

    let (status, view) = call(
        &app,
        Method::GET,
        &proposal_path(&proposal),
        None,
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["record"]["state"]["state"], "applied");

    // Rejection is terminal and writes nothing.
    let rejected = submit(&app, "fact-reject").await;
    let (status, _) = decide(&app, &rejected, "rejected", ADEA_TOKEN).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("{}/apply", proposal_path(&rejected)),
        None,
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(machine.store.memory_revision().unwrap(), revision_after);
}

#[tokio::test]
async fn memory_write_review_queue_is_the_approvers_own_mapping_only() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let proposal = submit(&app, "fact-queue").await;

    let (status, queue) = call(
        &app,
        Method::GET,
        "/v1/provider/local/memory-proposals",
        None,
        ADEA_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    let queue = queue.as_array().unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0]["record"], proposal["record"]);
    assert_eq!(queue[0]["effect"]["status"], "pending");

    // Agents never read the review queue, their own or another workspace's.
    for token in [AGENT_TOKEN, OTHER_TOKEN] {
        let (status, _) = call(
            &app,
            Method::GET,
            "/v1/provider/local/memory-proposals",
            None,
            token,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn memory_write_proposals_are_reachable_only_by_submitter_and_mapping_approver() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let proposal = submit(&app, "fact-scoped").await;
    let path = proposal_path(&proposal);
    let ledger_path = machine.host.state_dir().join("memory-proposals.json");

    // Another workspace's agent can neither see nor act on the proposal, and
    // the answer does not reveal that it exists.
    for (method, route) in [
        (Method::GET, path.clone()),
        (Method::POST, format!("{path}/apply")),
        (Method::POST, format!("{path}/reconcile")),
    ] {
        let (status, body) = call(&app, method, &route, None, OTHER_TOKEN).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::NOT_FOUND, Some("not_found")),
            "{route}"
        );
    }

    // The submitter and its mapping's approver can read it, and a status read
    // never rewrites the ledger.
    let ledger_before = fs::read(&ledger_path).unwrap();
    for token in [AGENT_TOKEN, ADEA_TOKEN] {
        let (status, view) = call(&app, Method::GET, &path, None, token).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        assert_eq!(view["record"], proposal["record"]);
    }
    assert_eq!(fs::read(&ledger_path).unwrap(), ledger_before);

    decide(&app, &proposal, "approved", ADEA_TOKEN).await;
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("{path}/apply"),
        None,
        OTHER_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, applied) = call(
        &app,
        Method::POST,
        &format!("{path}/apply"),
        None,
        ADEA_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");

    let audit = machine.store.audit_events(50).unwrap();
    let applies = audit
        .iter()
        .filter(|event| event.action == "memory_proposal_apply")
        .map(|event| (event.principal.as_str(), event.outcome.as_str()))
        .collect::<Vec<_>>();
    assert!(applies.contains(&("agent-b", "error:404")), "{applies:?}");
    assert!(applies.contains(&("octy-host", "ok")), "{applies:?}");
}

#[tokio::test]
async fn memory_write_reconciliation_resolves_from_the_authoritative_store() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    let proposal = submit(&app, "fact-reconcile").await;
    decide(&app, &proposal, "approved", ADEA_TOKEN).await;

    // Simulate a crash after the store committed but before the ledger
    // recorded it: park the proposal in reconciliation_required.
    let ledger_path = machine.host.state_dir().join("memory-proposals.json");
    let mut ledger = cortana::memory_proposal::ProposalLedger::load(&ledger_path).unwrap();
    let id = proposal["record"]["proposal"]["proposal_id"]
        .as_str()
        .unwrap()
        .to_string();
    let writer = cortana::memory_proposal::StoreMemoryWriter::new(&machine.store);
    use cortana::memory_proposal::MemoryEffectWriter as _;
    let landed = writer.write(&ledger.get(&id).unwrap().proposal);
    assert!(matches!(
        landed,
        cortana::memory_proposal::WriteAttempt::Applied { .. }
    ));
    let record = ledger.records.get_mut(&id).unwrap();
    record.state = cortana::memory_proposal::ProposalState::ReconciliationRequired {
        approver_ref: "octy-host".into(),
        approval_ref: "agent-hq-approval-1".into(),
    };
    ledger.save(&ledger_path).unwrap();
    let revision = machine.store.memory_revision().unwrap();

    let path = proposal_path(&proposal);
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{path}/apply"),
        None,
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("reconciliation_required"))
    );
    let (_, view) = call(&app, Method::GET, &path, None, AGENT_TOKEN).await;
    assert_eq!(view["effect"]["status"], "ambiguous");

    let (status, reconciled) = call(
        &app,
        Method::POST,
        &format!("{path}/reconcile"),
        None,
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reconciled["record"]["state"]["state"], "applied");
    assert_eq!(
        machine.store.memory_revision().unwrap(),
        revision,
        "reconcile must not write again"
    );
}

#[tokio::test]
async fn memory_write_is_unavailable_when_the_addon_is_disabled() {
    let machine = machine().await;
    let app = lane_app(&machine, false);
    machine.host.deactivate().unwrap();
    let (status, body) = call(
        &app,
        Method::POST,
        "/v1/provider/local/memory-proposals",
        Some(proposal_body("fact-disabled")),
        AGENT_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "unavailable");
    assert!(
        !machine
            .host
            .state_dir()
            .join("memory-proposals.json")
            .exists()
    );
}

#[derive(Clone, Copy)]
enum LaneRerankerBehavior {
    Ready,
    Failed,
    Hanging,
}

struct LaneRerankerFixture {
    behavior: LaneRerankerBehavior,
    seen: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl cortana::rerank::Reranker for LaneRerankerFixture {
    async fn rerank(
        &self,
        _query: &str,
        documents: &[String],
    ) -> anyhow::Result<Vec<cortana::rerank::RerankedDocument>> {
        self.seen.lock().unwrap().extend_from_slice(documents);
        match self.behavior {
            LaneRerankerBehavior::Failed => anyhow::bail!("synthetic private lane diagnostic"),
            LaneRerankerBehavior::Hanging => std::future::pending().await,
            LaneRerankerBehavior::Ready => Ok(documents
                .iter()
                .enumerate()
                .map(|(index, text)| cortana::rerank::RerankedDocument {
                    index,
                    score: if text.contains("two service environments") {
                        2.0
                    } else {
                        0.0
                    },
                })
                .collect()),
        }
    }
    fn fingerprint(&self) -> String {
        "synthetic-lane-reranker-v1".into()
    }
}

#[tokio::test]
async fn local_lane_reranks_only_approved_evidence_and_falls_back_inside_its_deadline() {
    let machine = machine().await;
    let query = "deployment guidance";
    let embedding = machine
        .embedder
        .embed(&[query.into()])
        .await
        .unwrap()
        .remove(0);
    let mut records = (0..21)
        .map(|index| {
            (
                format!("distractor-{index}"),
                format!("deployment guidance deployment guidance {index}"),
                vec!["proj-a".into()],
            )
        })
        .collect::<Vec<_>>();
    records.push((
        "semantic".into(),
        "Use two service environments for workspace A releases.".into(),
        vec!["proj-a".into()],
    ));
    records.push((
        "private-acl".into(),
        "private ACL two service environments".into(),
        vec!["proj-b".into()],
    ));
    for (id, content, acl) in records {
        machine
            .store
            .upsert(
                &Document {
                    source: "notes".into(),
                    source_id: id.clone(),
                    title: content.clone(),
                    content: content.clone(),
                    uri: Some(format!("https://example.invalid/{id}")),
                    updated_at: Utc::now(),
                    project: "proj-a".into(),
                    acl,
                    metadata: Value::Null,
                },
                &[(content, embedding.clone())],
            )
            .unwrap();
    }
    let corpus = machine.store.corpus_revision().unwrap();
    for (behavior, hanging_embedding) in [
        (LaneRerankerBehavior::Ready, false),
        (LaneRerankerBehavior::Failed, false),
        (LaneRerankerBehavior::Hanging, false),
        (LaneRerankerBehavior::Hanging, true),
    ] {
        let model = Arc::new(LaneRerankerFixture {
            behavior,
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let embedder = if hanging_embedding {
            Arc::new(HangingEmbedder) as Arc<dyn Embedder>
        } else {
            machine.embedder.clone()
        };
        let app = api::router(
            AppState::new(machine.store.clone(), embedder)
                .with_auth_policy_for_listener(token_policy(), false)
                .with_addon_root(&machine.data_root)
                .with_reranker(Some(model.clone())),
        );
        let mut request = context_request("workspace-a", "proj-a", "agent-a");
        request["objective"] = json!(query);
        request["includeMemory"] = json!(false);
        let (status, _) = call(
            &app,
            Method::POST,
            LOCAL_CONTEXT_PATH,
            Some(request.clone()),
            OTHER_TOKEN,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(model.seen.lock().unwrap().is_empty());
        let mut memory_only = request.clone();
        memory_only["includeEvidence"] = json!(false);
        memory_only["includeMemory"] = json!(true);
        let (status, _) = call(
            &app,
            Method::POST,
            LOCAL_CONTEXT_PATH,
            Some(memory_only),
            AGENT_TOKEN,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(model.seen.lock().unwrap().is_empty());
        request["deadline"] = json!((Utc::now() + Duration::milliseconds(1500)).to_rfc3339());
        let (status, body) = tokio::time::timeout(
            std::time::Duration::from_millis(1500),
            call(
                &app,
                Method::POST,
                LOCAL_CONTEXT_PATH,
                Some(request.clone()),
                AGENT_TOKEN,
            ),
        )
        .await
        .expect("reranker must degrade before the lane deadline");
        assert_eq!(status, StatusCode::OK, "{body}");
        let bundle = control_plane_accepts(&body, &request).unwrap();
        assert!(!bundle.evidence.is_empty());
        let ready = matches!(behavior, LaneRerankerBehavior::Ready);
        assert_eq!(bundle.degraded, !ready);
        if ready {
            assert_eq!(bundle.evidence[0].source_ref, "notes:semantic");
        }
        assert!(
            !body
                .to_string()
                .contains("synthetic private lane diagnostic")
        );
        let sent = model.seen.lock().unwrap();
        assert!(sent.len() > 20, "rerank before the lane evidence cap");
        assert!(sent.len() <= 50);
        assert!(
            sent.iter()
                .all(|text| !text.to_lowercase().contains("private")
                    && !text.contains("Workspace B"))
        );
        assert_eq!(machine.store.corpus_revision().unwrap(), corpus);
    }
}
