#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    )
))]
mod supported_host {
    use assert_cmd::Command;
    use serde_json::Value;
    use std::path::Path;
    use tempfile::tempdir;

    fn invoke(config: &Path, action: &str, data: &Path, extra: &[&str]) -> std::process::Output {
        Command::cargo_bin("cortana")
            .unwrap()
            .arg("--config")
            .arg(config)
            .args(["runtime", action, "--data-dir"])
            .arg(data)
            .args(extra)
            .env("PATH", "")
            .output()
            .unwrap()
    }

    fn plan(config: &Path, data: &Path) -> Value {
        let output = invoke(config, "bootstrap-plan", data, &[]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[test]
    fn environment_inventory_needs_no_bootstrap_configuration_or_existing_data_directory() {
        let parent = tempdir().unwrap();
        let root = parent.path().canonicalize().unwrap();
        let data = root.join("uncreated");
        let output = invoke(&root.join("missing.toml"), "environment-list", &data, &[]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let inventory: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(inventory["kind"], "inventory");
        assert_eq!(inventory["environments"], serde_json::json!([]));
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn bootstrap_plan_needs_neither_python_nor_configuration_and_writes_nothing() {
        let directory = tempdir().unwrap();
        let config = directory.path().join("invalid.toml");
        std::fs::write(&config, "this is deliberately invalid TOML [").unwrap();
        let data = directory
            .path()
            .canonicalize()
            .unwrap()
            .join("uncreated-data");
        let result = plan(&config, &data);
        assert_eq!(result["contract_version"], "cortana.runtime-bootstrap.v1");
        assert_eq!(result["kind"], "plan");
        assert_eq!(result["operation"], "install");
        assert_eq!(result["data_directory_must_exist_before_install"], true);
        assert_eq!(result["os"], std::env::consts::OS);
        assert_eq!(result["architecture"], std::env::consts::ARCH);
        assert_eq!(result["python_version"], "3.11.18");
        assert!(result["archive_download_bytes"].as_u64().unwrap() > 0);
        assert_eq!(result["archives"].as_array().unwrap().len(), 1);
        let digest = result["plan_digest"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!data.exists());
    }

    #[test]
    fn bootstrap_status_is_read_only_and_refuses_unowned_installations() {
        let directory = tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let config = root.join("missing.toml");
        let data = root.join("uncreated-data");
        let output = invoke(&config, "bootstrap-status", &data, &[]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let status: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(status["kind"], "status");
        assert_eq!(status["state"], "not_installed");
        assert!(status["python"].is_null());
        assert!(!data.exists());
        let identity = plan(&config, &data);
        let unowned = data
            .join("runtimes")
            .join(identity["package_id"].as_str().unwrap())
            .join(identity["version"].as_str().unwrap());
        std::fs::create_dir_all(&unowned).unwrap();
        let output = invoke(&config, "bootstrap-status", &data, &[]);
        assert!(!output.status.success());
        assert!(unowned.exists());
    }

    #[test]
    fn bootstrap_install_observes_a_private_cancellation_marker_before_reading_archives() {
        let directory = tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        let config = data.join("missing.toml");
        let plan = plan(&config, &data);
        let marker = data.join(format!(".bootstrap-cancel-{}", "a".repeat(32)));
        std::fs::write(&marker, []).unwrap();
        let output = invoke(
            &config,
            "bootstrap-install",
            &data,
            &[
                "--archive",
                "missing-archive",
                "--accept-plan",
                plan["plan_digest"].as_str().unwrap(),
                "--cancel-file",
                marker.to_str().unwrap(),
            ],
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("cancelled before verification"));
        assert!(!data.join("runtimes").exists());
        assert!(marker.exists());
    }

    #[test]
    fn environment_planning_requires_verified_bootstrap_without_creating_paths() {
        let directory = tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let data = root.join("uncreated-data");
        let resources = root.join("uncreated-resources");
        let output = invoke(
            &root.join("missing.toml"),
            "environment-plan",
            &data,
            &[
                "--resources",
                resources.to_str().unwrap(),
                "--backend",
                "cpu",
            ],
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("runtime_bootstrap_required"));
        assert!(!data.exists());
        assert!(!resources.exists());
    }

    #[test]
    fn bootstrap_approval_is_stable_and_binds_the_destination() {
        let directory = tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let config = root.join("missing.toml");
        let first = plan(&config, &root.join("first"));
        let same = plan(&config, &root.join("first"));
        let other = plan(&config, &root.join("other"));
        assert_eq!(first, same);
        assert_ne!(first["plan_digest"], other["plan_digest"]);
        assert!(!root.join("first").exists());
        assert!(!root.join("other").exists());
    }

    #[test]
    fn bootstrap_install_approval_cannot_authorize_uninstall() {
        let directory = tempdir().unwrap();
        let data = directory.path().canonicalize().unwrap();
        let config = data.join("missing.toml");
        let install = plan(&config, &data);
        let output = invoke(
            &config,
            "bootstrap-uninstall",
            &data,
            &["--accept-plan", install["plan_digest"].as_str().unwrap()],
        );
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("runtime_bootstrap_approval_required")
        );
        let output = invoke(
            &config,
            "bootstrap-plan",
            &data,
            &["--operation", "uninstall"],
        );
        assert!(output.status.success());
        let removal: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(removal["operation"], "uninstall");
        assert_ne!(removal["plan_digest"], install["plan_digest"]);
        let output = invoke(
            &config,
            "bootstrap-uninstall",
            &data,
            &["--accept-plan", removal["plan_digest"].as_str().unwrap()],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!data.join("runtimes").exists());
    }

    #[test]
    fn stale_bootstrap_approval_refuses_install_and_uninstall_before_file_access() {
        let directory = tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let config = root.join("missing.toml");
        let data = root.join("uncreated-data");
        let rejected = "0".repeat(64);
        for (action, arguments) in [
            (
                "bootstrap-install",
                vec![
                    "--accept-plan",
                    rejected.as_str(),
                    "--archive",
                    "missing.tar.gz",
                ],
            ),
            (
                "bootstrap-uninstall",
                vec!["--accept-plan", rejected.as_str()],
            ),
        ] {
            let output = invoke(&config, action, &data, &arguments);
            assert!(!output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("runtime_bootstrap_approval_required")
            );
            assert!(!data.exists());
        }
    }

    #[test]
    fn bootstrap_approval_cannot_be_reused_for_another_destination() {
        let directory = tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let config = root.join("missing.toml");
        let result = plan(&config, &root.join("first"));
        let digest = result["plan_digest"].as_str().unwrap();
        let output = invoke(
            &config,
            "bootstrap-install",
            &root.join("other"),
            &["--accept-plan", digest, "--archive", "missing.tar.gz"],
        );
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("runtime_bootstrap_approval_required")
        );
        assert!(!root.join("other").exists());
    }

    #[test]
    fn approved_bootstrap_rejects_missing_archive_and_preserves_other_data() {
        let directory = tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let config = root.join("missing.toml");
        std::fs::write(root.join("keep.txt"), "synthetic unrelated data").unwrap();
        let result = plan(&config, &root);
        let digest = result["plan_digest"].as_str().unwrap();
        let output = invoke(
            &config,
            "bootstrap-install",
            &root,
            &["--accept-plan", digest, "--archive", "missing.tar.gz"],
        );
        assert!(!output.status.success());
        assert_eq!(
            std::fs::read_to_string(root.join("keep.txt")).unwrap(),
            "synthetic unrelated data"
        );
        assert!(!root.join("runtimes").exists());
    }

    #[test]
    fn bootstrap_plan_rejects_relative_or_parent_traversing_destinations() {
        let directory = tempdir().unwrap();
        let config = directory.path().join("missing.toml");
        for path in [
            std::path::PathBuf::from("relative"),
            directory.path().join("child/../other"),
        ] {
            let output = invoke(&config, "bootstrap-plan", &path, &[]);
            assert!(!output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("runtime_bootstrap_destination_invalid")
            );
        }
    }
    #[test]
    fn environment_install_requires_managed_bootstrap_before_creating_paths() {
        let temp = tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let data = root.join("data");
        let resources = root.join("resources");
        let output = invoke(
            &root.join("invalid.toml"),
            "environment-install",
            &data,
            &[
                "--resources",
                resources.to_str().unwrap(),
                "--accept-plan",
                &"0".repeat(64),
            ],
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("runtime_bootstrap_required"));
        assert!(!data.exists());
        assert!(!resources.exists());
    }
}

#[cfg(not(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    )
)))]
#[test]
fn unsupported_bootstrap_host_refuses_without_configuration_or_writes() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let data = root.join("uncreated-data");
    let output = assert_cmd::Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(root.join("missing.toml"))
        .args(["runtime", "bootstrap-plan", "--data-dir"])
        .arg(&data)
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("runtime_bootstrap_plan_unavailable")
            || error.contains("runtime_bootstrap_platform_unsupported")
    );
    assert!(output.stdout.is_empty());
    assert!(!data.exists());
}
