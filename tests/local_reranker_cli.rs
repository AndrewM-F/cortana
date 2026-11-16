use std::time::Duration;

use assert_cmd::Command;
use cortana::config::{Config, LocalRerankerConfig};
use tempfile::tempdir;

fn configured(endpoint: &str, directory: &std::path::Path) -> Config {
    let mut config = Config {
        data_dir: directory.join("data"),
        ..Default::default()
    };
    config.query.local_reranker = Some(LocalRerankerConfig {
        endpoint: endpoint.into(),
        model: "synthetic/reranker".into(),
        revision: "1".repeat(40),
        api_key_env: "CORTANA_TEST_RERANKER_CREDENTIAL".into(),
        request_timeout_seconds: 2,
    });
    config
}

#[test]
fn server_rejects_a_missing_reranker_credential_before_listening() {
    let directory = tempdir().unwrap();
    let config = configured("http://127.0.0.1:1/v1/rerank", directory.path());
    let path = directory.path().join("config.toml");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .args(["--offline", "--config"])
        .arg(path)
        .args(["serve", "--no-web", "--address", "127.0.0.1:0"])
        .env_remove("CORTANA_DESKTOP_PROCESS_GROUP")
        .env_remove("CORTANA_TEST_RERANKER_CREDENTIAL")
        .timeout(Duration::from_secs(5))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("reranker credential reference"));
}

#[test]
fn server_rejects_a_remote_reranker_without_disclosing_its_credential() {
    let directory = tempdir().unwrap();
    let config = configured("https://example.invalid/v1/rerank", directory.path());
    let path = directory.path().join("config.toml");
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let token = "t".repeat(48);
    let output = Command::cargo_bin("cortana")
        .unwrap()
        .args(["--offline", "--config"])
        .arg(path)
        .args(["serve", "--no-web", "--address", "127.0.0.1:0"])
        .env_remove("CORTANA_DESKTOP_PROCESS_GROUP")
        .env("CORTANA_TEST_RERANKER_CREDENTIAL", &token)
        .timeout(Duration::from_secs(5))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("loopback endpoint"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(&token));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(&token));
}

#[test]
fn mcp_validates_the_reranker_profile_before_starting_stdio() {
    for (endpoint, credential, error) in [
        (
            "http://127.0.0.1:1/v1/rerank",
            None,
            "reranker credential reference",
        ),
        (
            "https://example.invalid/v1/rerank",
            Some("t".repeat(48)),
            "loopback endpoint",
        ),
    ] {
        let directory = tempdir().unwrap();
        let config = configured(endpoint, directory.path());
        let path = directory.path().join("config.toml");
        std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
        let mut command = Command::cargo_bin("cortana").unwrap();
        command
            .args(["--offline", "--config"])
            .arg(path)
            .arg("mcp")
            .env_remove("CORTANA_DESKTOP_PROCESS_GROUP")
            .env_remove("CORTANA_TEST_RERANKER_CREDENTIAL")
            .timeout(Duration::from_secs(5));
        if let Some(token) = &credential {
            command.env("CORTANA_TEST_RERANKER_CREDENTIAL", token);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(error),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if let Some(token) = credential {
            assert!(!String::from_utf8_lossy(&output.stderr).contains(&token));
            assert!(!String::from_utf8_lossy(&output.stdout).contains(&token));
        }
    }
}
