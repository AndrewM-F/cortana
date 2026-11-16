use assert_cmd::Command;
use serde_json::Value;
use tempfile::tempdir;

#[test]
fn hardware_json_needs_no_configuration_and_writes_no_store() {
    let directory = tempdir().unwrap();
    let config = directory.path().join("missing.toml");
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["hardware", "--json"])
        .env("XDG_DATA_HOME", directory.path().join("data"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["contract_version"], "cortana.hardware.v1");
    assert_eq!(report["os"], std::env::consts::OS);
    assert_eq!(report["arch"], std::env::consts::ARCH);
    assert!(report["cpu"]["logical_cores"].as_u64().unwrap() > 0);
    assert!(
        report["backends"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["name"] == "cpu" && b["availability"] == "available")
    );
    assert!(!config.exists());
    assert!(!directory.path().join("data").exists());
}

#[test]
fn hardware_text_uses_plain_values_instead_of_rust_debug_wrappers() {
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .arg("hardware")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("RAM:"));
    assert!(!text.contains("Some("));
    assert!(text.contains("cpu: available"));
}

#[test]
fn hardware_probes_the_requested_data_volume_without_creating_it() {
    let directory = tempdir().unwrap();
    let data = directory.path().join("uninitialized-store");
    let config = directory.path().join("missing.toml");
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["hardware", "--json", "--data-dir"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["disk_available_bytes"].as_u64().is_some());
    assert!(!data.exists());
    assert!(!config.exists());
}
