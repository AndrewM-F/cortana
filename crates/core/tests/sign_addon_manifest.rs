//! The release signing binary end to end, with a key made for each test only.

use std::{fs, path::Path, process::Command};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use cortana_core::addon::{
    AddonError, AddonSigningKeyConfig, SignedAddonManifest, artifact_digest, verify_signed_manifest,
};
use ed25519_dalek::SigningKey;

const PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

fn throwaway_key() -> (String, SigningKey) {
    let mut seed = [0_u8; 32];
    getrandom::fill(&mut seed).unwrap();
    let mut der = PKCS8_PREFIX.to_vec();
    der.extend_from_slice(&seed);
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        BASE64.encode(der)
    );
    (pem, SigningKey::from_bytes(&seed))
}

fn write_config(directory: &Path, public_key: &str) -> AddonSigningKeyConfig {
    let config = AddonSigningKeyConfig {
        key_id: "cortana-addon-2026".into(),
        public_key: public_key.into(),
    };
    fs::write(
        directory.join("signing-key.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    config
}

fn sign(directory: &Path, pem: Option<&str>) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sign-addon-manifest"));
    command
        .arg(directory.join("signing-key.json"))
        .arg(directory.join("artifact"))
        .arg("1.2.3")
        .arg(directory.join("artifact.addon.json"))
        .env_remove("CORTANA_ADDON_SIGNING_KEY");
    if let Some(pem) = pem {
        command.env("CORTANA_ADDON_SIGNING_KEY", pem);
    }
    command.output().unwrap()
}

#[test]
fn signs_a_manifest_the_host_verifies_against_the_artifact() {
    let directory = tempfile::tempdir().unwrap();
    let (pem, key) = throwaway_key();
    let config = write_config(
        directory.path(),
        &BASE64.encode(key.verifying_key().to_bytes()),
    );
    fs::write(directory.path().join("artifact"), b"cortana runtime").unwrap();

    let output = sign(directory.path(), Some(&pem));
    assert!(output.status.success(), "{output:?}");
    let digest = artifact_digest(b"cortana runtime");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with(&digest));
    let stdout_and_stderr = [output.stdout, output.stderr].concat();
    let body = pem.lines().nth(1).unwrap();
    assert!(!String::from_utf8_lossy(&stdout_and_stderr).contains(body));

    let signed: SignedAddonManifest =
        serde_json::from_slice(&fs::read(directory.path().join("artifact.addon.json")).unwrap())
            .unwrap();
    assert_eq!(signed.manifest.version, "1.2.3");
    assert_eq!(signed.manifest.artifact_digest, digest);
    let verified = verify_signed_manifest(&signed, &[config.trusted_key().unwrap()]).unwrap();
    assert_eq!(verified.verify_artifact(b"cortana runtime"), Ok(()));
    assert_eq!(
        verified.verify_artifact(b"cortana runtimf"),
        Err(AddonError::IntegrityFailure)
    );

    // The manifest is never overwritten.
    assert!(!sign(directory.path(), Some(&pem)).status.success());
}

#[test]
fn refuses_a_wrong_key_an_unset_public_key_or_no_key_and_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("artifact"), b"cortana runtime").unwrap();
    let (pem, _) = throwaway_key();
    let (_, other) = throwaway_key();
    let manifest = directory.path().join("artifact.addon.json");

    write_config(
        directory.path(),
        &BASE64.encode(other.verifying_key().to_bytes()),
    );
    let wrong = sign(directory.path(), Some(&pem));
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("signature_invalid"));
    assert!(!manifest.exists());

    write_config(directory.path(), "");
    let unset = sign(directory.path(), Some(&pem));
    assert!(!unset.status.success());
    assert!(String::from_utf8_lossy(&unset.stderr).contains("untrusted_key"));
    assert!(!manifest.exists());

    let missing = sign(directory.path(), None);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("CORTANA_ADDON_SIGNING_KEY"));
    assert!(!manifest.exists());
}
