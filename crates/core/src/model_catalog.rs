use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::{
    addon::{AddonSigningKeyConfig, TrustedAddonKey},
    contracts::stable_json_digest,
};

mod release;
pub use release::fetch_release_model_catalog;

pub const MODEL_CATALOG_CONTRACT_VERSION: &str = "cortana.model-catalog.v1";
const MODEL_CATALOG_SIGNATURE_DOMAIN: &str = "cortana.model-catalog.signature.v1";
const MAX_MODELS: usize = 256;
const MAX_CATALOG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_QUANTIZATIONS_PER_MODEL: usize = 32;
const MAX_FILES_PER_QUANTIZATION: usize = 512;
const MAX_MODEL_ID_CHARS: usize = 128;
const MAX_FILE_PATH_CHARS: usize = 512;
const MAX_FILE_PATH_DEPTH: usize = 16;
const MAX_FILE_SEGMENT_CHARS: usize = 128;
const MAX_SOURCE_URL_CHARS: usize = 4096;
const MAX_TOTAL_MODEL_BYTES: u64 = 4 * 1024 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelCatalog {
    pub contract_version: String,
    pub models: Vec<CatalogModel>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogModel {
    /// Safe catalog identifier. Slashes separate model namespace segments.
    pub id: String,
    /// Immutable upstream revision for this model (40- or 64-character lowercase commit hash).
    pub source_revision: String,
    pub task: ModelTask,
    /// Curator preference within this task; lower ranks are preferred and are not benchmark scores.
    pub quality_rank: u16,
    /// Required for embeddings and forbidden for rerankers.
    pub dimensions: Option<usize>,
    pub max_tokens: usize,
    pub license: ModelLicense,
    pub supported_runtimes: Vec<String>,
    pub supported_backends: Vec<ModelBackend>,
    pub quantizations: Vec<ModelQuantization>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ModelTask {
    Embed,
    Rerank,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelLicense {
    pub id: String,
    pub url: String,
    pub requires_acceptance: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ModelBackend {
    Cpu,
    Metal,
    Cuda,
    Rocm,
    Vulkan,
    Openvino,
    Mlx,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelQuantization {
    pub name: String,
    /// Total bytes across this variant's files.
    pub size_bytes: u64,
    pub platforms: Vec<ModelPlatform>,
    pub runtimes: Vec<String>,
    pub backends: Vec<ModelBackend>,
    pub files: Vec<ModelFile>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ModelOperatingSystem {
    Macos,
    Linux,
    Windows,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ModelArchitecture {
    X86_64,
    Aarch64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelPlatform {
    pub os: ModelOperatingSystem,
    pub architecture: ModelArchitecture,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelFile {
    /// A validated relative POSIX path preserving the publisher layout.
    pub name: String,
    pub url: String,
    pub size_bytes: u64,
    /// SHA-256 in lowercase hexadecimal, without a prefix.
    pub sha256: String,
}

impl ModelCatalog {
    pub fn digest(&self) -> String {
        stable_json_digest(self)
    }

    fn signing_message(&self) -> String {
        format!("{MODEL_CATALOG_SIGNATURE_DOMAIN}\0{}", self.digest())
    }

    pub fn validate(&self) -> Result<(), ModelCatalogError> {
        if self.contract_version != MODEL_CATALOG_CONTRACT_VERSION
            || self.models.is_empty()
            || self.models.len() > MAX_MODELS
        {
            return Err(ModelCatalogError::CatalogInvalid);
        }

        let mut model_ids = std::collections::HashSet::new();
        for model in &self.models {
            if !is_model_id(&model.id)
                || !model_ids.insert(&model.id)
                || !is_commit_revision(&model.source_revision)
                || model.quality_rank == 0
                || model.max_tokens == 0
                || model.max_tokens > 1_000_000
                || !is_license_id(&model.license.id)
                || !is_https_url(&model.license.url)
                || !is_unique_nonempty(&model.supported_runtimes, |runtime| is_runtime_id(runtime))
                || model.supported_backends.is_empty()
                || !is_unique(&model.supported_backends)
                || model.quantizations.is_empty()
                || model.quantizations.len() > MAX_QUANTIZATIONS_PER_MODEL
                || match model.task {
                    ModelTask::Embed => !model
                        .dimensions
                        .is_some_and(|value| (1..=65_536).contains(&value)),
                    ModelTask::Rerank => model.dimensions.is_some(),
                }
            {
                return Err(ModelCatalogError::CatalogInvalid);
            }

            let mut quantizations = std::collections::HashSet::new();
            for quantization in &model.quantizations {
                if !is_quantization_id(&quantization.name)
                    || !quantizations.insert(&quantization.name)
                    || quantization.size_bytes == 0
                    || quantization.size_bytes > MAX_TOTAL_MODEL_BYTES
                    || quantization.platforms.is_empty()
                    || !is_unique(&quantization.platforms)
                    || !is_unique_nonempty(&quantization.runtimes, |runtime| is_runtime_id(runtime))
                    || !quantization
                        .runtimes
                        .iter()
                        .all(|runtime| model.supported_runtimes.contains(runtime))
                    || quantization.backends.is_empty()
                    || !is_unique(&quantization.backends)
                    || !quantization
                        .backends
                        .iter()
                        .all(|backend| model.supported_backends.contains(backend))
                    || quantization.files.is_empty()
                    || quantization.files.len() > MAX_FILES_PER_QUANTIZATION
                {
                    return Err(ModelCatalogError::CatalogInvalid);
                }
                let mut files = std::collections::BTreeSet::new();
                let mut total_file_bytes = 0_u64;
                for file in &quantization.files {
                    let folded_path = file.name.to_ascii_lowercase();
                    if !is_file_path(&file.name)
                        || !files.insert(folded_path)
                        || !is_https_url(&file.url)
                        || file.size_bytes == 0
                        || !is_sha256(&file.sha256)
                    {
                        return Err(ModelCatalogError::CatalogInvalid);
                    }
                    total_file_bytes = total_file_bytes
                        .checked_add(file.size_bytes)
                        .ok_or(ModelCatalogError::CatalogInvalid)?;
                }
                for path in &files {
                    let mut ancestors = path.split('/').peekable();
                    let mut prefix = String::new();
                    while let Some(segment) = ancestors.next() {
                        if ancestors.peek().is_none() {
                            break;
                        }
                        if !prefix.is_empty() {
                            prefix.push('/');
                        }
                        prefix.push_str(segment);
                        if files.contains(&prefix) {
                            return Err(ModelCatalogError::CatalogInvalid);
                        }
                    }
                }
                if total_file_bytes != quantization.size_bytes {
                    return Err(ModelCatalogError::CatalogInvalid);
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedModelCatalog {
    pub catalog: ModelCatalog,
    pub key_id: String,
    /// Base64 Ed25519 signature over the domain-separated catalog digest.
    pub signature: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedModelCatalog {
    signed: SignedModelCatalog,
    digest: String,
}

impl VerifiedModelCatalog {
    pub fn catalog(&self) -> &ModelCatalog {
        &self.signed.catalog
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub(crate) fn signed(&self) -> &SignedModelCatalog {
        &self.signed
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCatalogError {
    CatalogInvalid,
    UntrustedKey,
    SignatureInvalid,
}

impl std::fmt::Display for ModelCatalogError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::CatalogInvalid => "catalog_invalid",
            Self::UntrustedKey => "untrusted_key",
            Self::SignatureInvalid => "signature_invalid",
        })
    }
}

impl std::error::Error for ModelCatalogError {}

pub fn load_signed_model_catalog(
    path: &std::path::Path,
    trusted_keys: &[TrustedAddonKey],
) -> Result<VerifiedModelCatalog, ModelCatalogError> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| ModelCatalogError::CatalogInvalid)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(ModelCatalogError::CatalogInvalid);
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options
        .open(path)
        .map_err(|_| ModelCatalogError::CatalogInvalid)?;
    read_signed_model_catalog(file, trusted_keys)
}

pub(crate) fn read_signed_model_catalog(
    file: std::fs::File,
    trusted_keys: &[TrustedAddonKey],
) -> Result<VerifiedModelCatalog, ModelCatalogError> {
    read_signed_model_catalog_checked(file, trusted_keys, &mut || true)
}

pub(crate) fn read_signed_model_catalog_checked(
    file: std::fs::File,
    trusted_keys: &[TrustedAddonKey],
    allowed: &mut impl FnMut() -> bool,
) -> Result<VerifiedModelCatalog, ModelCatalogError> {
    use std::io::Read;
    if !allowed() {
        return Err(ModelCatalogError::CatalogInvalid);
    }
    let metadata = file
        .metadata()
        .map_err(|_| ModelCatalogError::CatalogInvalid)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() > MAX_CATALOG_BYTES
    {
        return Err(ModelCatalogError::CatalogInvalid);
    }
    let mut bytes = Vec::new();
    let mut reader = file.take(MAX_CATALOG_BYTES + 1);
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        if !allowed() {
            return Err(ModelCatalogError::CatalogInvalid);
        }
        let read = match reader.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ModelCatalogError::CatalogInvalid),
        };
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    if bytes.len() as u64 > MAX_CATALOG_BYTES || !allowed() {
        return Err(ModelCatalogError::CatalogInvalid);
    }
    let signed: SignedModelCatalog =
        serde_json::from_slice(&bytes).map_err(|_| ModelCatalogError::CatalogInvalid)?;
    if !allowed() {
        return Err(ModelCatalogError::CatalogInvalid);
    }
    let verified = verify_signed_model_catalog(&signed, trusted_keys)?;
    if !allowed() {
        return Err(ModelCatalogError::CatalogInvalid);
    }
    Ok(verified)
}

pub fn verify_signed_model_catalog(
    signed: &SignedModelCatalog,
    trusted_keys: &[TrustedAddonKey],
) -> Result<VerifiedModelCatalog, ModelCatalogError> {
    signed.catalog.validate()?;
    if !is_key_id(&signed.key_id) {
        return Err(ModelCatalogError::UntrustedKey);
    }
    let key = trusted_keys
        .iter()
        .find(|key| key.key_id == signed.key_id)
        .ok_or(ModelCatalogError::UntrustedKey)?;
    let verifying =
        VerifyingKey::from_bytes(&key.public_key).map_err(|_| ModelCatalogError::UntrustedKey)?;
    let signature = BASE64
        .decode(signed.signature.as_bytes())
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or(ModelCatalogError::SignatureInvalid)?;
    verifying
        .verify_strict(signed.catalog.signing_message().as_bytes(), &signature)
        .map_err(|_| ModelCatalogError::SignatureInvalid)?;
    Ok(VerifiedModelCatalog {
        signed: signed.clone(),
        digest: signed.catalog.digest(),
    })
}

/// Sign and immediately verify a catalog with the configured add-on release key.
pub fn sign_model_catalog(
    catalog: ModelCatalog,
    config: &AddonSigningKeyConfig,
    signing_key: &SigningKey,
) -> Result<SignedModelCatalog, ModelCatalogError> {
    catalog.validate()?;
    let trusted = config
        .trusted_key()
        .map_err(|_| ModelCatalogError::UntrustedKey)?;
    if !is_key_id(&config.key_id) {
        return Err(ModelCatalogError::UntrustedKey);
    }
    let signed = SignedModelCatalog {
        signature: BASE64.encode(
            signing_key
                .sign(catalog.signing_message().as_bytes())
                .to_bytes(),
        ),
        catalog,
        key_id: config.key_id.clone(),
    };
    verify_signed_model_catalog(&signed, &[trusted])?;
    Ok(signed)
}

fn is_commit_revision(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_key_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn is_model_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_MODEL_ID_CHARS
        && value.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
}

fn is_license_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-+_".contains(&byte))
}

fn is_runtime_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-_".contains(&byte)
        })
}

fn is_quantization_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
}

fn is_file_path(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_FILE_PATH_CHARS {
        return false;
    }
    let segments = value.split('/').collect::<Vec<_>>();
    !segments.is_empty()
        && segments.len() <= MAX_FILE_PATH_DEPTH
        && segments.iter().all(|segment| {
            !segment.is_empty()
                && segment.len() <= MAX_FILE_SEGMENT_CHARS
                && *segment != "."
                && *segment != ".."
                && !segment.ends_with('.')
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                && !is_windows_reserved_basename(segment)
        })
}

fn is_windows_reserved_basename(segment: &str) -> bool {
    let basename = segment.split('.').next().unwrap_or_default();
    matches!(
        basename.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        basename.len() == 4
            && basename[..3].eq_ignore_ascii_case(prefix)
            && matches!(basename.as_bytes()[3], b'1'..=b'9')
    })
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_https_url(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_SOURCE_URL_CHARS {
        return false;
    }
    reqwest::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

fn is_unique<T: Eq + std::hash::Hash>(values: &[T]) -> bool {
    let set = values.iter().collect::<std::collections::HashSet<_>>();
    set.len() == values.len()
}

fn is_unique_nonempty<T: Eq + std::hash::Hash>(values: &[T], valid: impl Fn(&T) -> bool) -> bool {
    !values.is_empty() && values.iter().all(valid) && is_unique(values)
}

#[cfg(test)]
mod tests {
    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::Value;

    use crate::addon::{AddonSigningKeyConfig, TrustedAddonKey};

    use super::{
        MAX_CATALOG_BYTES, ModelCatalog, ModelCatalogError, SignedModelCatalog,
        load_signed_model_catalog, verify_signed_model_catalog,
    };

    const FIXTURE: &str = include_str!("../../../tests/fixtures/model-catalog-v1.synthetic.json");
    const PRODUCTION_SEED: &str = include_str!("../../../packaging/models/catalog-v1.json");

    fn signing_key() -> SigningKey {
        let mut seed = [0_u8; 32];
        getrandom::fill(&mut seed).expect("generate an ephemeral fixture signing key");
        SigningKey::from_bytes(&seed)
    }

    fn trusted(key: &SigningKey) -> Vec<TrustedAddonKey> {
        vec![TrustedAddonKey {
            key_id: "synthetic-model-catalog-key".into(),
            public_key: key.verifying_key().to_bytes(),
        }]
    }

    fn catalog() -> ModelCatalog {
        serde_json::from_str(FIXTURE).expect("valid synthetic catalog fixture")
    }

    fn sign(catalog: ModelCatalog, key: &SigningKey) -> SignedModelCatalog {
        let signature = key.sign(catalog.signing_message().as_bytes());
        SignedModelCatalog {
            catalog,
            key_id: "synthetic-model-catalog-key".into(),
            signature: BASE64.encode(signature.to_bytes()),
        }
    }

    #[test]
    fn synthetic_catalog_fixture_validates_and_preserves_full_metadata() {
        let catalog = catalog();
        catalog
            .validate()
            .expect("fixture passes schema validation");
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].quality_rank, 1);
        assert_eq!(
            catalog.models[0].quantizations[0].files[0].size_bytes,
            1_048_576
        );
        assert!(catalog.models[0].license.requires_acceptance);
    }

    #[test]
    fn production_seed_validates_and_has_expected_models_and_license_gates() {
        let catalog: ModelCatalog =
            serde_json::from_str(PRODUCTION_SEED).expect("production seed parses");
        catalog.validate().expect("production seed validates");

        let model_ids = catalog
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            model_ids,
            [
                "Qwen/Qwen3-Embedding-0.6B-GGUF",
                "google/embeddinggemma-2",
                "cross-encoder/ettin-reranker-32m-v1",
            ]
            .into_iter()
            .collect()
        );
        assert!(
            catalog
                .models
                .iter()
                .all(|model| !model.license.requires_acceptance)
        );

        // A licence label and its link have to describe the same instrument.
        // google/embeddinggemma-2 shipped with an Apache-2.0 label pointing at
        // Google's Gemma licence page, because Google's own model card links the
        // words "Apache 2.0" to that page.
        for model in &catalog.models {
            if model.license.id == "Apache-2.0" {
                assert_eq!(
                    model.license.url, "https://www.apache.org/licenses/LICENSE-2.0",
                    "{} declares Apache-2.0 but links {}",
                    model.id, model.license.url
                );
            }
        }

        let qwen = catalog
            .models
            .iter()
            .find(|model| model.id.starts_with("Qwen/"))
            .unwrap();
        assert_eq!(qwen.task, super::ModelTask::Embed);
        assert_eq!(qwen.dimensions, Some(1024));
        assert_eq!(qwen.quantizations[0].name, "q8_0");

        let gemma = catalog
            .models
            .iter()
            .find(|model| model.id == "google/embeddinggemma-2")
            .unwrap();
        assert_eq!(gemma.task, super::ModelTask::Embed);
        assert_eq!(gemma.dimensions, Some(768));

        let ettin = catalog
            .models
            .iter()
            .find(|model| model.id == "cross-encoder/ettin-reranker-32m-v1")
            .unwrap();
        assert_eq!(ettin.task, super::ModelTask::Rerank);
        assert_eq!(ettin.dimensions, None);
        let paths = ettin.quantizations[0]
            .files
            .iter()
            .map(|file| file.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert!(paths.contains("1_Pooling/config.json"));
        assert!(paths.contains("2_Dense/model.safetensors"));

        let windows = super::ModelPlatform {
            os: super::ModelOperatingSystem::Windows,
            architecture: super::ModelArchitecture::X86_64,
        };
        for variant in [&qwen.quantizations[0], &ettin.quantizations[0]] {
            assert_eq!(variant.backends, [super::ModelBackend::Cpu]);
            assert!(
                variant.platforms.contains(&windows),
                "{} lacks the Windows x64 CPU platform",
                variant.name
            );
        }
        assert!(
            !qwen.quantizations[1].platforms.contains(&windows),
            "the Metal variant must stay macOS-only"
        );
    }

    #[test]
    fn signature_verification_returns_only_a_verified_catalog_and_rejects_tampering() {
        let key = signing_key();
        let signed = sign(catalog(), &key);
        let verified = verify_signed_model_catalog(&signed, &trusted(&key))
            .expect("correctly signed catalog verifies");
        assert_eq!(verified.catalog().models[0].id, "Synthetic/Embed-Small");

        let mut tampered = signed;
        tampered.catalog.models[0].max_tokens += 1;
        assert_eq!(
            verify_signed_model_catalog(&tampered, &trusted(&key)),
            Err(ModelCatalogError::SignatureInvalid)
        );
    }

    #[test]
    fn unknown_keys_and_signatures_without_the_catalog_domain_are_rejected() {
        let key = signing_key();
        let mut signed = sign(catalog(), &key);
        signed.key_id = "untrusted-key".into();
        assert_eq!(
            verify_signed_model_catalog(&signed, &trusted(&key)),
            Err(ModelCatalogError::UntrustedKey)
        );

        let catalog = catalog();
        let legacy_signature = key.sign(catalog.digest().as_bytes());
        let wrong_domain = SignedModelCatalog {
            catalog,
            key_id: "synthetic-model-catalog-key".into(),
            signature: BASE64.encode(legacy_signature.to_bytes()),
        };
        assert_eq!(
            verify_signed_model_catalog(&wrong_domain, &trusted(&key)),
            Err(ModelCatalogError::SignatureInvalid)
        );
    }

    #[test]
    fn malformed_catalog_shapes_urls_and_duplicate_records_are_rejected() {
        let mut value: Value = serde_json::from_str(FIXTURE).unwrap();
        value["unexpected"] = Value::Bool(true);
        assert!(serde_json::from_value::<ModelCatalog>(value).is_err());

        let mut value: Value = serde_json::from_str(FIXTURE).unwrap();
        value["models"][0]["quantizations"][0]["files"][0]["url"] =
            Value::String("http://models.example.invalid/weights".into());
        let invalid_url: ModelCatalog = serde_json::from_value(value).unwrap();
        assert_eq!(
            invalid_url.validate(),
            Err(ModelCatalogError::CatalogInvalid)
        );

        let mut duplicate = catalog();
        duplicate.models.push(duplicate.models[0].clone());
        assert_eq!(duplicate.validate(), Err(ModelCatalogError::CatalogInvalid));
    }

    #[test]
    fn immutable_revisions_and_path_safe_artifact_names_are_required() {
        let mut invalid_revision = catalog();
        invalid_revision.models[0].source_revision = "main".into();
        assert_eq!(
            invalid_revision.validate(),
            Err(ModelCatalogError::CatalogInvalid)
        );

        let mut path_escape = catalog();
        path_escape.models[0].quantizations[0].files[0].name = "../weights.gguf".into();
        assert_eq!(
            path_escape.validate(),
            Err(ModelCatalogError::CatalogInvalid)
        );

        let mut nested_module = catalog();
        nested_module.models[0].quantizations[0].files[0].name =
            "onnx/model_qint8_arm64.onnx".into();
        nested_module.models[0].quantizations[0].files[0].url =
            "https://models.example.invalid/onnx/model_qint8_arm64.onnx".into();
        nested_module.models[0].quantizations[0].files[0].size_bytes = 1_048_576;
        nested_module.models[0].quantizations[0].size_bytes = 1_048_576;
        nested_module
            .validate()
            .expect("safe nested artifact path preserves publisher layout");

        for unsafe_path in [
            "/absolute/model.onnx",
            "../escape.onnx",
            "onnx/../escape.onnx",
            "onnx\\model.onnx",
            "onnx/CON.onnx",
            "onnx/COM1.xml",
            "onnx/trailing.",
            "onnx/segment:stream",
        ] {
            let mut invalid = catalog();
            invalid.models[0].quantizations[0].files[0].name = unsafe_path.into();
            assert_eq!(
                invalid.validate(),
                Err(ModelCatalogError::CatalogInvalid),
                "path should be rejected: {unsafe_path}"
            );
        }
    }

    #[test]
    fn artifact_paths_reject_casefold_duplicates_and_file_directory_collisions() {
        let mut duplicate = catalog();
        let mut file = duplicate.models[0].quantizations[0].files[0].clone();
        file.name = "Weights.gguf".into();
        duplicate.models[0].quantizations[0].files[0].name = "weights.gguf".into();
        duplicate.models[0].quantizations[0].files.push(file);
        duplicate.models[0].quantizations[0].size_bytes *= 2;
        assert_eq!(duplicate.validate(), Err(ModelCatalogError::CatalogInvalid));

        let mut prefix = catalog();
        let file = prefix.models[0].quantizations[0].files[0].clone();
        prefix.models[0].quantizations[0].files[0].name = "onnx".into();
        prefix.models[0].quantizations[0].files[0].size_bytes = 100;
        let mut nested = file;
        nested.name = "onnx/model.onnx".into();
        nested.size_bytes = 1_048_476;
        prefix.models[0].quantizations[0].files.push(nested);
        assert_eq!(prefix.validate(), Err(ModelCatalogError::CatalogInvalid));
    }

    #[test]
    fn platform_and_backend_schema_covers_every_named_target() {
        let backends = ["cpu", "metal", "cuda", "rocm", "vulkan", "openvino", "mlx"];
        for backend in backends {
            serde_json::from_value::<super::ModelBackend>(Value::String(backend.into()))
                .expect("backend is represented in the catalog schema");
        }
        let windows: super::ModelPlatform = serde_json::from_value(serde_json::json!({
            "os": "windows",
            "architecture": "x86_64"
        }))
        .expect("Windows platform is represented in the catalog schema");
        assert_eq!(windows.os, super::ModelOperatingSystem::Windows);
    }

    #[test]
    fn dimensions_hashes_license_urls_and_nested_duplicates_are_checked() {
        let mut invalid_dimensions = catalog();
        invalid_dimensions.models[0].dimensions = Some(0);
        assert_eq!(
            invalid_dimensions.validate(),
            Err(ModelCatalogError::CatalogInvalid)
        );

        let mut invalid_quality_rank = catalog();
        invalid_quality_rank.models[0].quality_rank = 0;
        assert_eq!(
            invalid_quality_rank.validate(),
            Err(ModelCatalogError::CatalogInvalid)
        );

        let mut invalid_hash = catalog();
        invalid_hash.models[0].quantizations[0].files[0].sha256 = "ABC".into();
        assert_eq!(
            invalid_hash.validate(),
            Err(ModelCatalogError::CatalogInvalid)
        );

        let mut invalid_license_url = catalog();
        invalid_license_url.models[0].license.url =
            "https://user:password@models.example.invalid/license".into();
        assert_eq!(
            invalid_license_url.validate(),
            Err(ModelCatalogError::CatalogInvalid)
        );

        let mut duplicate_runtime = catalog();
        duplicate_runtime.models[0]
            .supported_runtimes
            .push("synthetic-runtime".into());
        assert_eq!(
            duplicate_runtime.validate(),
            Err(ModelCatalogError::CatalogInvalid)
        );
    }

    #[test]
    fn signing_config_reuses_addon_public_key_validation_without_trusting_catalog_keys() {
        let key = signing_key();
        let config = AddonSigningKeyConfig {
            key_id: "synthetic-model-catalog-key".into(),
            public_key: BASE64.encode(key.verifying_key().to_bytes()),
        };
        assert_eq!(config.trusted_key().unwrap(), trusted(&key)[0]);
        let signed = super::sign_model_catalog(catalog(), &config, &key)
            .expect("catalog signing matches the configured add-on key");
        assert!(verify_signed_model_catalog(&signed, &trusted(&key)).is_ok());

        let foreign_key = signing_key();
        assert_eq!(
            super::sign_model_catalog(catalog(), &config, &foreign_key),
            Err(ModelCatalogError::SignatureInvalid)
        );
    }
    #[test]
    fn catalog_file_load_requires_signature_and_bounds_input() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog.json");
        let key = signing_key();
        let signed = sign(catalog(), &key);
        std::fs::write(&path, serde_json::to_vec(&signed).unwrap()).unwrap();
        assert_eq!(
            load_signed_model_catalog(&path, &trusted(&key))
                .unwrap()
                .digest(),
            signed.catalog.digest()
        );
        std::fs::write(&path, serde_json::to_vec(&signed.catalog).unwrap()).unwrap();
        assert!(load_signed_model_catalog(&path, &trusted(&key)).is_err());
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_CATALOG_BYTES + 1)
            .unwrap();
        assert!(load_signed_model_catalog(&path, &trusted(&key)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn catalog_file_load_rejects_links_and_special_files() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog.json");
        let key = signing_key();
        let signed = sign(catalog(), &key);
        std::fs::write(&path, serde_json::to_vec(&signed).unwrap()).unwrap();
        let link = directory.path().join("linked.json");
        symlink(&path, &link).unwrap();
        assert!(load_signed_model_catalog(&link, &trusted(&key)).is_err());

        let fifo = directory.path().join("pipe.json");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // The fixture path is owned, NUL-terminated, and valid for this call.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        assert!(load_signed_model_catalog(&fifo, &trusted(&key)).is_err());
        assert!(load_signed_model_catalog(directory.path(), &trusted(&key)).is_err());
    }
    #[test]
    fn rust_signer_golden_preserves_catalog_signature_contract() {
        let signed: SignedModelCatalog = serde_json::from_str(include_str!(
            "../../../tests/fixtures/model-catalog-v1.rust-signed.synthetic.json"
        ))
        .unwrap();
        let config: AddonSigningKeyConfig = serde_json::from_str(include_str!(
            "../../../tests/fixtures/model-catalog-v1.rust-public-key.synthetic.json"
        ))
        .unwrap();
        let catalog =
            verify_signed_model_catalog(&signed, &[config.trusted_key().unwrap()]).unwrap();
        assert_eq!(
            catalog.digest(),
            "53dfd02ab126e9991b4a39a19ce0dbd1b8999888790278ffbae58b898a0d61aa"
        );
    }
}
