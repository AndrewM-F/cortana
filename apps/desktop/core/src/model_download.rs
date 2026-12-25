use crate::{
    cli::CortanaCli,
    installer::Cancellation,
    model_verification::{self, Plan, Selection},
};
use serde::Deserialize;
use std::{ffi::OsString, path::Path, time::Duration};

const LIMIT: usize = 64 * 1024;
const UNAVAILABLE: &str =
    "Model download is unavailable. Check storage and network access, then retry.";

pub(crate) fn prepare(config: &Path, selection: Selection, approved: bool) -> Result<Plan, String> {
    if !approved {
        return Err("Model download requires explicit approval.".into());
    }
    selection.resolve(config)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Platform {
    os: String,
    architecture: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    catalog_digest: String,
    model_id: String,
    source_revision: String,
    quantization: String,
    platform: Platform,
    size_bytes: u64,
    requires_license_acceptance: bool,
    license_accepted: bool,
    license_accepted_at_unix_ms: Option<u64>,
    installed: bool,
}

fn validate_receipt(
    bytes: &[u8],
    selection: &Selection,
    os: &str,
    arch: &str,
) -> Result<(), String> {
    if bytes.len() > LIMIT {
        return Err(UNAVAILABLE.into());
    }
    let receipt: Receipt = serde_json::from_slice(bytes).map_err(|_| UNAVAILABLE)?;
    if receipt.catalog_digest != selection.catalog_digest
        || receipt.model_id != selection.model_id
        || receipt.quantization != selection.quantization
        || !receipt.installed
        || receipt.platform.os != os
        || receipt.platform.architecture != arch
        || !(1..=4 * 1024 * 1024 * 1024 * 1024).contains(&receipt.size_bytes)
        || ![40, 64].contains(&receipt.source_revision.len())
        || !receipt
            .source_revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || (receipt.requires_license_acceptance
            && (!receipt.license_accepted || receipt.license_accepted_at_unix_ms.is_none()))
        || receipt
            .license_accepted_at_unix_ms
            .is_some_and(|value| value == 0 || value > (1 << 53) - 1)
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(())
}

fn arguments(plan: &Plan) -> Vec<OsString> {
    vec![
        "models".into(),
        "--release-catalog".into(),
        "--expected-catalog-digest".into(),
        plan.selection.catalog_digest.clone().into(),
        "download".into(),
        "--data-dir".into(),
        plan.data.clone().into_os_string(),
        "--quantization".into(),
        plan.selection.quantization.clone().into(),
        "--".into(),
        plan.selection.model_id.clone().into(),
    ]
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
        .any(|line| line.trim() == "Error: model_download_license_not_accepted")
    {
        "Review and accept the model licence before downloading.".into()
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

pub(crate) async fn download(
    cli: &CortanaCli,
    plan: &Plan,
    cancelled: &Cancellation,
) -> Result<String, String> {
    if cancelled.is_cancelled() {
        return Err("Model download was cancelled.".into());
    }
    let output = cli
        .run_until(
            arguments(plan),
            LIMIT + 1,
            Duration::from_secs(24 * 60 * 60 + 30),
            cancelled.cancelled(),
        )
        .await
        .map_err(|_| {
            if cancelled.is_cancelled() {
                "Model download was cancelled."
            } else {
                UNAVAILABLE
            }
        })?;
    if !output.success {
        return Err(failure(&output.stderr));
    }
    validate_receipt(
        &output.stdout,
        &plan.selection,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )?;
    model_verification::verify(cli, plan, cancelled).await?;
    Ok("Model files downloaded and passed integrity verification.".into())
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
    fn download_receipt_must_match_selection_platform_and_required_consent() {
        let selected = selection();
        let valid = json!({"catalog_digest":selected.catalog_digest,"model_id":selected.model_id,"source_revision":"c".repeat(40),"quantization":"fp32","platform":{"os":"linux","architecture":"x86_64"},"size_bytes":123,"requires_license_acceptance":true,"license_accepted":true,"license_accepted_at_unix_ms":1234,"installed":true});
        let decode = |value: &serde_json::Value| {
            validate_receipt(
                &serde_json::to_vec(value).unwrap(),
                &selected,
                "linux",
                "x86_64",
            )
        };
        assert!(decode(&valid).is_ok());
        for (pointer, value) in [
            ("/catalog_digest", json!("b".repeat(64))),
            ("/model_id", json!("Synthetic/Other")),
            ("/quantization", json!("int8")),
            ("/source_revision", json!("main")),
            ("/platform/os", json!("macos")),
            ("/platform/architecture", json!("aarch64")),
            ("/size_bytes", json!(0)),
            ("/installed", json!(false)),
            ("/license_accepted", json!(false)),
            ("/license_accepted_at_unix_ms", json!(null)),
            ("/license_accepted_at_unix_ms", json!(1u64 << 53)),
        ] {
            let mut altered = valid.clone();
            *altered.pointer_mut(pointer).unwrap() = value;
            assert!(decode(&altered).is_err(), "{pointer}");
        }
        assert!(validate_receipt(&vec![b' '; LIMIT + 1], &selected, "linux", "x86_64").is_err());
    }

    #[test]
    fn download_requires_explicit_approval_before_configuration_access() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            prepare(&temp.path().join("missing.toml"), selection(), false)
                .err()
                .unwrap(),
            "Model download requires explicit approval."
        );
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn recovery_messages_do_not_echo_private_cli_diagnostics() {
        for stderr in [
            b"private synthetic diagnostic".as_slice(),
            b"Error: model_catalog_approval_stale\nprivate synthetic diagnostic",
            b"Error: model_download_license_not_accepted\nprivate synthetic diagnostic",
            b"Error: model_download_store_busy\nprivate synthetic diagnostic",
        ] {
            assert!(!failure(stderr).contains("private synthetic diagnostic"));
        }
        assert_eq!(
            failure(b"Error: model_download_store_in_use\n"),
            "Stop the local model runtime before downloading a model or accepting its licence."
        );
        assert_eq!(
            failure(b"Error: model_download_license_not_accepted"),
            "Review and accept the model licence before downloading."
        );
    }

    #[tokio::test]
    async fn cancelled_download_cannot_start_a_cli_or_create_storage() {
        let temp = tempfile::tempdir().unwrap();
        let plan = Plan {
            selection: selection(),
            data: temp.path().join("data"),
        };
        let cancelled = Cancellation::default();
        cancelled.cancel();
        assert_eq!(
            download(
                &CortanaCli::new(temp.path().join("missing-cli")),
                &plan,
                &cancelled
            )
            .await
            .unwrap_err(),
            "Model download was cancelled."
        );
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn download_job_checks_both_process_receipts_and_settles_mid_download_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = root.join("fixture.rs");
        let executable = root.join(if cfg!(windows) {
            "fixture.exe"
        } else {
            "fixture"
        });
        std::fs::write(
            &source,
            include_str!("../tests/support/model_cli_fixture.rs"),
        )
        .unwrap();
        let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let compiled = std::process::Command::new(compiler)
            .arg("--edition=2024")
            .arg(&source)
            .arg("-o")
            .arg(&executable)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "fixture compilation failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let cli = CortanaCli::new(executable);
        for quantization in ["fp32", "wrong-receipt", "bad-integrity", "slow"] {
            let data = root.join(quantization);
            let config = root.join(format!("{quantization}.toml"));
            let config_text = toml::to_string(&json!({"data_dir":data})).unwrap();
            std::fs::write(&config, &config_text).unwrap();
            let mut selected = selection();
            selected.quantization = quantization.into();
            selected.data_directory_fingerprint =
                crate::model_setup::data_directory_fingerprint(&data);
            let installer = crate::installer::Installer::default();
            let started = installer
                .start_model_download(&cli, &config, selected, true)
                .unwrap();
            if quantization == "slow" {
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        let ready = std::fs::read_to_string(data.join("pid"))
                            .ok()
                            .and_then(|pid| pid.parse::<u32>().ok())
                            .is_some_and(|pid| pid > 0);
                        if ready {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
                assert!(installer.cancel(&started.id).unwrap().cancellable);
            }
            let finished = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let job = installer.status(&started.id).unwrap();
                    if !matches!(job.status, "running" | "cancelling") {
                        break job;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let trace = std::fs::read_to_string(data.join("trace")).unwrap();
            match quantization {
                "fp32" => {
                    assert_eq!(finished.status, "succeeded");
                    assert_eq!(trace, "download\nverify\n");
                }
                "wrong-receipt" => {
                    assert_eq!(finished.status, "failed");
                    assert_eq!(trace, "download\n");
                }
                "bad-integrity" => {
                    assert_eq!(finished.status, "failed");
                    assert_eq!(trace, "download\nverify\n");
                }
                "slow" => {
                    assert_eq!(finished.status, "cancelled");
                    assert_eq!(trace, "download\n");
                    assert_eq!(finished.log, "Model download was cancelled.");
                    #[cfg(unix)]
                    {
                        let pid = std::fs::read_to_string(data.join("pid"))
                            .unwrap()
                            .parse::<i32>()
                            .unwrap();
                        assert_eq!(
                            unsafe { libc::kill(pid, 0) },
                            -1,
                            "owned fixture process must be reaped"
                        );
                    }
                }
                _ => unreachable!(),
            }
            assert_eq!(std::fs::read_to_string(config).unwrap(), config_text);
        }
    }
}
