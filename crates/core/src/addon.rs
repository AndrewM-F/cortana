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
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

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
/// The signed manifest the installing host places beside `install.json`.
const SIGNED_MANIFEST: &str = "manifest.json";
/// The largest state file Cortana reads (install record, signed manifest,
/// lane bindings, proposal ledger).
const MAX_STATE_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// The release signing key this build trusts, compiled in from
/// `packaging/app-library/signing-key.json`.
const RELEASE_SIGNING_KEY_CONFIG: &str =
    include_str!("../../../packaging/app-library/signing-key.json");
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

    /// The artifact bytes must be exactly the ones the signed manifest names.
    pub fn verify_artifact(&self, artifact: &[u8]) -> std::result::Result<(), AddonError> {
        if artifact_digest(artifact) == self.manifest.artifact_digest {
            Ok(())
        } else {
            Err(AddonError::IntegrityFailure)
        }
    }
}

/// The add-on release signing key, as `packaging/app-library/signing-key.json`
/// names it: one key ID and its raw 32-byte Ed25519 public key in base64. The
/// public key stays empty until the owner publishes it, and an empty or
/// malformed key trusts nothing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddonSigningKeyConfig {
    pub key_id: String,
    pub public_key: String,
}

impl AddonSigningKeyConfig {
    pub fn trusted_key(&self) -> std::result::Result<TrustedAddonKey, AddonError> {
        let public_key = BASE64
            .decode(self.public_key.as_bytes())
            .ok()
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .filter(|bytes| VerifyingKey::from_bytes(bytes).is_ok_and(|key| !key.is_weak()))
            .ok_or(AddonError::UntrustedKey)?;
        Ok(TrustedAddonKey {
            key_id: self.key_id.clone(),
            public_key,
        })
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
    // `verify_strict` also rejects small-order keys and non-canonical
    // signature encodings, so one manifest has exactly one valid signature.
    verifying
        .verify_strict(digest.as_bytes(), &signature)
        .map_err(|_| AddonError::SignatureInvalid)?;
    Ok(VerifiedAddonManifest {
        manifest: signed.manifest.clone(),
        digest,
    })
}

/// The release signing keys this build trusts: the published key in
/// `packaging/app-library/signing-key.json`. An unpublished key trusts nothing.
pub fn release_trusted_keys() -> Vec<TrustedAddonKey> {
    serde_json::from_str::<AddonSigningKeyConfig>(RELEASE_SIGNING_KEY_CONFIG)
        .ok()
        .and_then(|config| config.trusted_key().ok())
        .into_iter()
        .collect()
}

/// SHA-256 of a release artifact in the form `artifact_digest` carries:
/// 64 lowercase hex characters.
pub fn artifact_digest(artifact: &[u8]) -> String {
    Sha256::digest(artifact)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// [`artifact_digest`] of a file, streamed so a large binary is never held in
/// memory.
pub fn artifact_file_digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer)
            .with_context(|| format!("reading {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// DER prefix of an Ed25519 PKCS#8 v1 private key; the 32-byte seed follows.
const ED25519_PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// An Ed25519 private key from PKCS#8 PEM, the form `node:crypto` and
/// `openssl genpkey` write. Errors never echo key material.
pub fn signing_key_from_pkcs8_pem(pem: &str) -> Result<SigningKey> {
    let body: Zeroizing<String> = Zeroizing::new(
        pem.trim()
            .strip_prefix("-----BEGIN PRIVATE KEY-----")
            .and_then(|rest| rest.strip_suffix("-----END PRIVATE KEY-----"))
            .context("the signing key is not a PKCS#8 PEM private key")?
            .split_whitespace()
            .collect(),
    );
    let der = Zeroizing::new(
        BASE64
            .decode(body.as_bytes())
            .ok()
            .context("the signing key PEM is not valid base64")?,
    );
    ensure!(
        der.len() == 48 && der[..16] == ED25519_PKCS8_PREFIX,
        "the signing key is not an Ed25519 PKCS#8 private key"
    );
    let mut seed = Zeroizing::new([0_u8; 32]);
    seed.copy_from_slice(&der[16..]);
    Ok(SigningKey::from_bytes(&seed))
}

/// Sign the manifest for one release artifact: this build's manifest for
/// `version`, naming the artifact's digest, signed over the manifest digest.
/// The result must verify against the configured trusted key and the artifact
/// before it is returned, so a configuration without a public key, or a
/// signing key other than the configured one, is refused.
pub fn sign_artifact_manifest(
    artifact: &[u8],
    version: &str,
    config: &AddonSigningKeyConfig,
    signing_key: &SigningKey,
) -> std::result::Result<SignedAddonManifest, AddonError> {
    let trusted = config.trusted_key()?;
    let manifest = AddonManifest::current(version, &artifact_digest(artifact));
    let signature = signing_key.sign(manifest.digest().as_bytes());
    let signed = SignedAddonManifest {
        manifest,
        key_id: config.key_id.clone(),
        signature: BASE64.encode(signature.to_bytes()),
    };
    verify_signed_manifest(&signed, &[trusted])?.verify_artifact(artifact)?;
    Ok(signed)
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

    pub fn signed_manifest_path(&self) -> PathBuf {
        self.addon_root().join(SIGNED_MANIFEST)
    }

    pub fn record(&self) -> std::result::Result<Option<AddonInstallRecord>, AddonError> {
        // Read directly and treat "not found" as not installed, instead of
        // checking existence first: the record can change between the two.
        let record: AddonInstallRecord = match read_json_optional(&self.record_path()) {
            Ok(None) => return Ok(None),
            Ok(Some(record)) => record,
            Err(_) => return Err(AddonError::Corrupt),
        };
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

    /// Verify the installed release before serving it: the signed manifest
    /// beside the install record must carry a valid signature from a trusted
    /// release key, name exactly the bytes of `executable` (the running
    /// binary), and be the manifest the install record was approved for. The
    /// installing host checks the same before it launches Cortana; this keeps
    /// a swapped binary, manifest or record from being served if anything
    /// else starts `serve --addon-root`.
    pub fn verify_installed_release(
        &self,
        trusted_keys: &[TrustedAddonKey],
        executable: &Path,
    ) -> std::result::Result<VerifiedAddonManifest, AddonError> {
        let record = self.record()?.ok_or(AddonError::NotInstalled)?;
        let signed: SignedAddonManifest = read_json_optional(&self.signed_manifest_path())
            .map_err(|_| AddonError::Corrupt)?
            .ok_or(AddonError::ManifestInvalid)?;
        let verified = verify_signed_manifest(&signed, trusted_keys)?;
        if record.manifest_digest != verified.digest() || record.version != signed.manifest.version
        {
            return Err(AddonError::IntegrityFailure);
        }
        let digest = artifact_file_digest(executable).map_err(|_| AddonError::IntegrityFailure)?;
        if digest != verified.manifest().artifact_digest {
            return Err(AddonError::IntegrityFailure);
        }
        Ok(verified)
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
    // Create the directory owner-only from the start (no window where it is
    // group- or world-readable), then also tighten one that already existed.
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .with_context(|| format!("creating {}", path.display()))?;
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

/// Read a JSON state file, or `None` when it does not exist. The size cap is
/// enforced while reading, so an oversized file is never loaded whole, and
/// the file is opened once, so there is no check-then-read window.
pub(crate) fn read_json_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    use std::io::Read as _;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", path.display()));
        }
    };
    let mut bytes = Vec::new();
    file.take(MAX_STATE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    if bytes.len() as u64 > MAX_STATE_FILE_BYTES {
        bail!("state file exceeds 16 MiB");
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

#[cfg(test)]
mod tests {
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

    /// A release key made for this test only, as PKCS#8 PEM and as a key.
    fn throwaway_release_key() -> (String, SigningKey) {
        let mut seed = [0_u8; 32];
        getrandom::fill(&mut seed).unwrap();
        let mut der = ED25519_PKCS8_PREFIX.to_vec();
        der.extend_from_slice(&seed);
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            BASE64.encode(der)
        );
        (pem, SigningKey::from_bytes(&seed))
    }

    fn key_config(key: &SigningKey) -> AddonSigningKeyConfig {
        AddonSigningKeyConfig {
            key_id: "cortana-addon-2026".into(),
            public_key: BASE64.encode(key.verifying_key().to_bytes()),
        }
    }

    #[test]
    fn manifest_digest_is_sha256_of_the_field_ordered_json() {
        // Adea's host verifier pins the same vector.
        assert_eq!(
            manifest().digest(),
            "6d358d00cb51d046e1918783a7af249071db1be8051b62c0622ee1c0be8f71c5"
        );
        assert_eq!(
            artifact_digest(b"cortana"),
            "0e3ef6d103af163dcdffe26b76485f38af7f1d697ce05034c107de73eff16afb"
        );
    }

    #[test]
    fn release_signing_round_trips_through_the_host_verifier() {
        let (pem, key) = throwaway_release_key();
        let parsed = signing_key_from_pkcs8_pem(&pem).unwrap();
        assert_eq!(parsed.to_bytes(), key.to_bytes());
        let config = key_config(&key);
        let artifact = b"cortana add-on artifact".as_slice();
        let signed = sign_artifact_manifest(artifact, "1.2.3", &config, &parsed).unwrap();
        assert_eq!(signed.key_id, "cortana-addon-2026");
        assert_eq!(signed.manifest.artifact_digest, artifact_digest(artifact));

        let published: SignedAddonManifest =
            serde_json::from_slice(&serde_json::to_vec_pretty(&signed).unwrap()).unwrap();
        let verified =
            verify_signed_manifest(&published, &[config.trusted_key().unwrap()]).unwrap();
        assert_eq!(verified.verify_artifact(artifact), Ok(()));

        let mut tampered = artifact.to_vec();
        tampered[0] ^= 1;
        assert_eq!(
            verified.verify_artifact(&tampered),
            Err(AddonError::IntegrityFailure)
        );
    }

    #[test]
    fn release_signing_refuses_a_wrong_key_and_an_unset_public_key() {
        let (_, key) = throwaway_release_key();
        let (_, other) = throwaway_release_key();
        assert_eq!(
            sign_artifact_manifest(b"artifact", "1.2.3", &key_config(&key), &other),
            Err(AddonError::SignatureInvalid)
        );

        let foreign =
            sign_artifact_manifest(b"artifact", "1.2.3", &key_config(&other), &other).unwrap();
        assert_eq!(
            verify_signed_manifest(&foreign, &[key_config(&key).trusted_key().unwrap()]),
            Err(AddonError::SignatureInvalid)
        );

        for public_key in ["", "AAAA", "not base64!"] {
            let config = AddonSigningKeyConfig {
                key_id: "cortana-addon-2026".into(),
                public_key: public_key.into(),
            };
            assert_eq!(config.trusted_key(), Err(AddonError::UntrustedKey));
            assert_eq!(
                sign_artifact_manifest(b"artifact", "1.2.3", &config, &key),
                Err(AddonError::UntrustedKey)
            );
        }

        assert!(signing_key_from_pkcs8_pem("").is_err());
        let (pem, _) = throwaway_release_key();
        let truncated = pem.replacen("MC4CAQAwBQYDK2VwBCIEI", "MC4CAQAwBQYDK2VwBCIE", 1);
        assert!(signing_key_from_pkcs8_pem(&truncated).is_err());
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

    #[test]
    fn installed_release_is_verified_against_its_record_and_binary() {
        let root = tempfile::tempdir().unwrap();
        let host = AddonHost::new(root.path());
        let binary = root.path().join("cortana");
        fs::write(&binary, b"release binary bytes").unwrap();
        let release = signed(AddonManifest::current(
            "1.2.3",
            &artifact_file_digest(&binary).unwrap(),
        ));
        assert_eq!(
            host.verify_installed_release(&trusted(), &binary),
            Err(AddonError::NotInstalled)
        );
        let verified = verify_signed_manifest(&release, &trusted()).unwrap();
        host.install(&verified, &verified.manifest().requested_permissions)
            .unwrap();
        assert_eq!(
            host.verify_installed_release(&trusted(), &binary),
            Err(AddonError::ManifestInvalid),
            "no signed manifest beside the record"
        );
        write_json_atomic(&host.signed_manifest_path(), &release).unwrap();
        assert_eq!(
            host.verify_installed_release(&trusted(), &binary)
                .unwrap()
                .digest(),
            verified.digest()
        );
        assert_eq!(
            host.verify_installed_release(&[], &binary),
            Err(AddonError::UntrustedKey)
        );

        // A different binary than the one the manifest names.
        let swapped = root.path().join("swapped");
        fs::write(&swapped, b"other bytes").unwrap();
        assert_eq!(
            host.verify_installed_release(&trusted(), &swapped),
            Err(AddonError::IntegrityFailure)
        );

        // A validly signed manifest that is not the one the owner approved.
        let other = signed(AddonManifest::current(
            "1.2.4",
            &artifact_file_digest(&binary).unwrap(),
        ));
        write_json_atomic(&host.signed_manifest_path(), &other).unwrap();
        assert_eq!(
            host.verify_installed_release(&trusted(), &binary),
            Err(AddonError::IntegrityFailure)
        );

        // A tampered manifest fails on its signature.
        let mut tampered = release;
        tampered.manifest.requested_permissions.pop();
        write_json_atomic(&host.signed_manifest_path(), &tampered).unwrap();
        assert_eq!(
            host.verify_installed_release(&trusted(), &binary),
            Err(AddonError::SignatureInvalid)
        );
    }

    #[test]
    fn release_trusted_keys_come_from_the_published_config() {
        let keys = release_trusted_keys();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key_id, "cortana-addon-2026");
    }

    #[test]
    fn small_order_keys_never_verify() {
        // The identity point as a "public key" with the signature (R=identity,
        // s=0) satisfies the lax Ed25519 equation for every message.
        // `verify_strict` rejects such weak keys.
        let mut identity = [0_u8; 32];
        identity[0] = 1;
        let weak = vec![TrustedAddonKey {
            key_id: "release-2026b".into(),
            public_key: identity,
        }];
        let mut forged = signed(manifest());
        let mut signature = [0_u8; 64];
        signature[0] = 1;
        forged.signature = BASE64.encode(signature);
        assert_eq!(
            verify_signed_manifest(&forged, &weak),
            Err(AddonError::SignatureInvalid)
        );
    }

    #[test]
    fn state_reads_are_bounded_and_missing_files_are_none() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing.json");
        assert!(
            read_json_optional::<serde_json::Value>(&missing)
                .unwrap()
                .is_none()
        );
        let large = root.path().join("large.json");
        let file = fs::File::create(&large).unwrap();
        file.set_len(MAX_STATE_FILE_BYTES + 1).unwrap();
        assert!(read_json_optional::<serde_json::Value>(&large).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn owner_only_directories_are_created_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("a/b");
        create_owner_only_dir(&nested).unwrap();
        let mode = fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}
