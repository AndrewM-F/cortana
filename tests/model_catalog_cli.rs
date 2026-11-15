use assert_cmd::Command;
use tempfile::tempdir;

#[test]
fn model_catalog_cli_fails_closed_before_loading_configuration() {
    let directory = tempdir().unwrap();
    let catalog = directory.path().join("catalog.json");
    std::fs::write(
        &catalog,
        include_str!("../packaging/models/catalog-v1.json"),
    )
    .unwrap();
    for action in ["list", "recommend"] {
        let output = Command::cargo_bin("cortana")
            .unwrap()
            .arg("--config")
            .arg(directory.path().join("missing.toml"))
            .arg("models")
            .arg("--catalog")
            .arg(&catalog)
            .arg(action)
            .env("XDG_DATA_HOME", directory.path().join("data"))
            .output()
            .unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("model_catalog_invalid"), "{error}");
        assert!(!directory.path().join("data").exists());
    }
}

#[test]
fn model_catalog_help_explains_signature_requirement() {
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .args(["models", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("signed"));
    assert!(help.contains("recommend"));
}

#[test]
fn license_acceptance_is_explicit_and_downloads_name_the_destination() {
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .args([
            "models",
            "--catalog",
            "unused.json",
            "accept-license",
            "example/model",
            "--data-dir",
            "/unused",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--accept"));
    for action in ["download", "status", "verify"] {
        let output = Command::cargo_bin("cortana")
            .unwrap()
            .args(["models", "--catalog", "unused.json", action, "--help"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{action}");
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(help.contains("--data-dir"), "{help}");
    }
}

#[test]
fn model_catalog_cli_does_not_trust_a_key_named_by_the_catalog() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("catalog.json");
    let catalog: serde_json::Value =
        serde_json::from_str(include_str!("../packaging/models/catalog-v1.json")).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "catalog": catalog, "key_id": "unknown-test-key", "signature": "invalid"
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .arg("models")
        .arg("--catalog")
        .arg(path)
        .arg("list")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("untrusted_key"));
    assert!(output.stdout.is_empty());
}
