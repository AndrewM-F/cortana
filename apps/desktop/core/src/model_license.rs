use crate::{cli::CortanaCli, model_setup};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const LIMIT: usize = 64 * 1024;
const SAFE_INTEGER: u64 = (1 << 53) - 1;
const UNAVAILABLE: &str = "Model licence acceptance is unavailable. Check the catalog and retry.";
const STORAGE_CHANGED: &str = "The model storage location changed. Review setup choices again.";
static ACCEPT_REQUEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Acceptance {
    model_id: String,
    catalog_digest: String,
    accepted_at_unix_ms: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    integrity: String,
    status: SavedLicense,
}
#[derive(Deserialize)]
struct SavedLicense {
    model_id: String,
    catalog_digest: String,
    source_revision: String,
    license_id: String,
    requires_license_acceptance: bool,
    license_accepted_at_unix_ms: Option<u64>,
}

pub(crate) fn validate_selection(model: &str, digest: &str) -> Result<(), String> {
    if model.is_empty()
        || model.len() > 128
        || !model.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        return Err("Invalid model identifier.".into());
    }
    if !model_setup::valid_digest(digest) {
        return Err("Invalid model catalog digest.".into());
    }
    Ok(())
}
fn timestamp(value: u64) -> bool {
    value > 0 && value <= SAFE_INTEGER
}
fn failure(stderr: &[u8]) -> String {
    let lines = String::from_utf8_lossy(stderr);
    if lines
        .lines()
        .any(|line| line.trim() == "Error: model_catalog_approval_stale")
    {
        "The model catalog changed. Review the choices and licence again.".into()
    } else if lines
        .lines()
        .any(|line| line.trim() == "Error: model_download_store_busy")
    {
        "A model operation is already running. Try again when it finishes.".into()
    } else if lines
        .lines()
        .any(|line| line.trim() == "Error: model_download_store_in_use")
    {
        "Stop the local model runtime before downloading a model or accepting its licence.".into()
    } else {
        UNAVAILABLE.into()
    }
}
fn decode_status(bytes: &[u8], model: &str, digest: &str) -> Result<Value, String> {
    if bytes.len() > LIMIT {
        return Err(UNAVAILABLE.into());
    }
    let input: Status = serde_json::from_slice(bytes).map_err(|_| UNAVAILABLE)?;
    let saved = input.status;
    if input.integrity != "not_verified"
        || saved.model_id != model
        || saved.catalog_digest != digest
        || ![40, 64].into_iter().any(|length| {
            saved.source_revision.len() == length
                && saved
                    .source_revision
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        || saved.license_id.is_empty()
        || saved.license_id.len() > 128
        || !saved
            .license_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b))
        || saved
            .license_accepted_at_unix_ms
            .is_some_and(|value| !timestamp(value))
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(
        json!({"contract_version":"cortana.desktop-model-license.v1","integrity":"not_verified",
        "model_id":saved.model_id,"catalog_digest":saved.catalog_digest,"source_revision":saved.source_revision,
        "license_id":saved.license_id,"requires_license_acceptance":saved.requires_license_acceptance,
        "accepted_at_unix_ms":saved.license_accepted_at_unix_ms}),
    )
}
async fn status_at(
    cli: &CortanaCli,
    data: &Path,
    model: &str,
    digest: &str,
) -> Result<Value, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut output = cli
        .run(
            [
                "models".as_ref(),
                "--cached-catalog".as_ref(),
                digest.as_ref(),
                "--model-data-dir".as_ref(),
                data.as_os_str(),
                "--expected-catalog-digest".as_ref(),
                digest.as_ref(),
                "status".as_ref(),
                "--data-dir".as_ref(),
                data.as_os_str(),
                "--".as_ref(),
                model.as_ref(),
            ],
            LIMIT + 1,
            Duration::from_secs(10),
        )
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !output.success
        && String::from_utf8_lossy(&output.stderr)
            .lines()
            .any(|line| line.trim() == "Error: model_catalog_cache_invalid")
    {
        // An unavailable cache can be read from the release only when it still matches the preview.
        output = cli
            .run(
                [
                    "models".as_ref(),
                    "--release-catalog".as_ref(),
                    "--expected-catalog-digest".as_ref(),
                    digest.as_ref(),
                    "status".as_ref(),
                    "--data-dir".as_ref(),
                    data.as_os_str(),
                    "--".as_ref(),
                    model.as_ref(),
                ],
                LIMIT + 1,
                deadline.saturating_duration_since(tokio::time::Instant::now()),
            )
            .await
            .map_err(|_| UNAVAILABLE)?;
    }
    if !output.success {
        return Err(failure(&output.stderr));
    }
    let mut result = decode_status(&output.stdout, model, digest)?;
    result["data_directory_fingerprint"] = model_setup::data_directory_fingerprint(data).into();
    Ok(result)
}
pub(crate) async fn status(
    cli: &CortanaCli,
    config: &Path,
    model: &str,
    digest: &str,
) -> Result<Value, String> {
    validate_selection(model, digest)?;
    let data = model_setup::data_directory(config).map_err(|_| UNAVAILABLE)?;
    status_at(cli, &data, model, digest).await
}
pub(crate) fn approved_directory(config: &Path, fingerprint: &str) -> Result<PathBuf, String> {
    if !model_setup::valid_digest(fingerprint) {
        return Err("Invalid model storage identity.".into());
    }
    let data = model_setup::data_directory(config).map_err(|_| UNAVAILABLE)?;
    if model_setup::data_directory_fingerprint(&data) != fingerprint {
        return Err(STORAGE_CHANGED.into());
    }
    Ok(data)
}
pub(crate) async fn accept(
    cli: &CortanaCli,
    config: &Path,
    model: &str,
    digest: &str,
    fingerprint: &str,
    approved: bool,
) -> Result<Value, String> {
    if !approved {
        return Err("Model licence acceptance requires explicit approval.".into());
    }
    validate_selection(model, digest)?;
    let data = approved_directory(config, fingerprint)?;
    let _request = ACCEPT_REQUEST
        .try_lock()
        .map_err(|_| "Model licence acceptance is already running.")?;
    let output = cli
        .run(
            [
                "models".as_ref(),
                "--release-catalog".as_ref(),
                "--expected-catalog-digest".as_ref(),
                digest.as_ref(),
                "accept-license".as_ref(),
                "--data-dir".as_ref(),
                data.as_os_str(),
                "--accept".as_ref(),
                "--".as_ref(),
                model.as_ref(),
            ],
            LIMIT + 1,
            Duration::from_secs(20),
        )
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !output.success {
        return Err(failure(&output.stderr));
    }
    if output.stdout.len() > LIMIT {
        return Err(UNAVAILABLE.into());
    }
    let receipt: Acceptance = serde_json::from_slice(&output.stdout).map_err(|_| UNAVAILABLE)?;
    if receipt.model_id != model
        || receipt.catalog_digest != digest
        || !timestamp(receipt.accepted_at_unix_ms)
    {
        return Err(UNAVAILABLE.into());
    }
    let result = status_at(cli, &data, model, digest).await?;
    if result["accepted_at_unix_ms"].is_null() {
        return Err(UNAVAILABLE.into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_consent_is_shown_without_claiming_model_integrity() {
        let value = json!({"integrity":"not_verified","status":{
            "catalog_digest":"a".repeat(64),"model_id":"Synthetic/Embed",
            "source_revision":"b".repeat(40),"license_id":"Synthetic-License",
            "requires_license_acceptance":true,"license_accepted_at_unix_ms":123456,
            "quantizations":[]}});
        let report = decode_status(
            &serde_json::to_vec(&value).unwrap(),
            "Synthetic/Embed",
            &"a".repeat(64),
        )
        .unwrap();
        assert_eq!(
            report["contract_version"],
            "cortana.desktop-model-license.v1"
        );
        assert_eq!(report["accepted_at_unix_ms"], 123456);
        assert_eq!(report["integrity"], "not_verified");
    }
    #[test]
    fn stored_consent_rejects_other_snapshots_and_invalid_receipts() {
        let original = json!({"integrity":"not_verified","status":{
            "catalog_digest":"a".repeat(64),"model_id":"Synthetic/Embed","source_revision":"b".repeat(40),
            "license_id":"Synthetic-License","requires_license_acceptance":true,"license_accepted_at_unix_ms":123456,"quantizations":[]}});
        for (pointer, replacement) in [
            ("/integrity", json!("verified")),
            ("/status/catalog_digest", json!("c".repeat(64))),
            ("/status/model_id", json!("Synthetic/Other")),
            ("/status/source_revision", json!("mutable")),
            ("/status/license_accepted_at_unix_ms", json!(0)),
            (
                "/status/license_accepted_at_unix_ms",
                json!(SAFE_INTEGER + 1),
            ),
        ] {
            let mut value = original.clone();
            *value.pointer_mut(pointer).unwrap() = replacement;
            assert!(
                decode_status(
                    &serde_json::to_vec(&value).unwrap(),
                    "Synthetic/Embed",
                    &"a".repeat(64)
                )
                .is_err(),
                "{pointer}"
            );
        }
        assert!(decode_status(&vec![b' '; LIMIT + 1], "Synthetic/Embed", &"a".repeat(64)).is_err());
        let mut value = original;
        value["status"]["license_accepted_at_unix_ms"] = Value::Null;
        assert!(
            decode_status(
                &serde_json::to_vec(&value).unwrap(),
                "Synthetic/Embed",
                &"a".repeat(64)
            )
            .unwrap()["accepted_at_unix_ms"]
                .is_null()
        );
    }

    #[tokio::test]
    async fn changed_storage_and_unapproved_requests_fail_before_the_cli_runs() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let old = base.join("old-data");
        let current = base.join("new-data");
        let config = base.join("config.toml");
        let contents = format!("data_dir = {current:?}\n[auth]\nowner_token_native = false\n");
        std::fs::write(&config, &contents).unwrap();
        let cli = CortanaCli::new(base.join("absent-cli"));
        let result = accept(
            &cli,
            &config,
            "Synthetic/Embed",
            &"a".repeat(64),
            &model_setup::data_directory_fingerprint(&old),
            true,
        )
        .await;
        assert_eq!(result.unwrap_err(), STORAGE_CHANGED);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), contents);
        assert!(!old.exists() && !current.exists());
        assert_eq!(
            accept(&cli, &config, "../outside", "invalid", "invalid", false)
                .await
                .unwrap_err(),
            "Model licence acceptance requires explicit approval."
        );
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn invalid_selection_does_not_read_settings_or_start_a_cli() {
        let root = tempfile::tempdir().unwrap();
        let cli = CortanaCli::new(root.path().join("absent-cli"));
        let config = root.path().join("absent-config");
        for model in ["../outside", "Synthetic//Embed", "bad\nmodel", ""] {
            assert_eq!(
                status(&cli, &config, model, &"a".repeat(64))
                    .await
                    .unwrap_err(),
                "Invalid model identifier."
            );
        }
        assert_eq!(
            status(&cli, &config, "Synthetic/Embed", "bad")
                .await
                .unwrap_err(),
            "Invalid model catalog digest."
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn first_use_status_verifies_release_catalog_without_creating_storage() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let data = base.join("missing-data");
        let config = base.join("config.toml");
        std::fs::write(&config, format!("data_dir = {data:?}\n")).unwrap();
        let executable = base.join("synthetic-cli");
        let report = json!({"integrity":"not_verified","status":{
            "catalog_digest":"a".repeat(64),"model_id":"Synthetic/Embed",
            "source_revision":"b".repeat(40),"license_id":"Synthetic-License",
            "requires_license_acceptance":true,"license_accepted_at_unix_ms":null}});
        let script = format!(
            r#"#!/bin/sh
if [ "$2" = "--cached-catalog" ]; then
  echo 'Error: model_catalog_cache_invalid' >&2
  exit 1
fi
[ "$2" = "--release-catalog" ] || exit 2
[ "$3" = "--expected-catalog-digest" ] || exit 3
[ "$4" = "{}" ] || exit 4
[ "$5" = "status" ] || exit 5
cat <<'SYNTHETIC_RECEIPT'
{report}
SYNTHETIC_RECEIPT
"#,
            "a".repeat(64)
        );
        std::fs::write(&executable, &script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let result = status(
            &CortanaCli::new(executable.clone()),
            &config,
            "Synthetic/Embed",
            &"a".repeat(64),
        )
        .await
        .unwrap();
        assert!(result["accepted_at_unix_ms"].is_null());
        assert_eq!(result["integrity"], "not_verified");
        assert!(!data.exists());

        let cached_report = format!("cat <<'SYNTHETIC_CACHE'\n{report}\nSYNTHETIC_CACHE\nexit 0");
        let cached = script
            .replace(
                "echo 'Error: model_catalog_cache_invalid' >&2\n  exit 1",
                &cached_report,
            )
            .replace("[ \"$2\" = \"--release-catalog\" ] || exit 2", "exit 99");
        std::fs::write(&executable, cached).unwrap();
        assert!(
            status(
                &CortanaCli::new(executable.clone()),
                &config,
                "Synthetic/Embed",
                &"a".repeat(64)
            )
            .await
            .is_ok()
        );

        let stale = script.replace(
            &format!("cat <<'SYNTHETIC_RECEIPT'\n{report}\nSYNTHETIC_RECEIPT"),
            "echo 'Error: model_catalog_approval_stale' >&2\nexit 1",
        );
        std::fs::write(&executable, stale).unwrap();
        assert_eq!(
            status(
                &CortanaCli::new(executable.clone()),
                &config,
                "Synthetic/Embed",
                &"a".repeat(64)
            )
            .await
            .unwrap_err(),
            "The model catalog changed. Review the choices and licence again."
        );

        std::fs::write(
            &executable,
            script.replace("model_catalog_cache_invalid", "model_download_store_busy"),
        )
        .unwrap();
        assert_eq!(
            status(
                &CortanaCli::new(executable),
                &config,
                "Synthetic/Embed",
                &"a".repeat(64)
            )
            .await
            .unwrap_err(),
            "A model operation is already running. Try again when it finishes."
        );
        assert!(!data.exists());
    }

    #[test]
    fn recovery_errors_do_not_echo_cli_output() {
        assert_eq!(
            failure(b"Error: model_catalog_approval_stale\n"),
            "The model catalog changed. Review the choices and licence again."
        );
        assert_eq!(
            failure(b"Error: model_download_store_busy\n"),
            "A model operation is already running. Try again when it finishes."
        );
        assert_eq!(
            failure(b"Error: model_download_store_in_use\n"),
            "Stop the local model runtime before downloading a model or accepting its licence."
        );
        assert_eq!(
            failure(b"synthetic private diagnostic details"),
            UNAVAILABLE
        );
    }
}
