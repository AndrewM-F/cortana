use assert_cmd::Command;
use serde_json::Value;
use tempfile::tempdir;

#[test]
fn json_doctor_reports_generation_mismatch_without_exposing_or_changing_the_fingerprint() {
    let directory = tempdir().unwrap();
    let mut config = cortana::config::Config {
        data_dir: directory.path().join("data"),
        sources: Vec::new(),
        ..Default::default()
    };
    config.embedding.dimension = 16;
    config.embedding.model = "synthetic-current-alias".into();
    config.embedding.base_url = "https://synthetic.invalid/v1".into();
    config.embedding.service.managed = Some(serde_json::from_value(serde_json::json!({
        "selection":{"catalog_digest":"a".repeat(64),"model_id":"Synthetic/Embed","quantization":"fp32","runtime":"sentence-transformers","backend":"cpu","task":"embed","context_tokens":32},
        "environment":"b".repeat(64),"adapter_sha256":"c".repeat(64)
    })).unwrap());
    let store = cortana::store::Store::open(&config.database_path()).unwrap();
    let original = "openai:synthetic:private-legacy-generation-marker:16";
    store.ensure_fingerprint(original).unwrap();
    let path = directory.path().join("config.toml");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(path)
        .args(["doctor", "--json"])
        .timeout(std::time::Duration::from_secs(10))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["store"]["embedding_generation"], "mismatch");
    assert_eq!(report["runtimes"][0]["role"], "embedding");
    assert_eq!(report["runtimes"][0]["code"], "runtime_environment_missing");
    assert_eq!(report["runtimes"][0]["state"], "failed");
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["code"] == "embedding_generation_mismatch"
                && check["state"] == "failed")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-legacy-generation-marker"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-legacy-generation-marker"));
    assert_eq!(
        store.stats().unwrap().embedding_fingerprint.as_deref(),
        Some(original)
    );
}

#[test]
fn json_doctor_reports_missing_config_without_initializing_anything() {
    let directory = tempdir().unwrap();
    let config = directory.path().join("private-config-location.toml");
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["doctor", "--json"])
        .env("XDG_DATA_HOME", directory.path().join("data"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["contract_version"], "cortana.doctor.v1");
    assert_eq!(report["checks"][0]["code"], "config_missing");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-config-location"));
    assert!(!directory.path().join("data").exists());
    assert!(!config.exists());
}

#[test]
fn json_doctor_redacts_invalid_configuration_errors() {
    let directory = tempdir().unwrap();
    let config = directory.path().join("config.toml");
    std::fs::write(&config, "synthetic_private_marker = [\n").unwrap();
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["checks"][0]["code"], "config_invalid");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic_private_marker"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("synthetic_private_marker"));
}

#[test]
fn json_doctor_does_not_create_a_missing_database_for_valid_configuration() {
    let directory = tempdir().unwrap();
    let data = directory.path().join("uninitialized-data");
    let config_path = directory.path().join("config.toml");
    let mut config = cortana::config::Config {
        data_dir: data.clone(),
        ..Default::default()
    };
    config.embedding.base_url = "https://synthetic.invalid/v1".into();
    std::fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(config_path)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["code"] == "store_missing")
    );
    assert_eq!(report["store"]["full_integrity"], "not_checked");
    let services = report["services"].as_array().unwrap();
    assert_eq!(
        services.len(),
        1,
        "a remote embedding provider needs no local model job"
    );
    assert_eq!(services[0]["name"], "server");
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["code"] == "source_validation_not_required"
                && check["state"] == "passed")
    );
    assert!(!data.exists());
}
