use super::{DoctorCheck, DoctorState};
use crate::{
    config::Config,
    supervisor::{self, RuntimeStatus},
};
use cortana_core::runtime_environment::VerifiedModelEnvironment;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct DoctorRuntimeCheck {
    pub role: &'static str,
    pub code: &'static str,
    pub state: DoctorState,
}

pub(super) async fn inspect(config: &Config) -> (DoctorCheck, Vec<DoctorRuntimeCheck>) {
    inspect_with_probe(config, supervisor::check_local_embedding(config)).await
}

async fn inspect_with_probe(
    config: &Config,
    embedding_probe: impl std::future::Future<Output = Option<bool>>,
) -> (DoctorCheck, Vec<DoctorRuntimeCheck>) {
    tokio::pin!(embedding_probe);
    let path = supervisor::status_path(&config.data_dir);
    let status = tokio::task::spawn_blocking(move || supervisor::read_status(&path)).await;
    let mut selections = vec![(
        "embedding",
        config.embedding.service.managed.as_ref(),
        config.embedding.model.as_str(),
        config.embedding.base_url.as_str(),
    )];
    if config.query.local_reranker.is_some()
        || config.runtime.supervision.reranker.managed.is_some()
    {
        let profile = config.query.local_reranker.as_ref();
        selections.push((
            "reranker",
            config.runtime.supervision.reranker.managed.as_ref(),
            profile.map_or("", |p| p.model.as_str()),
            profile.map_or("", |p| p.endpoint.as_str()),
        ));
    }
    let mut roles = Vec::with_capacity(selections.len());
    for (role, managed, alias, endpoint) in selections {
        let check = async {
            let Some(managed) = managed else {
                return check("runtime_not_managed", DoctorState::NotChecked);
            };
            let Ok(binding) = supervisor::managed_binding_digest(managed, alias, endpoint) else {
                return check("runtime_config_invalid", DoctorState::Failed);
            };
            let _worker = if managed.native.is_some() {
                #[cfg(any(unix, windows))]
                {
                    match supervisor::open_native_worker(managed, &config.data_dir).await {
                        Ok(Some((lease, _))) => supervisor::WorkerLease::Native(lease),
                        Ok(None) => {
                            return check(
                                "runtime_native_installation_missing",
                                DoctorState::Failed,
                            );
                        }
                        Err(_) => {
                            return check(
                                "runtime_native_installation_unverified",
                                DoctorState::NotChecked,
                            );
                        }
                    }
                }
                #[cfg(not(any(unix, windows)))]
                return check("runtime_engine_unavailable", DoctorState::NotChecked);
            } else {
                if managed.selection.runtime != "sentence-transformers" {
                    return check("runtime_engine_unavailable", DoctorState::NotChecked);
                }
                let Ok((backend, _)) = supervisor::managed_python_backend(
                    managed.selection.backend,
                    managed.device_index,
                ) else {
                    return check("runtime_backend_unavailable", DoctorState::NotChecked);
                };
                let (Some(environment), Some(adapter)) =
                    (managed.environment.clone(), managed.adapter_sha256.clone())
                else {
                    return check("runtime_config_invalid", DoctorState::Failed);
                };
                let data = config.data_dir.clone();
                let worker = tokio::task::spawn_blocking(move || {
                    match std::fs::symlink_metadata(
                        data.join("python-environments").join(&environment),
                    ) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            return Err(check("runtime_environment_missing", DoctorState::Failed));
                        }
                        _ => {}
                    }
                    VerifiedModelEnvironment::open(&data, &environment, backend, &adapter).map_err(
                        |_| check("runtime_environment_unverified", DoctorState::NotChecked),
                    )
                })
                .await;
                match worker {
                    Ok(Ok(worker)) => supervisor::WorkerLease::Python {
                        _environment: worker,
                    },
                    Ok(Err(check)) => return check,
                    Err(_) => {
                        return check("runtime_environment_unverified", DoctorState::NotChecked);
                    }
                }
            };
            let Ok(Ok(status)) = &status else {
                return check("runtime_status_unavailable", DoctorState::NotChecked);
            };
            let supervision = supervision_check(status, role, alias, &binding);
            if supervision.state != DoctorState::Passed {
                return supervision;
            }
            let healthy = if role == "embedding" {
                embedding_probe.as_mut().await
            } else {
                supervisor::check_local_reranker(config).await
            };
            match healthy {
                Some(true) => check("runtime_healthy", DoctorState::Passed),
                Some(false) => check("runtime_probe_failed", DoctorState::Failed),
                None => check("runtime_probe_not_checked", DoctorState::NotChecked),
            }
        }
        .await;
        roles.push(DoctorRuntimeCheck {
            role,
            code: check.code,
            state: check.state,
        });
    }
    let aggregate = if roles.iter().all(|role| role.state == DoctorState::Passed) {
        check("managed_runtime_healthy", DoctorState::Passed)
    } else if roles.iter().any(|role| role.state == DoctorState::Failed) {
        check("managed_runtime_failed", DoctorState::Failed)
    } else {
        check("managed_runtime_not_checked", DoctorState::NotChecked)
    };
    (aggregate, roles)
}

fn check(code: &'static str, state: DoctorState) -> DoctorCheck {
    DoctorCheck { code, state }
}

fn supervision_check(
    status: &RuntimeStatus,
    role: &str,
    alias: &str,
    binding: &str,
) -> DoctorCheck {
    let mut children = status.children.iter().filter(|child| child.name == role);
    let Some(child) = children.next() else {
        return DoctorCheck {
            code: "runtime_child_missing",
            state: DoctorState::Failed,
        };
    };
    let (code, state) = if children.next().is_some() {
        ("runtime_status_ambiguous", DoctorState::NotChecked)
    } else if !matches!(
        child.state.as_str(),
        "running" | "starting" | "stopped" | "restarting"
    ) {
        ("runtime_status_unavailable", DoctorState::NotChecked)
    } else if child.state != "running" {
        ("runtime_child_not_running", DoctorState::Failed)
    } else if !child.pid.is_some_and(|pid| pid > 0) {
        ("runtime_status_unavailable", DoctorState::NotChecked)
    } else if child.readiness_basis
        != if role == "embedding" {
            "vector_probe"
        } else {
            "score_probe"
        }
    {
        ("runtime_readiness_unverified", DoctorState::NotChecked)
    } else {
        if child.runtime_binding.as_deref() != Some(binding) {
            return check("runtime_binding_unverified", DoctorState::NotChecked);
        }
        match child.model_alias.as_deref() {
            None => ("runtime_identity_unrecorded", DoctorState::NotChecked),
            Some(current) if current != alias => ("runtime_identity_mismatch", DoctorState::Failed),
            Some(_) => ("runtime_supervision_verified", DoctorState::Passed),
        }
    };
    DoctorCheck { code, state }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervisor::RuntimeChildStatus;

    struct FixtureListener {
        socket: Option<tokio::net::TcpListener>,
        closed: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl FixtureListener {
        async fn bind() -> (
            Self,
            std::net::SocketAddr,
            tokio::sync::oneshot::Receiver<()>,
        ) {
            let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = socket.local_addr().unwrap();
            let (closed, observed) = tokio::sync::oneshot::channel();
            (
                Self {
                    socket: Some(socket),
                    closed: Some(closed),
                },
                address,
                observed,
            )
        }
    }

    impl axum::serve::Listener for FixtureListener {
        type Io = tokio::net::TcpStream;
        type Addr = std::net::SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            axum::serve::Listener::accept(self.socket.as_mut().unwrap()).await
        }

        fn local_addr(&self) -> std::io::Result<Self::Addr> {
            self.socket.as_ref().unwrap().local_addr()
        }
    }

    impl Drop for FixtureListener {
        fn drop(&mut self) {
            // Observe this fixture's socket closing, not whether a later listener reused its port.
            drop(self.socket.take());
            let _ = self.closed.take().unwrap().send(());
        }
    }

    fn config(data: &std::path::Path) -> crate::config::Config {
        let mut config = crate::config::Config {
            data_dir: data.to_path_buf(),
            ..Default::default()
        };
        config.embedding.model = format!("cortana-managed/{}", "a".repeat(64));
        config.embedding.service.managed = Some(serde_json::from_value(serde_json::json!({
            "selection":{"catalog_digest":"a".repeat(64),"model_id":"synthetic/model","quantization":"fp32","runtime":"sentence-transformers","backend":"cpu","task":"embed","context_tokens":2048},
            "environment":"b".repeat(64),"adapter_sha256":"c".repeat(64)
        })).unwrap());
        config
    }

    #[tokio::test]
    async fn runtime_inspection_never_initializes_missing_storage_or_passes_unmanaged_models() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("absent");
        let mut config = config(&missing);
        let (check, roles) = inspect_with_probe(&config, async { None }).await;
        assert_ne!(check.state, DoctorState::Passed);
        assert_eq!(roles[0].code, "runtime_environment_missing");
        assert_eq!(roles[0].state, DoctorState::Failed);
        assert!(!missing.exists());
        config.embedding.service.managed = None;
        let (check, roles) = inspect_with_probe(&config, async { None }).await;
        assert_ne!(check.state, DoctorState::Passed);
        assert_eq!(roles[0].code, "runtime_not_managed");
        assert!(!missing.exists());
    }

    fn installed_fixture() -> (tempfile::TempDir, Config, std::path::PathBuf, RuntimeStatus) {
        let directory = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let mut config = config(directory.path());
        let managed = config.embedding.service.managed.as_mut().unwrap();
        let adapter = b"synthetic non-executable adapter";
        managed.adapter_sha256 = Some(cortana_core::util::sha256_hex(adapter));
        let environment = directory
            .path()
            .join("python-environments")
            .join(managed.environment.as_deref().unwrap());
        let relative = if cfg!(windows) {
            "environment/Scripts/python.exe"
        } else {
            "environment/bin/python"
        };
        let program = environment.join(relative);
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(program, b"synthetic non-executable interpreter").unwrap();
        std::fs::write(directory.path().join(".cortana-python-runtime.lock"), b"0").unwrap();
        std::fs::write(environment.join("adapter.pyz"), adapter).unwrap();
        std::fs::write(environment.join(".cortana-runtime.json"), serde_json::to_vec(&serde_json::json!({
            "contract_version":"cortana.python-runtime-install.v2", "installation_id":"d".repeat(32),
            "plan_digest":managed.environment, "python":relative, "adapter":"adapter.pyz", "backend":"cpu", "adapter_sha256":managed.adapter_sha256
        })).unwrap()).unwrap();
        let child = RuntimeChildStatus {
            name: "embedding".into(),
            model_alias: Some(config.embedding.model.clone()),
            runtime_binding: Some(
                supervisor::managed_binding_digest(
                    managed,
                    &config.embedding.model,
                    &config.embedding.base_url,
                )
                .unwrap(),
            ),
            state: "running".into(),
            pid: Some(42),
            readiness_basis: "vector_probe".into(),
            ..RuntimeChildStatus::default()
        };
        let status = RuntimeStatus {
            updated_at_unix_seconds: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            children: vec![child],
        };
        let path = supervisor::status_path(directory.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&status).unwrap()).unwrap();
        (directory, config, path, status)
    }

    #[tokio::test]
    async fn runtime_health_requires_owned_files_current_binding_and_a_successful_probe() {
        let (directory, mut config, path, mut status) = installed_fixture();
        let before = std::fs::read(&path).unwrap();
        let (check, roles) = inspect_with_probe(&config, async { Some(true) }).await;
        assert_eq!(check.state, DoctorState::Passed);
        assert_eq!(roles[0].code, "runtime_healthy");
        let environment = directory.path().join("python-environments").join(
            config
                .embedding
                .service
                .managed
                .as_ref()
                .unwrap()
                .environment
                .as_deref()
                .unwrap(),
        );
        assert!(!environment.join("cache").exists());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let (check, roles) = inspect_with_probe(&config, async { Some(false) }).await;
        assert_eq!(check.state, DoctorState::Failed);
        assert_eq!(roles[0].code, "runtime_probe_failed");
        config
            .embedding
            .service
            .managed
            .as_mut()
            .unwrap()
            .selection
            .context_tokens -= 1;
        assert_eq!(
            inspect_with_probe(&config, async { Some(true) }).await.1[0].code,
            "runtime_binding_unverified"
        );
        config
            .embedding
            .service
            .managed
            .as_mut()
            .unwrap()
            .selection
            .context_tokens += 1;
        status.children[0].runtime_binding = None;
        std::fs::write(&path, serde_json::to_vec(&status).unwrap()).unwrap();
        assert_ne!(
            inspect_with_probe(&config, async { Some(true) })
                .await
                .0
                .state,
            DoctorState::Passed
        );
        std::fs::write(&path, before).unwrap();
        std::fs::write(
            environment.join("adapter.pyz"),
            b"tampered synthetic adapter",
        )
        .unwrap();
        assert_eq!(
            inspect_with_probe(&config, async { Some(true) }).await.1[0].code,
            "runtime_environment_unverified"
        );
        assert!(!environment.join("cache").exists());
        assert!(!config.database_path().exists());
    }

    #[tokio::test]
    async fn managed_embedding_probe_waits_for_verified_ownership_and_running_binding() {
        use axum::{Json, Router, http::HeaderMap, routing::post};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let proof = tempfile::Builder::new()
            .prefix("cortana-doctor-embedding-order-")
            .tempdir()
            .unwrap();
        let ledger = proof.path().join("listener.json");
        std::fs::write(
            &ledger,
            br#"{"owner":"Doctor embedding ordering regression","state":"planned"}"#,
        )
        .unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let credentials = Arc::new(AtomicUsize::new(0));
        let recorded = requests.clone();
        let disclosed = credentials.clone();
        let app = Router::new().route(
            "/v1/embeddings",
            post(move |headers: HeaderMap| {
                let recorded = recorded.clone();
                let disclosed = disclosed.clone();
                async move {
                    recorded.fetch_add(1, Ordering::SeqCst);
                    if headers.contains_key("authorization") {
                        disclosed.fetch_add(1, Ordering::SeqCst);
                    }
                    Json(serde_json::json!({"data":[{"index":0,"embedding":[0.25,0.5,0.75]}]}))
                }
            }),
        );
        let (listener, address, mut listener_closed) = FixtureListener::bind().await;
        std::fs::write(&ledger, serde_json::to_vec(&serde_json::json!({"owner":"Doctor embedding ordering regression","state":"listening","address":address.to_string()})).unwrap()).unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let (directory, mut config, path, mut status) = installed_fixture();
        config.sources.clear();
        config.embedding.base_url = format!("http://{address}/v1");
        config.embedding.dimension = 3;
        config.embedding.api_key_env = Some("CORTANA_SYNTHETIC_DOCTOR_ORDER_KEY".into());
        config.desktop.secret_storage = "file".into();
        let secret_path = directory.path().join("synthetic-order.env");
        std::fs::write(
            &secret_path,
            format!("CORTANA_SYNTHETIC_DOCTOR_ORDER_KEY={}\n", "x".repeat(43)),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        config.runtime.env_file = Some(secret_path);
        let binding = supervisor::managed_binding_digest(
            config.embedding.service.managed.as_ref().unwrap(),
            &config.embedding.model,
            &config.embedding.base_url,
        )
        .unwrap();
        let config_path = directory.path().join("config.toml");
        std::fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
        let mut codes = Vec::new();
        for stopped in [true, false] {
            status.children[0].state = if stopped { "stopped" } else { "running" }.into();
            status.children[0].runtime_binding = stopped.then(|| binding.clone());
            std::fs::write(&path, serde_json::to_vec(&status).unwrap()).unwrap();
            let report = super::super::inspect(&config_path).await;
            codes.push(report.runtimes[0].code);
        }
        let rejected_requests = requests.load(Ordering::SeqCst);
        let rejected_credentials = credentials.load(Ordering::SeqCst);
        status.children[0].state = "running".into();
        status.children[0].runtime_binding = Some(binding);
        std::fs::write(&path, serde_json::to_vec(&status).unwrap()).unwrap();
        let healthy = super::super::inspect(&config_path).await;
        let _ = stop.send(());
        server.await.unwrap();
        assert!(
            listener_closed.try_recv().is_ok(),
            "fixture socket must close"
        );
        std::fs::write(&ledger, br#"{"owner":"Doctor embedding ordering regression","state":"stopped_joined_port_closed"}"#).unwrap();
        assert_eq!(
            codes,
            ["runtime_child_not_running", "runtime_binding_unverified"]
        );
        assert_eq!(
            rejected_requests, 0,
            "unverified runtime must receive no probe"
        );
        assert_eq!(
            rejected_credentials, 0,
            "unverified runtime must receive no credential"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(credentials.load(Ordering::SeqCst), 1);
        assert_eq!(healthy.runtimes[0].code, "runtime_healthy");
        assert!(
            healthy.checks.iter().any(
                |check| check.code == "embedding_healthy" && check.state == DoctorState::Passed
            )
        );
    }

    #[tokio::test]
    async fn doctor_requires_an_authenticated_matching_reranker_score() {
        use axum::{Json, Router, http::HeaderMap, routing::post};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let proof = tempfile::Builder::new()
            .prefix("cortana-doctor-rerank-proof-")
            .tempdir()
            .unwrap()
            .keep();
        let ledger = proof.join("listener.json");
        std::fs::write(
            &ledger,
            br#"{"owner":"Doctor rerank regression","state":"planned"}"#,
        )
        .unwrap();
        let (directory, mut config, path, mut status) = installed_fixture();
        let matching = Arc::new(AtomicBool::new(false));
        let selected = matching.clone();
        let alias = format!("cortana-managed/{}", "e".repeat(64));
        let response_alias = alias.clone();
        let app = Router::new().route("/v1/rerank", post(move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
            let selected = selected.clone(); let alias = response_alias.clone();
            async move {
                assert_eq!(headers.get("authorization").unwrap(), format!("Bearer {}", "x".repeat(43)).as_str());
                assert_eq!(body["model"], alias);
                Json(serde_json::json!({"model":if selected.load(Ordering::SeqCst) { alias } else { "wrong-model".into() }, "results":[{"index":0,"relevance_score":0.5}]}))
            }
        }));
        let (listener, address, mut listener_closed) = FixtureListener::bind().await;
        std::fs::write(&ledger, serde_json::to_vec(&serde_json::json!({"owner":"Doctor rerank regression","state":"listening","address":address.to_string()})).unwrap()).unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let mut managed = config.embedding.service.managed.as_ref().unwrap().clone();
        managed.selection.task = cortana_core::model_catalog::ModelTask::Rerank;
        let endpoint = format!("http://{address}/v1/rerank");
        let binding = supervisor::managed_binding_digest(&managed, &alias, &endpoint).unwrap();
        config.runtime.supervision.reranker.managed = Some(managed);
        config.environment.insert(
            "CORTANA_SYNTHETIC_DOCTOR_RERANK_TOKEN".into(),
            "x".repeat(43),
        );
        config.query.local_reranker = Some(cortana_core::config::LocalRerankerConfig {
            endpoint,
            model: alias.clone(),
            revision: "a".repeat(40),
            api_key_env: "CORTANA_SYNTHETIC_DOCTOR_RERANK_TOKEN".into(),
            request_timeout_seconds: 2,
        });
        status.children.push(RuntimeChildStatus {
            name: "reranker".into(),
            model_alias: Some(alias),
            runtime_binding: Some(binding),
            state: "running".into(),
            pid: Some(43),
            readiness_basis: "score_probe".into(),
            ..RuntimeChildStatus::default()
        });
        std::fs::write(&path, serde_json::to_vec(&status).unwrap()).unwrap();
        let wrong = inspect_with_probe(&config, async { Some(true) }).await;
        matching.store(true, Ordering::SeqCst);
        let healthy = inspect_with_probe(&config, async { Some(true) }).await;
        let _ = stop.send(());
        server.await.unwrap();
        assert!(
            listener_closed.try_recv().is_ok(),
            "fixture socket must close"
        );
        std::fs::write(
            &ledger,
            br#"{"owner":"Doctor rerank regression","state":"stopped_joined_port_closed"}"#,
        )
        .unwrap();
        assert_eq!(wrong.1[1].code, "runtime_probe_failed");
        assert_eq!(healthy.0.state, DoctorState::Passed);
        assert_eq!(healthy.1[1].code, "runtime_healthy");
        assert!(
            !directory
                .path()
                .join("python-environments")
                .join("b".repeat(64))
                .join("cache")
                .exists()
        );
    }

    #[test]
    fn runtime_supervision_requires_one_running_child_with_the_selected_identity() {
        let alias = format!("cortana-managed/{}", "a".repeat(64));
        let child = RuntimeChildStatus {
            name: "embedding".into(),
            model_alias: Some(alias.clone()),
            runtime_binding: Some("synthetic-binding".into()),
            state: "running".into(),
            pid: Some(42),
            readiness_basis: "vector_probe".into(),
            ..RuntimeChildStatus::default()
        };
        let mut status = RuntimeStatus {
            updated_at_unix_seconds: 1,
            children: vec![child.clone()],
        };
        assert_eq!(
            supervision_check(&status, "embedding", &alias, "synthetic-binding").state,
            DoctorState::Passed
        );
        status.children[0].model_alias = None;
        assert_eq!(
            supervision_check(&status, "embedding", &alias, "synthetic-binding").code,
            "runtime_identity_unrecorded"
        );
        status.children[0].model_alias = Some("old-model".into());
        assert_eq!(
            supervision_check(&status, "embedding", &alias, "synthetic-binding").code,
            "runtime_identity_mismatch"
        );
        for state in [
            "starting",
            "stopped",
            "restarting",
            "unavailable",
            "unknown",
            "unrecognized",
        ] {
            status.children[0] = child.clone();
            status.children[0].state = state.into();
            assert_ne!(
                supervision_check(&status, "embedding", &alias, "synthetic-binding").state,
                DoctorState::Passed
            );
        }
        status.children[0] = child.clone();
        for pid in [None, Some(0)] {
            status.children[0].pid = pid;
            assert_ne!(
                supervision_check(&status, "embedding", &alias, "synthetic-binding").state,
                DoctorState::Passed
            );
        }
        status.children = vec![child.clone(), child];
        assert_eq!(
            supervision_check(&status, "embedding", &alias, "synthetic-binding").code,
            "runtime_status_ambiguous"
        );
        status.children.clear();
        assert_eq!(
            supervision_check(&status, "embedding", &alias, "synthetic-binding").code,
            "runtime_child_missing"
        );
    }
}
