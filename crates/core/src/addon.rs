//! App Library add-on packaging and lifecycle (`cortana.addon.v1`).
//!
//! Cortana reaches Adea users only as an opt-in App Library add-on. The
//! signed manifest declares exactly what the add-on may do; installing it is
//! the opt-in, and uninstalling it removes every byte the add-on created.
//! Adea agents never depend on any of this: a missing, disabled, or corrupt
//! installation resolves to an explicit unavailable state that consumers treat
//! as the no-provider baseline.
//!
//! All add-on state lives under one owner-only root
//! (`<data_root>/addons/cortana`). The Cortana store, configuration, lane
//! bindings, and memory-proposal ledger are placed inside it, which is what
//! makes residue-free removal checkable.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{SecondsFormat, Utc};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    contracts::{CONTEXT_CONTRACT_VERSION, stable_json_digest},
    memory_proposal::MEMORY_PROPOSAL_CONTRACT_VERSION,
    provider::{PROVIDER_CONTRACT_VERSION, TransportProfile},
};

pub const ADDON_CONTRACT_VERSION: &str = "cortana.addon.v1";
/// App Library entry ID. Adea compiles this ID into its trusted add-on
/// registry; a catalog record can never introduce or retarget it.
pub const ADDON_ENTRY_ID: &str = "adea.addon.cortana";
/// Data-root-relative directory that holds every byte the add-on owns.
pub const ADDON_DATA_LOCATION: &str = "addons/cortana";

const INSTALL_RECORD: &str = "install.json";
const STATE_DIR: &str = "state";
const STORE_DIR: &str = "store";

/// Permissions the add-on can request. Each one must be approved explicitly
/// at install time; activation re-checks that the approved set still covers
/// the manifest.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AddonPermission {
    /// Serve ContextBundles to the co-located Control Plane.
    ContextRead,
    /// Accept bounded MemoryWriteProposals from mapped agents.
    MemoryPropose,
    /// Apply proposals that Agent HQ approved.
    MemoryWriteApproved,
    /// Bind a loopback-only HTTP listener on this machine.
    LoopbackService,
    /// Run as a supervised optional process of the local stack.
    SupervisedProcess,
    /// Reach the sources the user configures (GitHub, Google, Slack, ...).
    ConnectorEgress,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AddonInstallKind {
    /// Installed into the owner-only app data root, never into the app bundle.
    ManagedDataDir,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddonManifest {
    pub contract_version: String,
    pub entry_id: String,
    pub product: String,
    pub version: String,
    /// SHA-256 of the signed release artifact the manifest describes.
    pub artifact_digest: String,
    pub provider_contract_version: String,
    pub context_contract_version: String,
    pub memory_proposal_contract_version: String,
    pub requested_permissions: Vec<AddonPermission>,
    /// Only `direct_local`: the add-on serves its own machine, never a cloud
    /// round trip.
    pub transports: Vec<TransportProfile>,
    pub install_kind: AddonInstallKind,
    pub data_location: String,
    /// Always false: an optional component never gates baseline readiness.
    pub required: bool,
}

impl AddonManifest {
    /// The manifest for this build. `artifact_digest` is filled by the
    /// release lane that signs the artifact.
    pub fn current(version: &str, artifact_digest: &str) -> Self {
        Self {
            contract_version: ADDON_CONTRACT_VERSION.into(),
            entry_id: ADDON_ENTRY_ID.into(),
            product: "Cortana".into(),
            version: version.into(),
            artifact_digest: artifact_digest.into(),
            provider_contract_version: PROVIDER_CONTRACT_VERSION.into(),
            context_contract_version: CONTEXT_CONTRACT_VERSION.into(),
            memory_proposal_contract_version: MEMORY_PROPOSAL_CONTRACT_VERSION.into(),
            requested_permissions: vec![
                AddonPermission::ContextRead,
                AddonPermission::MemoryPropose,
                AddonPermission::MemoryWriteApproved,
                AddonPermission::LoopbackService,
                AddonPermission::SupervisedProcess,
                AddonPermission::ConnectorEgress,
            ],
            transports: vec![TransportProfile::DirectLocal],
            install_kind: AddonInstallKind::ManagedDataDir,
            data_location: ADDON_DATA_LOCATION.into(),
            required: false,
        }
    }

    pub fn digest(&self) -> String {
        stable_json_digest(self)
    }

    /// Structural checks every manifest must pass before its signature is
    /// even considered.
    pub fn validate(&self) -> std::result::Result<(), AddonError> {
        let structural = self.contract_version == ADDON_CONTRACT_VERSION
            && self.entry_id == ADDON_ENTRY_ID
            && self.data_location == ADDON_DATA_LOCATION
            && !self.required
            && self.install_kind == AddonInstallKind::ManagedDataDir
            && is_sha256_hex(&self.artifact_digest)
            && !self.version.trim().is_empty()
            && self.version.len() <= 64
            && !self.requested_permissions.is_empty();
        if !structural {
            return Err(AddonError::ManifestInvalid);
        }
        if self.transports != [TransportProfile::DirectLocal] {
            return Err(AddonError::TransportNotLocal);
        }
        if self.provider_contract_version != PROVIDER_CONTRACT_VERSION
            || self.context_contract_version != CONTEXT_CONTRACT_VERSION
            || self.memory_proposal_contract_version != MEMORY_PROPOSAL_CONTRACT_VERSION
        {
            return Err(AddonError::Incompatible);
        }
        let mut sorted = self.requested_permissions.clone();
        sorted.sort();
        sorted.dedup();
        if sorted.len() != self.requested_permissions.len() {
            return Err(AddonError::ManifestInvalid);
        }
        Ok(())
    }
}

/// A manifest plus its detached Ed25519 signature over the manifest digest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedAddonManifest {
    pub manifest: AddonManifest,
    pub key_id: String,
    /// Base64 Ed25519 signature over the ASCII manifest digest.
    pub signature: String,
}

/// A release signing key the host trusts. The key set is supplied by the
/// installing host (compiled into Adea), never by the catalog record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustedAddonKey {
    pub key_id: String,
    pub public_key: [u8; 32],
}

/// A manifest whose structure and signature were verified. Only the verifier
/// constructs it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedAddonManifest {
    manifest: AddonManifest,
    digest: String,
}

impl VerifiedAddonManifest {
    pub fn manifest(&self) -> &AddonManifest {
        &self.manifest
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// Stable, machine-readable add-on failure reasons, in the order the
/// verifier and lifecycle check them.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonError {
    ManifestInvalid,
    TransportNotLocal,
    Incompatible,
    UntrustedKey,
    SignatureInvalid,
    PermissionsNotApproved,
    NotInstalled,
    AlreadyInstalledDifferentVersion,
    IntegrityFailure,
    StillActive,
    Corrupt,
}

impl std::fmt::Display for AddonError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = serde_json::to_value(self)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "addon_error".into());
        formatter.write_str(&text)
    }
}

impl std::error::Error for AddonError {}

pub fn verify_signed_manifest(
    signed: &SignedAddonManifest,
    trusted_keys: &[TrustedAddonKey],
) -> std::result::Result<VerifiedAddonManifest, AddonError> {
    signed.manifest.validate()?;
    let key = trusted_keys
        .iter()
        .find(|key| key.key_id == signed.key_id)
        .ok_or(AddonError::UntrustedKey)?;
    let verifying =
        VerifyingKey::from_bytes(&key.public_key).map_err(|_| AddonError::UntrustedKey)?;
    let signature = BASE64
        .decode(signed.signature.as_bytes())
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or(AddonError::SignatureInvalid)?;
    let digest = signed.manifest.digest();
    verifying
        .verify(digest.as_bytes(), &signature)
        .map_err(|_| AddonError::SignatureInvalid)?;
    Ok(VerifiedAddonManifest {
        manifest: signed.manifest.clone(),
        digest,
    })
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonActivation {
    Installed,
    Active,
    Disabled,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddonInstallRecord {
    pub contract_version: String,
    pub entry_id: String,
    pub version: String,
    pub manifest_digest: String,
    pub approved_permissions: Vec<AddonPermission>,
    pub activation: AddonActivation,
    pub installed_at: String,
    pub updated_at: String,
}

/// What a consumer sees. Everything except `Active` is the no-provider
/// baseline for the consumer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonAvailability {
    NotInstalled,
    Installed,
    Active,
    Disabled,
    Corrupt,
}

impl AddonAvailability {
    pub fn serves_requests(self) -> bool {
        self == Self::Active
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RemovalReport {
    pub removed: bool,
    /// Paths left under the add-on root after removal. Always empty on
    /// success; a non-empty list is a certification failure.
    pub residue: Vec<String>,
}

/// Lifecycle host for one machine's data root (a desktop or a user's VPS:
/// both run the same Local composition).
#[derive(Clone, Debug)]
pub struct AddonHost {
    data_root: PathBuf,
}

impl AddonHost {
    pub fn new(data_root: impl Into<PathBuf>) -> Self {
        Self {
            data_root: data_root.into(),
        }
    }

    pub fn addon_root(&self) -> PathBuf {
        self.data_root.join(ADDON_DATA_LOCATION)
    }

    pub fn state_dir(&self) -> PathBuf {
        self.addon_root().join(STATE_DIR)
    }

    pub fn store_dir(&self) -> PathBuf {
        self.addon_root().join(STORE_DIR)
    }

    fn record_path(&self) -> PathBuf {
        self.addon_root().join(INSTALL_RECORD)
    }

    pub fn record(&self) -> std::result::Result<Option<AddonInstallRecord>, AddonError> {
        let path = self.record_path();
        if !path.exists() {
            return Ok(None);
        }
        let record: AddonInstallRecord = read_json(&path).map_err(|_| AddonError::Corrupt)?;
        if record.contract_version != ADDON_CONTRACT_VERSION || record.entry_id != ADDON_ENTRY_ID {
            return Err(AddonError::Corrupt);
        }
        Ok(Some(record))
    }

    pub fn availability(&self) -> AddonAvailability {
        match self.record() {
            Ok(None) => AddonAvailability::NotInstalled,
            Err(_) => AddonAvailability::Corrupt,
            Ok(Some(record)) => match record.activation {
                AddonActivation::Installed => AddonAvailability::Installed,
                AddonActivation::Active => AddonAvailability::Active,
                AddonActivation::Disabled => AddonAvailability::Disabled,
            },
        }
    }

    /// Install is the opt-in. Every requested permission must be in the
    /// owner's approved set. Re-installing the same signed manifest is a
    /// no-op; a different manifest is refused (updates belong to the release
    /// lane's verified update path).
    pub fn install(
        &self,
        verified: &VerifiedAddonManifest,
        approved_permissions: &[AddonPermission],
    ) -> std::result::Result<AddonInstallRecord, AddonError> {
        let manifest = verified.manifest();
        if !manifest
            .requested_permissions
            .iter()
            .all(|permission| approved_permissions.contains(permission))
        {
            return Err(AddonError::PermissionsNotApproved);
        }
        if let Some(existing) = self.record()? {
            if existing.manifest_digest == verified.digest() {
                return Ok(existing);
            }
            return Err(AddonError::AlreadyInstalledDifferentVersion);
        }
        let now = now();
        let mut approved = manifest.requested_permissions.clone();
        approved.sort();
        let record = AddonInstallRecord {
            contract_version: ADDON_CONTRACT_VERSION.into(),
            entry_id: ADDON_ENTRY_ID.into(),
            version: manifest.version.clone(),
            manifest_digest: verified.digest().into(),
            approved_permissions: approved,
            activation: AddonActivation::Installed,
            installed_at: now.clone(),
            updated_at: now,
        };
        for directory in [self.addon_root(), self.state_dir(), self.store_dir()] {
            create_owner_only_dir(&directory).map_err(|_| AddonError::Corrupt)?;
        }
        write_json_atomic(&self.record_path(), &record).map_err(|_| AddonError::Corrupt)?;
        Ok(record)
    }

    /// Activation re-verifies the installed digest against the manifest the
    /// host verified this launch, so a swapped record cannot activate.
    pub fn activate(
        &self,
        verified: &VerifiedAddonManifest,
    ) -> std::result::Result<AddonInstallRecord, AddonError> {
        let mut record = self.record()?.ok_or(AddonError::NotInstalled)?;
        if record.manifest_digest != verified.digest() {
            return Err(AddonError::IntegrityFailure);
        }
        if !verified
            .manifest()
            .requested_permissions
            .iter()
            .all(|permission| record.approved_permissions.contains(permission))
        {
            return Err(AddonError::PermissionsNotApproved);
        }
        self.set_activation(&mut record, AddonActivation::Active)?;
        Ok(record)
    }

    pub fn deactivate(&self) -> std::result::Result<AddonInstallRecord, AddonError> {
        let mut record = self.record()?.ok_or(AddonError::NotInstalled)?;
        self.set_activation(&mut record, AddonActivation::Disabled)?;
        Ok(record)
    }

    /// Remove every byte the add-on owns. The supervisor must have stopped
    /// the process first, so an active add-on is refused. A corrupt record
    /// does not block removal: the owner must always be able to opt out.
    pub fn uninstall(&self) -> std::result::Result<RemovalReport, AddonError> {
        let root = self.addon_root();
        if !root.exists() {
            return Ok(RemovalReport {
                removed: false,
                residue: Vec::new(),
            });
        }
        if let Ok(Some(record)) = self.record()
            && record.activation == AddonActivation::Active
        {
            return Err(AddonError::StillActive);
        }
        fs::remove_dir_all(&root).map_err(|_| AddonError::Corrupt)?;
        // Prune the now-empty `addons/` parent only when nothing else lives
        // there, so other add-ons are untouched.
        if let Some(parent) = root.parent()
            && parent != self.data_root
            && fs::read_dir(parent).is_ok_and(|mut entries| entries.next().is_none())
        {
            let _ = fs::remove_dir(parent);
        }
        Ok(RemovalReport {
            removed: true,
            residue: residue_under(&root),
        })
    }

    fn set_activation(
        &self,
        record: &mut AddonInstallRecord,
        activation: AddonActivation,
    ) -> std::result::Result<(), AddonError> {
        record.activation = activation;
        record.updated_at = now();
        write_json_atomic(&self.record_path(), record).map_err(|_| AddonError::Corrupt)
    }
}

fn residue_under(root: &Path) -> Vec<String> {
    let mut residue = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        if !path.exists() {
            continue;
        }
        residue.push(path.display().to_string());
        if let Ok(entries) = fs::read_dir(&path) {
            pending.extend(entries.flatten().map(|entry| entry.path()));
        }
    }
    residue
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .chars()
            .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character))
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub(crate) fn create_owner_only_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write JSON through a sibling temporary file and rename, so a crash never
/// leaves a torn record.
pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("state path has no parent"))?;
    ensure!(parent.exists(), "state directory is missing");
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&serde_json::to_vec_pretty(value)?)?;
    temporary.as_file().sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o600))?;
    }
    temporary
        .persist(path)
        .map_err(|error| anyhow::anyhow!("persisting state: {}", error.error))?;
    Ok(())
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    if bytes.len() > 16 * 1024 * 1024 {
        bail!("state file exceeds 16 MiB");
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;

    fn signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    fn trusted() -> Vec<TrustedAddonKey> {
        vec![TrustedAddonKey {
            key_id: "release-2026b".into(),
            public_key: signing_key().verifying_key().to_bytes(),
        }]
    }

    fn signed(manifest: AddonManifest) -> SignedAddonManifest {
        let signature = signing_key().sign(manifest.digest().as_bytes());
        SignedAddonManifest {
            manifest,
            key_id: "release-2026b".into(),
            signature: BASE64.encode(signature.to_bytes()),
        }
    }

    fn manifest() -> AddonManifest {
        AddonManifest::current("1.2.3", &"a".repeat(64))
    }

    #[test]
    fn signed_manifest_verifies_and_tampering_fails_closed() {
        let good = signed(manifest());
        assert!(verify_signed_manifest(&good, &trusted()).is_ok());

        let mut tampered = good.clone();
        tampered.manifest.version = "9.9.9".into();
        assert_eq!(
            verify_signed_manifest(&tampered, &trusted()),
            Err(AddonError::SignatureInvalid)
        );

        let mut unknown_key = good.clone();
        unknown_key.key_id = "someone-else".into();
        assert_eq!(
            verify_signed_manifest(&unknown_key, &trusted()),
            Err(AddonError::UntrustedKey)
        );

        let mut garbage = good;
        garbage.signature = "not base64!".into();
        assert_eq!(
            verify_signed_manifest(&garbage, &trusted()),
            Err(AddonError::SignatureInvalid)
        );
    }

    #[test]
    fn manifest_rejects_remote_transports_required_flag_and_foreign_entries() {
        let mut remote = manifest();
        remote.transports.push(TransportProfile::RemoteBroker);
        assert_eq!(remote.validate(), Err(AddonError::TransportNotLocal));

        let mut required = manifest();
        required.required = true;
        assert_eq!(required.validate(), Err(AddonError::ManifestInvalid));

        let mut foreign = manifest();
        foreign.entry_id = "adea.app.agent".into();
        assert_eq!(foreign.validate(), Err(AddonError::ManifestInvalid));

        let mut escaping = manifest();
        escaping.data_location = "../../etc".into();
        assert_eq!(escaping.validate(), Err(AddonError::ManifestInvalid));

        let mut old = manifest();
        old.provider_contract_version = "cortana.provider.v0".into();
        assert_eq!(old.validate(), Err(AddonError::Incompatible));
    }

    #[test]
    fn install_requires_every_permission_and_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let host = AddonHost::new(root.path());
        let verified = verify_signed_manifest(&signed(manifest()), &trusted()).unwrap();
        assert_eq!(host.availability(), AddonAvailability::NotInstalled);
        assert_eq!(
            host.install(&verified, &[AddonPermission::ContextRead]),
            Err(AddonError::PermissionsNotApproved)
        );
        assert!(!host.addon_root().exists());

        let all = verified.manifest().requested_permissions.clone();
        let first = host.install(&verified, &all).unwrap();
        let again = host.install(&verified, &all).unwrap();
        assert_eq!(first, again);
        assert_eq!(host.availability(), AddonAvailability::Installed);

        let other = verify_signed_manifest(
            &signed(AddonManifest::current("2.0.0", &"b".repeat(64))),
            &trusted(),
        )
        .unwrap();
        assert_eq!(
            host.install(&other, &all),
            Err(AddonError::AlreadyInstalledDifferentVersion)
        );
        assert_eq!(host.activate(&other), Err(AddonError::IntegrityFailure));
    }

    #[cfg(unix)]
    #[test]
    fn addon_root_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let host = AddonHost::new(root.path());
        let verified = verify_signed_manifest(&signed(manifest()), &trusted()).unwrap();
        host.install(
            &verified,
            &verified.manifest().requested_permissions.clone(),
        )
        .unwrap();
        let mode = fs::metadata(host.addon_root())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn uninstall_refuses_while_active_then_leaves_no_residue() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("baseline.txt"), "adea baseline").unwrap();
        let host = AddonHost::new(root.path());
        let verified = verify_signed_manifest(&signed(manifest()), &trusted()).unwrap();
        host.install(
            &verified,
            &verified.manifest().requested_permissions.clone(),
        )
        .unwrap();
        host.activate(&verified).unwrap();
        fs::write(host.store_dir().join("cortana.sqlite3"), "db").unwrap();
        assert_eq!(host.uninstall(), Err(AddonError::StillActive));

        host.deactivate().unwrap();
        assert_eq!(host.availability(), AddonAvailability::Disabled);
        let report = host.uninstall().unwrap();
        assert!(report.removed);
        assert!(report.residue.is_empty());
        assert!(!root.path().join("addons").exists());
        let remaining: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(remaining, vec!["baseline.txt".to_string()]);
        assert_eq!(host.availability(), AddonAvailability::NotInstalled);
    }

    #[test]
    fn corrupt_record_is_unavailable_but_still_removable() {
        let root = tempfile::tempdir().unwrap();
        let host = AddonHost::new(root.path());
        create_owner_only_dir(&host.addon_root()).unwrap();
        fs::write(host.record_path(), "{not json").unwrap();
        assert_eq!(host.availability(), AddonAvailability::Corrupt);
        assert!(!host.availability().serves_requests());
        let report = host.uninstall().unwrap();
        assert!(report.residue.is_empty());
    }
}
