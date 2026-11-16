use crate::{cli::CortanaCli, installer::Cancellation, model_license};
use serde::Deserialize;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

const LIMIT: usize = 64 * 1024;
const UNAVAILABLE: &str =
    "Model verification is unavailable. Check the downloaded files and retry.";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub(crate) model_id: String,
    pub(crate) catalog_digest: String,
    pub(crate) quantization: String,
    pub(crate) data_directory_fingerprint: String,
}

pub(crate) struct Plan {
    pub(crate) selection: Selection,
    pub(crate) data: PathBuf,
}

pub(crate) fn prepare(config: &Path, selection: Selection, approved: bool) -> Result<Plan, String> {
    if !approved {
        return Err("Model verification requires explicit approval.".into());
    }
    selection.resolve(config)
}

impl Selection {
    pub(crate) fn resolve(self, config: &Path) -> Result<Plan, String> {
        model_license::validate_selection(&self.model_id, &self.catalog_digest)?;
        if self.quantization.is_empty()
            || self.quantization.len() > 32
            || !self.quantization.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte)
            })
        {
            return Err("Invalid model quantization.".into());
        }
        let data = model_license::approved_directory(config, &self.data_directory_fingerprint)?;
        Ok(Plan {
            selection: self,
            data,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    integrity: String,
    catalog_digest: String,
    model_id: String,
    source_revision: String,
    quantization: String,
    file_count: u64,
}

fn validate_receipt(bytes: &[u8], selection: &Selection) -> Result<(), String> {
    if bytes.len() > LIMIT {
        return Err(UNAVAILABLE.into());
    }
    let receipt: Receipt = serde_json::from_slice(bytes).map_err(|_| UNAVAILABLE)?;
    if receipt.integrity != "verified"
        || receipt.catalog_digest != selection.catalog_digest
        || receipt.model_id != selection.model_id
        || receipt.quantization != selection.quantization
        || !(1..=512).contains(&receipt.file_count)
        || ![40, 64].contains(&receipt.source_revision.len())
        || !receipt
            .source_revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(())
}

fn arguments(plan: &Plan) -> Vec<OsString> {
    vec![
        "models".into(),
        "--cached-catalog".into(),
        plan.selection.catalog_digest.clone().into(),
        "--model-data-dir".into(),
        plan.data.clone().into_os_string(),
        "--expected-catalog-digest".into(),
        plan.selection.catalog_digest.clone().into(),
        "verify".into(),
        "--data-dir".into(),
        plan.data.clone().into_os_string(),
        "--quantization".into(),
        plan.selection.quantization.clone().into(),
        "--".into(),
        plan.selection.model_id.clone().into(),
    ]
}

pub(crate) async fn verify(
    cli: &CortanaCli,
    plan: &Plan,
    cancelled: &Cancellation,
) -> Result<String, String> {
    if cancelled.is_cancelled() {
        return Err("Model verification was cancelled.".into());
    }
    let output = cli
        .run_until(
            arguments(plan),
            LIMIT + 1,
            Duration::from_secs(1800),
            cancelled.cancelled(),
        )
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !output.success {
        return Err(UNAVAILABLE.into());
    }
    validate_receipt(&output.stdout, &plan.selection)?;
    Ok("Model files passed integrity verification.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn selection() -> Selection {
        Selection {
            model_id: "Synthetic/Embed".into(),
            catalog_digest: "a".repeat(64),
            quantization: "fp32".into(),
            data_directory_fingerprint: "b".repeat(64),
        }
    }

    #[test]
    fn verification_receipt_requires_exact_selection_and_current_hash_proof() {
        let selection = selection();
        let valid = json!({"integrity":"verified","catalog_digest":selection.catalog_digest,"model_id":selection.model_id,"source_revision":"c".repeat(40),"quantization":"fp32","file_count":2});
        let decode = |value: &serde_json::Value| {
            validate_receipt(&serde_json::to_vec(value).unwrap(), &selection)
        };
        assert!(decode(&valid).is_ok());
        for (key, value) in [
            ("integrity", json!("not_verified")),
            ("catalog_digest", json!("b".repeat(64))),
            ("model_id", json!("Synthetic/Other")),
            ("quantization", json!("int8")),
            ("source_revision", json!("main")),
            ("file_count", json!(0)),
            ("file_count", json!(513)),
            ("file_count", json!(1.5)),
        ] {
            let mut altered = valid.clone();
            altered[key] = value;
            assert!(decode(&altered).is_err(), "{key}");
        }
        assert!(validate_receipt(&vec![b' '; LIMIT + 1], &selection).is_err());
    }

    #[test]
    fn invalid_verification_selection_cannot_read_config_or_create_storage() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("missing.toml");
        assert_eq!(
            prepare(&config, selection(), false).err().unwrap(),
            "Model verification requires explicit approval."
        );
        for quantization in ["", "fp 32", "../fp32", "FP32", "fp32\n"] {
            let mut selected = selection();
            selected.quantization = quantization.into();
            assert_eq!(
                prepare(&config, selected, true).err().unwrap(),
                "Invalid model quantization."
            );
        }
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn verification_uses_only_the_approved_cached_catalog_and_owned_directory() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap().join("data");
        let plan = Plan {
            selection: selection(),
            data: data.clone(),
        };
        assert_eq!(
            arguments(&plan),
            vec![
                OsString::from("models"),
                "--cached-catalog".into(),
                "a".repeat(64).into(),
                "--model-data-dir".into(),
                data.clone().into_os_string(),
                "--expected-catalog-digest".into(),
                "a".repeat(64).into(),
                "verify".into(),
                "--data-dir".into(),
                data.into_os_string(),
                "--quantization".into(),
                "fp32".into(),
                "--".into(),
                "Synthetic/Embed".into()
            ]
        );
    }

    #[tokio::test]
    async fn cancelled_verification_does_not_launch_a_cli_or_create_storage() {
        let temp = tempfile::tempdir().unwrap();
        let plan = Plan {
            selection: selection(),
            data: temp.path().join("absent"),
        };
        let cancelled = Cancellation::default();
        cancelled.cancel();
        assert_eq!(
            verify(
                &CortanaCli::new(temp.path().join("missing-cli")),
                &plan,
                &cancelled
            )
            .await
            .unwrap_err(),
            "Model verification was cancelled."
        );
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn missing_cached_catalog_fails_as_a_settled_job_without_initializing_storage() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap().join("data");
        let config = temp.path().join("config.toml");
        let contents = toml::to_string(&json!({"data_dir":data})).unwrap();
        std::fs::write(&config, &contents).unwrap();
        let mut selected = selection();
        selected.data_directory_fingerprint = crate::model_setup::data_directory_fingerprint(&data);
        let cli = crate::cli::test_support::bundled_cli()
            .expect("build the root Cortana runtime before native integration tests");
        let installer = crate::installer::Installer::default();
        let started = installer
            .start_model_verification(&cli, &config, selected, true)
            .unwrap();
        assert!(started.cancellable);
        let finished = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snapshot = installer.status(&started.id).unwrap();
                if snapshot.status != "running" {
                    break snapshot;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(finished.status, "failed");
        assert_eq!(finished.log, UNAVAILABLE);
        assert!(finished.retryable);
        assert!(finished.completed_at_unix_seconds.is_some());
        assert!(!data.exists());
        assert_eq!(std::fs::read_to_string(config).unwrap(), contents);
    }
}
