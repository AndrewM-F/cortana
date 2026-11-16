use std::{io::Read, path::Path};

use serde::Serialize;

use crate::{config::Config, hardware, store};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

mod models;
mod runtimes;
mod services;
pub use models::DoctorModelCheck;
pub use runtimes::DoctorRuntimeCheck;
pub use services::DoctorServiceCheck;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DoctorState {
    Passed,
    Failed,
    NotChecked,
}

#[derive(Clone, Debug, Serialize)]
pub struct DoctorCheck {
    pub code: &'static str,
    pub state: DoctorState,
}

#[derive(Debug, Serialize)]
pub struct DoctorReport {
    pub contract_version: &'static str,
    pub passed: bool,
    pub checks: Vec<DoctorCheck>,
    pub hardware: Option<hardware::HardwareReport>,
    pub store: Option<store::DoctorStoreReport>,
    pub models: Vec<DoctorModelCheck>,
    pub runtimes: Vec<DoctorRuntimeCheck>,
    pub services: Vec<DoctorServiceCheck>,
}

pub async fn inspect(config_path: &Path) -> DoctorReport {
    let mut report = DoctorReport {
        contract_version: "cortana.doctor.v1",
        passed: false,
        checks: Vec::new(),
        hardware: None,
        store: None,
        models: Vec::new(),
        runtimes: Vec::new(),
        services: Vec::new(),
    };
    let config = match read_config(config_path) {
        Ok(config) => config,
        Err(code) => {
            report.checks.push(DoctorCheck {
                code,
                state: DoctorState::Failed,
            });
            return report;
        }
    };
    report.checks.push(DoctorCheck {
        code: "config_valid",
        state: DoctorState::Passed,
    });
    let hardware = hardware::probe(&config.data_dir).await;
    let known_memory =
        hardware.memory.total_bytes.is_some() && hardware.memory.available_bytes.is_some();
    report.checks.push(DoctorCheck {
        code: if known_memory {
            "hardware_probed"
        } else {
            "hardware_unknown"
        },
        state: if known_memory {
            DoctorState::Passed
        } else {
            DoctorState::Failed
        },
    });
    report.hardware = Some(hardware);
    let database_path = config.database_path();
    let dimension = config.embedding.dimension;
    let expected_fingerprint = config
        .embedding
        .service
        .managed
        .as_ref()
        .map(|_| crate::embed::OpenAiEmbedder::fingerprint_for_config(&config.embedding));
    let generation_required = expected_fingerprint.is_some();
    let store_report = tokio::task::spawn_blocking(move || match expected_fingerprint.as_deref() {
        Some(expected) => store::probe_database_integrity_with_generation(
            &database_path,
            Some(dimension),
            expected,
        ),
        None => store::probe_database_integrity(&database_path, Some(dimension)),
    })
    .await;
    match store_report {
        Ok(store_report) => {
            use store::DoctorStoreCode;
            let code = match store_report.code {
                DoctorStoreCode::Missing => "store_missing",
                DoctorStoreCode::Unreadable => "store_unreadable",
                DoctorStoreCode::MetadataInvalid => "store_metadata_invalid",
                DoctorStoreCode::DimensionMismatch => "store_dimension_mismatch",
                DoctorStoreCode::SampleInvalid => "store_sample_invalid",
                DoctorStoreCode::IntegrityInvalid => "store_integrity_invalid",
                DoctorStoreCode::IntegrityBudgetExceeded => "store_integrity_budget_exceeded",
                DoctorStoreCode::IntegrityUnavailable => "store_integrity_unavailable",
                DoctorStoreCode::SampleOk => "store_integrity_ok",
                DoctorStoreCode::TimedOut => "store_timed_out",
            };
            let state = if store_report.code == DoctorStoreCode::SampleOk {
                DoctorState::Passed
            } else {
                DoctorState::Failed
            };
            report.checks.push(DoctorCheck { code, state });
            report.store = Some(store_report);
        }
        Err(_) => report.checks.push(DoctorCheck {
            code: "store_unreadable",
            state: DoctorState::Failed,
        }),
    }
    if generation_required {
        let generation = report
            .store
            .as_ref()
            .map(|store| store.embedding_generation)
            .unwrap_or_default();
        let (code, state) = match generation {
            store::DoctorGenerationState::Matching => {
                ("embedding_generation_verified", DoctorState::Passed)
            }
            store::DoctorGenerationState::Mismatch => {
                ("embedding_generation_mismatch", DoctorState::Failed)
            }
            store::DoctorGenerationState::Unrecorded => {
                ("embedding_generation_unrecorded", DoctorState::Failed)
            }
            store::DoctorGenerationState::NotChecked => {
                ("embedding_generation_not_checked", DoctorState::NotChecked)
            }
        };
        report.checks.push(DoctorCheck { code, state });
    }
    let source_config = config.clone();
    report.checks.push(
        tokio::task::spawn_blocking(move || source_validation_check(&source_config))
            .await
            .unwrap_or(DoctorCheck {
                code: "source_validation_unavailable",
                state: DoctorState::Failed,
            }),
    );
    let (check, models) = models::inspect(&config).await;
    report.checks.push(check);
    report.models = models;
    let (check, runtimes) = runtimes::inspect(&config).await;
    report.checks.push(check);
    let managed_embedding = config.embedding.service.managed.is_some();
    let embedding_health = if managed_embedding {
        runtimes
            .iter()
            .find(|runtime| runtime.role == "embedding")
            .and_then(|runtime| match runtime.code {
                "runtime_healthy" => Some(true),
                "runtime_probe_failed" => Some(false),
                _ => None,
            })
    } else {
        crate::supervisor::check_local_embedding(&config).await
    };
    let (code, state) = match embedding_health {
        Some(true) => ("embedding_healthy", DoctorState::Passed),
        Some(false) => ("embedding_unhealthy", DoctorState::Failed),
        None if managed_embedding => ("embedding_managed_not_checked", DoctorState::NotChecked),
        None => ("embedding_remote_not_checked", DoctorState::NotChecked),
    };
    report.checks.push(DoctorCheck { code, state });
    report.runtimes = runtimes;
    let (check, services) = services::inspect(&config).await;
    report.checks.push(check);
    report.services = services;
    report.passed = report
        .checks
        .iter()
        .all(|check| check.state == DoctorState::Passed);
    report
}

fn read_config(path: &Path) -> Result<Config, &'static str> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "config_missing"
        } else {
            "config_invalid"
        }
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > MAX_CONFIG_BYTES
    {
        return Err("config_invalid");
    }
    let mut bytes = Vec::new();
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| "config_invalid")?;
    if !file.metadata().map_err(|_| "config_invalid")?.is_file() {
        return Err("config_invalid");
    }
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "config_invalid")?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err("config_invalid");
    }
    let body = std::str::from_utf8(&bytes).map_err(|_| "config_invalid")?;
    let mut config = Config::from_toml(body, path).map_err(|_| "config_invalid")?;
    config
        .load_environment_bounded(MAX_CONFIG_BYTES)
        .map_err(|_| "environment_invalid")?;
    Ok(config)
}

fn source_validation_check(config: &Config) -> DoctorCheck {
    let check = |code, passed| DoctorCheck {
        code,
        state: if passed {
            DoctorState::Passed
        } else {
            DoctorState::Failed
        },
    };
    if !config.sources.iter().any(|source| source.enabled) {
        return check("source_validation_not_required", true);
    }
    let Some(max_age) = i64::try_from(config.ingestion.validation_max_age_hours)
        .ok()
        .filter(|hours| *hours > 0)
        .and_then(chrono::Duration::try_hours)
    else {
        return check("source_validation_age_unbounded", false);
    };
    let Ok(validations) = crate::source_validation::load(&config.data_dir) else {
        return check("source_validation_unavailable", false);
    };
    let now = chrono::Utc::now();
    let valid = config
        .sources
        .iter()
        .filter(|source| source.enabled)
        .all(|source| {
            let Some(receipt) = validations.get(&source.name) else {
                return false;
            };
            let Ok(fingerprint) = crate::source_validation::configuration_fingerprint(source)
            else {
                return false;
            };
            let age = now.signed_duration_since(receipt.validated_at);
            let documents = source
                .max_documents
                .unwrap_or(config.ingestion.max_documents_per_source);
            let bytes = source
                .max_bytes
                .unwrap_or(config.ingestion.max_bytes_per_source);
            let seconds = source
                .max_duration_seconds
                .unwrap_or(config.ingestion.max_duration_seconds);
            receipt.source == source.name
                && receipt.project == source.project
                && receipt.kind == source.kind
                && receipt.status == "succeeded"
                && receipt.complete == Some(true)
                && receipt.configuration_fingerprint.as_deref() == Some(fingerprint.as_str())
                && age >= chrono::Duration::zero()
                && age <= max_age
                && documents > 0
                && receipt.max_documents >= documents
                && bytes > 0
                && receipt.max_bytes >= bytes
                && seconds > 0
                && receipt.max_seconds >= seconds
        });
    check(
        if valid {
            "source_validation_current"
        } else {
            "source_validation_stale"
        },
        valid,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};
    use tokio::{net::TcpListener, sync::oneshot};

    #[test]
    fn source_validation_without_enabled_sources_reads_or_creates_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: directory.path().join("absent"),
            ..Default::default()
        };
        let check = source_validation_check(&config);
        assert_eq!(check.code, "source_validation_not_required");
        assert_eq!(check.state, DoctorState::Passed);
        assert!(!config.data_dir.exists());
    }

    #[test]
    fn source_validation_requires_fresh_complete_matching_receipts() {
        use crate::source_validation::{self, SourceValidationStatus};
        let directory = tempfile::tempdir().unwrap();
        let source: crate::config::SourceConfig = serde_json::from_value(serde_json::json!({
            "name":"synthetic-source", "kind":"filesystem", "root":directory.path()
        }))
        .unwrap();
        let mut config = Config {
            data_dir: directory.path().join("data"),
            sources: vec![source.clone()],
            ..Default::default()
        };
        assert_eq!(source_validation_check(&config).state, DoctorState::Failed);
        let valid = SourceValidationStatus {
            source: source.name.clone(),
            project: source.project.clone(),
            kind: source.kind.clone(),
            status: "succeeded".into(),
            validated_at: chrono::Utc::now(),
            documents: Some(1),
            bytes: Some(8),
            secret_paths_skipped: Some(0),
            max_documents: config.ingestion.max_documents_per_source,
            max_bytes: config.ingestion.max_bytes_per_source,
            max_seconds: config.ingestion.max_duration_seconds,
            configuration_fingerprint: Some(
                source_validation::configuration_fingerprint(&source).unwrap(),
            ),
            complete: Some(true),
            error: None,
        };
        source_validation::record(&config.data_dir, valid.clone()).unwrap();
        let before = std::fs::read(config.data_dir.join("source-validations.json")).unwrap();
        let check = source_validation_check(&config);
        assert_eq!(check.code, "source_validation_current");
        assert_eq!(check.state, DoctorState::Passed);
        assert_eq!(
            before,
            std::fs::read(config.data_dir.join("source-validations.json")).unwrap()
        );
        for variant in 0..6 {
            let mut invalid = valid.clone();
            match variant {
                0 => invalid.validated_at -= chrono::Duration::hours(169),
                1 => invalid.validated_at += chrono::Duration::hours(1),
                2 => invalid.complete = Some(false),
                3 => invalid.configuration_fingerprint = None,
                4 => invalid.max_documents = 0,
                _ => invalid.status = "failed".into(),
            }
            source_validation::record(&config.data_dir, invalid).unwrap();
            let check = source_validation_check(&config);
            assert_eq!(check.code, "source_validation_stale");
            assert_eq!(check.state, DoctorState::Failed);
        }
        config.ingestion.validation_max_age_hours = 0;
        assert_eq!(
            source_validation_check(&config).code,
            "source_validation_age_unbounded"
        );
    }

    async fn report_for(config: &Config) -> DoctorReport {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(&path, toml::to_string(config).unwrap()).unwrap();
        inspect(&path).await
    }

    fn managed_config(data: &Path) -> Config {
        let mut config = Config {
            data_dir: data.to_path_buf(),
            sources: Vec::new(),
            ..Default::default()
        };
        config.embedding.dimension = 16;
        config.embedding.model = "new-synthetic-alias".into();
        config.embedding.base_url = "https://synthetic.invalid/v1".into();
        config.embedding.service.managed = Some(serde_json::from_value(serde_json::json!({
            "selection":{"catalog_digest":"a".repeat(64),"model_id":"Synthetic/Embed","quantization":"fp32","runtime":"sentence-transformers","backend":"cpu","task":"embed","context_tokens":32},
            "environment":"b".repeat(64),"adapter_sha256":"c".repeat(64)
        })).unwrap());
        config
    }

    #[tokio::test]
    async fn doctor_cannot_pass_an_unverified_managed_generation_with_matching_dimensions() {
        let directory = tempfile::tempdir().unwrap();
        let config = managed_config(directory.path());
        let store = store::Store::open(&config.database_path()).unwrap();
        store
            .ensure_fingerprint("openai:synthetic:legacy-alias:16")
            .unwrap();
        drop(store);
        let report = report_for(&config).await;
        let generation = report
            .checks
            .iter()
            .find(|check| check.code.starts_with("embedding_generation_"))
            .expect("matching dimensions alone cannot prove the managed generation");
        assert_eq!(generation.code, "embedding_generation_mismatch");
        assert_eq!(generation.state, DoctorState::Failed);
        assert!(!report.passed);
    }

    #[tokio::test]
    async fn doctor_verifies_matching_generation_and_refuses_to_record_a_missing_one() {
        let directory = tempfile::tempdir().unwrap();
        let config = managed_config(directory.path());
        let store = store::Store::open(&config.database_path()).unwrap();
        let fingerprint = crate::embed::OpenAiEmbedder::fingerprint_for_config(&config.embedding);
        store.ensure_managed_fingerprint(&fingerprint).unwrap();
        let report = report_for(&config).await;
        assert!(
            report
                .checks
                .iter()
                .any(|check| check.code == "embedding_generation_verified"
                    && check.state == DoctorState::Passed)
        );
        assert_eq!(
            report.store.as_ref().unwrap().embedding_generation,
            store::DoctorGenerationState::Matching
        );
        let runtime = report
            .checks
            .iter()
            .find(|check| check.code.starts_with("managed_runtime_"))
            .expect("matching index metadata cannot verify a missing managed runtime");
        assert_ne!(runtime.state, DoctorState::Passed);
        assert_eq!(
            store.stats().unwrap().embedding_fingerprint.as_deref(),
            Some(fingerprint.as_str())
        );
        let connection = rusqlite::Connection::open(config.database_path()).unwrap();
        connection
            .execute("DELETE FROM meta WHERE key='embedding_fingerprint'", [])
            .unwrap();
        drop(connection);
        let report = report_for(&config).await;
        assert!(
            report
                .checks
                .iter()
                .any(|check| check.code == "embedding_generation_unrecorded"
                    && check.state == DoctorState::Failed)
        );
        assert_eq!(store.stats().unwrap().embedding_fingerprint, None);
    }

    #[tokio::test]
    async fn doctor_reports_full_sqlite_integrity_separately_from_remaining_gates() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = Config {
            data_dir: directory.path().to_path_buf(),
            ..Default::default()
        };
        config.embedding.dimension = 16;
        config.embedding.base_url = "https://synthetic.invalid/v1".into();
        let store = store::Store::open(&config.database_path()).unwrap();
        store.ensure_fingerprint("deterministic:16").unwrap();
        drop(store);
        let report = report_for(&config).await;
        assert!(
            report
                .checks
                .iter()
                .any(|check| check.code == "store_integrity_ok"
                    && check.state == DoctorState::Passed)
        );
        assert_eq!(
            report.store.unwrap().full_integrity,
            store::DoctorIntegrityState::Passed
        );
        assert!(
            !report.passed,
            "remaining unchecked gates must still prevent an overall pass"
        );
    }

    async fn check_vector(dimension: usize, expected_code: &str, expected_state: DoctorState) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/v1/embeddings",
            post(move || async move {
                Json(
                    serde_json::json!({"data": [{"index": 0, "embedding": vec![0.25; dimension]}]}),
                )
            }),
        );
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let mut config = Config {
            data_dir: directory.path().join("absent"),
            ..Default::default()
        };
        config.embedding.base_url = format!("http://{address}/v1");
        config.embedding.dimension = 3;
        let report = report_for(&config).await;
        let _ = stop.send(());
        server.await.unwrap();
        assert!(!config.data_dir.exists());
        assert!(
            report
                .checks
                .iter()
                .any(|check| check.code == expected_code && check.state == expected_state)
        );
        assert!(!report.passed, "missing store must remain a failing check");
    }

    #[tokio::test]
    async fn doctor_checks_the_running_local_embedding_vector() {
        check_vector(3, "embedding_healthy", DoctorState::Passed).await;
    }

    #[tokio::test]
    async fn doctor_rejects_the_wrong_embedding_dimension() {
        check_vector(2, "embedding_unhealthy", DoctorState::Failed).await;
    }

    #[tokio::test]
    async fn doctor_leaves_remote_embedding_providers_unchecked() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = Config {
            data_dir: directory.path().join("absent"),
            ..Default::default()
        };
        config.embedding.base_url = "https://synthetic.invalid/v1".into();
        let report = report_for(&config).await;
        assert!(
            report
                .checks
                .iter()
                .any(|check| check.code == "embedding_remote_not_checked"
                    && check.state == DoctorState::NotChecked)
        );
        assert!(!config.data_dir.exists());
    }

    #[tokio::test]
    async fn doctor_uses_the_configured_private_environment_file() {
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("runtime.env");
        std::fs::write(
            &secret_path,
            "CORTANA_SYNTHETIC_DOCTOR_KEY=synthetic-doctor-value\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/v1/embeddings",
            post(|headers: axum::http::HeaderMap| async move {
                let status = if headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    == Some("Bearer synthetic-doctor-value")
                {
                    axum::http::StatusCode::OK
                } else {
                    axum::http::StatusCode::UNAUTHORIZED
                };
                (
                    status,
                    Json(serde_json::json!({"data":[{"index":0,"embedding":[0.25,0.5,0.75]}]})),
                )
            }),
        );
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let mut config = Config {
            data_dir: directory.path().join("absent"),
            ..Default::default()
        };
        config.embedding.base_url = format!("http://{address}/v1");
        config.embedding.dimension = 3;
        config.embedding.api_key_env = Some("CORTANA_SYNTHETIC_DOCTOR_KEY".into());
        config.runtime.env_file = Some(secret_path);
        let report = report_for(&config).await;
        let _ = stop.send(());
        server.await.unwrap();
        assert!(
            report.checks.iter().any(
                |check| check.code == "embedding_healthy" && check.state == DoctorState::Passed
            )
        );
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("synthetic-doctor-value")
        );
        assert!(!config.data_dir.exists());
    }

    #[tokio::test]
    async fn doctor_redacts_invalid_private_environment_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("private-environment-name.env");
        std::fs::write(&path, vec![b'x'; MAX_CONFIG_BYTES as usize + 1]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut config = Config::default();
        config.runtime.env_file = Some(path);
        let report = report_for(&config).await;
        assert_eq!(report.checks[0].code, "environment_invalid");
        assert_eq!(report.checks[0].state, DoctorState::Failed);
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("private-environment-name")
        );
    }
}
