use crate::{cli::CortanaCli, settings};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    time::Duration,
};

const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemovalPlan {
    contract_version: String,
    kind: String,
    operation: String,
    data_directory: PathBuf,
    environment: String,
    receipt_sha256: String,
    owned_caches: BTreeMap<String, String>,
    retained_entries: Vec<String>,
    application_control_lock_retained: bool,
    pub(crate) plan_digest: String,
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_entry(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1024
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|ch| ch.is_control() || ch == '/' || ch == '\\')
}

fn decode_report(
    bytes: &[u8],
    data: &Path,
    environment: &str,
    kind: &str,
) -> Result<RemovalPlan, String> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err("runtime removal response exceeds its limit".into());
    }
    let report: RemovalPlan =
        serde_json::from_slice(bytes).map_err(|_| "invalid runtime removal response")?;
    if !data.is_absolute()
        || data.file_name().is_none()
        || data.components().count() > 64
        || data.as_os_str().as_encoded_bytes().len() > 4096
        || data
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || report.contract_version != "cortana.python-runtime-removal.v1"
        || report.kind != kind
        || report.operation != "uninstall"
        || report.data_directory != data
        || report.environment != environment
        || !is_digest(environment)
        || !is_digest(&report.receipt_sha256)
        || !is_digest(&report.plan_digest)
        || !report.application_control_lock_retained
        || report.owned_caches.len() > 2
        || report.owned_caches.iter().any(|(name, digest)| {
            !matches!(name.as_str(), "archive-cache" | "wheel-cache") || !is_digest(digest)
        })
        || report.retained_entries.len() > 4096
        || report.retained_entries.iter().any(|name| !is_entry(name))
    {
        return Err("runtime removal response does not match its approved destination".into());
    }
    Ok(report)
}

fn command_error(stderr: &[u8]) -> String {
    let error = String::from_utf8_lossy(stderr);
    if error.contains("runtime_environment_in_use") {
        "Stop the local model runtime before removing it."
    } else if error.contains("runtime_removal_approval_required") {
        "Runtime removal needs a fresh plan."
    } else {
        "Local model runtime removal could not complete. Review a new removal plan to finish cleanup."
    }.into()
}

pub(crate) async fn prepare(
    cli: &CortanaCli,
    config: &Path,
    environment: &str,
) -> Result<RemovalPlan, String> {
    if !is_digest(environment) {
        return Err("invalid model environment identifier".into());
    }
    let data = PathBuf::from(
        settings::load_without_secret_states_at(config)?
            .runtime
            .data_dir,
    );
    let output = cli
        .run(
            [
                "runtime".as_ref(),
                "environment-uninstall-plan".as_ref(),
                "--data-dir".as_ref(),
                data.as_os_str(),
                "--environment".as_ref(),
                environment.as_ref(),
            ],
            MAX_RESPONSE_BYTES + 1,
            Duration::from_secs(15),
        )
        .await?;
    if !output.success {
        return Err(command_error(&output.stderr));
    }
    decode_report(&output.stdout, &data, environment, "plan")
}

pub(crate) async fn remove(cli: &CortanaCli, plan: &RemovalPlan) -> Result<String, String> {
    let output = cli
        .run(
            [
                "runtime".as_ref(),
                "environment-uninstall".as_ref(),
                "--data-dir".as_ref(),
                plan.data_directory.as_os_str(),
                "--environment".as_ref(),
                plan.environment.as_ref(),
                "--accept-plan".as_ref(),
                plan.plan_digest.as_ref(),
            ],
            MAX_RESPONSE_BYTES + 1,
            Duration::from_secs(600),
        )
        .await?;
    if !output.success {
        return Err(command_error(&output.stderr));
    }
    let actual = decode_report(
        &output.stdout,
        &plan.data_directory,
        &plan.environment,
        "removed",
    )?;
    let mut expected = plan.clone();
    expected.kind = "removed".into();
    if actual != expected {
        return Err("runtime removal does not match its approved plan".into());
    }
    Ok("Local model runtime removed.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture(data: &Path) -> Value {
        json!({"contract_version":"cortana.python-runtime-removal.v1", "kind":"plan", "operation":"uninstall",
            "data_directory":data, "environment":"a".repeat(64), "receipt_sha256":"b".repeat(64),
            "owned_caches":{"archive-cache":"c".repeat(64)}, "retained_entries":["unrelated-runtime"],
            "application_control_lock_retained":true, "plan_digest":"d".repeat(64)})
    }

    #[test]
    fn removal_report_is_bound_to_the_native_destination_receipt_and_cache_owners() {
        let data = std::env::temp_dir().join("synthetic-cortana-removal");
        let id = "a".repeat(64);
        let value = fixture(&data);
        assert!(decode_report(&serde_json::to_vec(&value).unwrap(), &data, &id, "plan").is_ok());
        for (key, changed) in [
            ("operation", json!("install")),
            ("environment", json!("e".repeat(64))),
            ("data_directory", json!(data.join("elsewhere"))),
            ("receipt_sha256", json!("bad")),
            ("owned_caches", json!({"../outside":"c".repeat(64)})),
            ("retained_entries", json!(["../outside"])),
            ("application_control_lock_retained", json!(false)),
            ("unrecognized", json!(true)),
        ] {
            let mut tampered = value.clone();
            tampered[key] = changed;
            assert!(
                decode_report(&serde_json::to_vec(&tampered).unwrap(), &data, &id, "plan").is_err(),
                "{key}"
            );
        }
        assert!(decode_report(&vec![b' '; 65_537], &data, &id, "plan").is_err());
        assert!(
            decode_report(&serde_json::to_vec(&value).unwrap(), &data, &id, "removed").is_err()
        );
    }
}
