use std::{
    collections::{BTreeMap, VecDeque},
    fs::OpenOptions,
    future::Future,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::{
    process::{Child, Command},
    sync::watch,
};

use crate::{config::Config, shutdown::ShutdownSignal};

const MAX_LOG_BYTES: usize = 8 * 1024;
const MAX_STATUS_FILE_BYTES: u64 = 64 * 1024;
const RESOURCE_SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
const HEALTH_SAMPLE_INTERVAL: Duration = Duration::from_secs(10);
const LIVENESS_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const TERMINATE_GRACE: Duration = Duration::from_secs(3);
const STABLE_UPTIME: Duration = Duration::from_secs(5 * 60);
const STATUS_STALE_AFTER_SECONDS: u64 = 30;
// Well inside the staleness bound, so one slow write cannot expire the status.
const STATUS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

pub(super) fn probe_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(super::embedding_probe_timeout())
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct RuntimeStatus {
    pub updated_at_unix_seconds: u64,
    pub children: Vec<RuntimeChildStatus>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RuntimeChildStatus {
    pub name: String,
    pub model_alias: Option<String>,
    pub runtime_binding: Option<String>,
    pub state: String,
    pub pid: Option<u32>,
    pub restarts: u32,
    pub restart_backoff_seconds: Option<u64>,
    pub last_exit_code: Option<i32>,
    pub rss_mb: Option<u64>,
    pub rss_state: String,
    pub rss_reason: Option<String>,
    pub committed_memory_mb: Option<u64>,
    pub committed_memory_state: String,
    pub committed_memory_reason: Option<String>,
    pub gpu_memory_mb: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub gpu_memory_state: String,
    pub gpu_memory_basis: Option<String>,
    pub gpu_memory_reason: Option<String>,
    pub memory_limit_enforcement: String,
    pub readiness_basis: String,
    pub last_error: Option<String>,
    pub log: String,
}

pub fn status_path(data_dir: &Path) -> PathBuf {
    data_dir.join("runtime").join("supervisor-status.json")
}

pub fn read_status(path: &Path) -> Result<RuntimeStatus> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RuntimeStatus::default());
        }
        Err(error) => return Err(error).context("read supervisor status metadata"),
    };
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "supervisor status must be a regular file"
    );
    anyhow::ensure!(
        metadata.len() <= MAX_STATUS_FILE_BYTES,
        "supervisor status file exceeds its size limit"
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).context("open supervisor status")?;
    let metadata = file
        .metadata()
        .context("inspect opened supervisor status")?;
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "supervisor status must be a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_STATUS_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("read supervisor status")?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_STATUS_FILE_BYTES,
        "supervisor status file exceeds its size limit"
    );
    let mut status: RuntimeStatus =
        serde_json::from_slice(&bytes).context("parse supervisor status")?;
    let now = unix_now();
    if status.updated_at_unix_seconds > now
        || now.saturating_sub(status.updated_at_unix_seconds) > STATUS_STALE_AFTER_SECONDS
    {
        for child in &mut status.children {
            child.state = "unknown".into();
            child.pid = None;
            child.restart_backoff_seconds = None;
            child.rss_mb = None;
            child.rss_state = "unknown".into();
            child.rss_reason = Some("supervisor status heartbeat is stale".into());
            child.gpu_memory_mb = None;
            child.cpu_percent = None;
            child.gpu_memory_state = "unknown".into();
            child.gpu_memory_basis = None;
            child.gpu_memory_reason = Some("supervisor status heartbeat is stale".into());
            child.committed_memory_mb = None;
            child.committed_memory_state = "unknown".into();
            child.committed_memory_reason = Some("supervisor status heartbeat is stale".into());
            child.last_error = Some("supervisor status heartbeat is stale".into());
        }
    }
    Ok(status)
}

#[derive(Clone)]
struct StatusStore {
    path: PathBuf,
    children: Arc<Mutex<BTreeMap<String, RuntimeChildStatus>>>,
}

impl StatusStore {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            children: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    fn update(&self, status: RuntimeChildStatus) {
        let Ok(mut children) = self.children.lock() else {
            return;
        };
        let mut status = status;
        if status.pid.is_some()
            && let Some(previous) = children.get(&status.name)
            && previous.pid == status.pid
        {
            status.rss_mb = status.rss_mb.or(previous.rss_mb);
            status.rss_state = if status.rss_state == "not_sampled" {
                previous.rss_state.clone()
            } else {
                status.rss_state.clone()
            };
            status.rss_reason = status.rss_reason.or_else(|| previous.rss_reason.clone());
            status.gpu_memory_mb = status.gpu_memory_mb.or(previous.gpu_memory_mb);
            status.cpu_percent = previous.cpu_percent;
            status.gpu_memory_state = if status.gpu_memory_state == "not_sampled" {
                previous.gpu_memory_state.clone()
            } else {
                status.gpu_memory_state.clone()
            };
            status.gpu_memory_basis = status
                .gpu_memory_basis
                .or_else(|| previous.gpu_memory_basis.clone());
            status.gpu_memory_reason = status
                .gpu_memory_reason
                .or_else(|| previous.gpu_memory_reason.clone());
            status.committed_memory_mb =
                status.committed_memory_mb.or(previous.committed_memory_mb);
            if status.committed_memory_state == "not_sampled" {
                status.committed_memory_state = previous.committed_memory_state.clone();
            }
            status.committed_memory_reason = status
                .committed_memory_reason
                .or_else(|| previous.committed_memory_reason.clone());
        }
        children.insert(status.name.clone(), status);
        let report = RuntimeStatus {
            updated_at_unix_seconds: unix_now(),
            children: children.values().cloned().collect(),
        };
        if let Err(error) = write_status(&self.path, &report) {
            tracing::warn!(%error, "could not persist supervised runtime status");
        }
    }

    fn update_resources(
        &self,
        name: &str,
        rss_mb: Option<u64>,
        gpu_memory_mb: Option<u64>,
        committed_memory_mb: Option<u64>,
        cpu_percent: Option<f64>,
    ) {
        let Ok(mut children) = self.children.lock() else {
            return;
        };
        let Some(child) = children.get_mut(name) else {
            return;
        };
        child.rss_mb = rss_mb;
        child.rss_state = if rss_mb.is_some() {
            "measured"
        } else {
            "unknown"
        }
        .into();
        child.rss_reason = rss_mb.is_none().then(|| rss_unknown_reason().into());
        child.gpu_memory_mb = gpu_memory_mb;
        child.cpu_percent = cpu_percent;
        child.gpu_memory_state = if gpu_memory_mb.is_some() {
            "measured"
        } else {
            "unknown"
        }
        .into();
        child.gpu_memory_basis = gpu_memory_mb.map(|_| gpu_memory_basis().into());
        child.gpu_memory_reason = gpu_memory_mb.is_none().then(|| gpu_unknown_reason().into());
        child.committed_memory_mb = committed_memory_mb;
        child.committed_memory_state = if committed_memory_mb.is_some() {
            "measured"
        } else {
            "unknown"
        }
        .into();
        child.committed_memory_reason = committed_memory_mb
            .is_none()
            .then(|| committed_memory_unknown_reason().into());
        let report = RuntimeStatus {
            updated_at_unix_seconds: unix_now(),
            children: children.values().cloned().collect(),
        };
        if let Err(error) = write_status(&self.path, &report) {
            tracing::warn!(%error, "could not persist supervised runtime resources");
        }
    }

    /// Re-publish the current states under a fresh timestamp. A child waiting
    /// out its backoff, still being verified, or given up on reports nothing
    /// new, and readers discard states whose timestamp has gone stale.
    fn heartbeat(&self) {
        let Ok(children) = self.children.lock() else {
            return;
        };
        if children.is_empty() {
            return;
        }
        let report = RuntimeStatus {
            updated_at_unix_seconds: unix_now(),
            children: children.values().cloned().collect(),
        };
        if let Err(error) = write_status(&self.path, &report) {
            tracing::warn!(%error, "could not refresh supervised runtime status");
        }
    }
}

fn write_status(path: &Path, status: &RuntimeStatus) -> Result<()> {
    let bytes = serde_json::to_vec(status).context("serialize supervisor status")?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_STATUS_FILE_BYTES,
        "supervisor status exceeds its size limit"
    );
    let parent = path
        .parent()
        .context("supervisor status path has no parent")?;
    std::fs::create_dir_all(parent).context("create supervisor status directory")?;
    let parent_metadata =
        std::fs::symlink_metadata(parent).context("inspect supervisor status directory")?;
    anyhow::ensure!(
        parent_metadata.is_dir() && !parent_metadata.file_type().is_symlink(),
        "supervisor status directory must be a real directory"
    );
    #[cfg(unix)]
    std::fs::set_permissions(parent, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .context("restrict supervisor status directory permissions")?;
    static TEMPORARY_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = TEMPORARY_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), sequence));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .context("create temporary supervisor status file")?;
    let published = file
        .write_all(&bytes)
        .context("write supervisor status")
        .and_then(|()| file.sync_all().context("sync supervisor status"))
        .and_then(|()| {
            drop(file);
            std::fs::rename(&temporary, path).context("publish supervisor status")
        });
    if published.is_err() {
        // Every update uses a new name, so a full disk would otherwise collect
        // one abandoned file per second.
        let _ = std::fs::remove_file(&temporary);
    }
    published
}

#[derive(Clone)]
enum Probe {
    Embedding(Box<Config>),
    Reranker(Box<Config>),
    Http(Option<reqwest::Url>),
}

impl Probe {
    fn readiness_basis(&self) -> &'static str {
        match self {
            Self::Embedding(_) => "vector_probe",
            Self::Reranker(_) => "score_probe",
            Self::Http(Some(_)) => "health_endpoint",
            // Without a configured health endpoint, reranker readiness means
            // only that its process stayed alive; no model readiness is implied.
            Self::Http(None) => "process_liveness",
        }
    }
}

#[derive(Clone)]
struct ChildSpec {
    name: &'static str,
    program: String,
    arguments: Vec<String>,
    environment: std::collections::HashMap<String, String>,
    startup_timeout: Duration,
    memory_limit_mb: u64,
    probe: Probe,
    managed: Option<super::managed::ManagedRequest>,
}

pub async fn run(config: &Config) -> Result<()> {
    let managed_embedding = config
        .embedding
        .service
        .managed
        .as_ref()
        .map(|_| {
            super::managed::ManagedRequest::from_config(
                config,
                cortana_core::model_catalog::ModelTask::Embed,
            )
        })
        .transpose()?;
    let (embedding_program, embedding_arguments) = if managed_embedding.is_some() {
        (String::new(), Vec::new())
    } else {
        super::embedding_command(config)?
    };
    let embedding = ChildSpec {
        name: "embedding",
        program: embedding_program,
        arguments: embedding_arguments,
        environment: config.environment.clone(),
        startup_timeout: Duration::from_secs(config.embedding.service.startup_timeout_seconds),
        memory_limit_mb: config.embedding.service.memory_limit_mb,
        probe: Probe::Embedding(Box::new(config.clone())),
        managed: managed_embedding,
    };
    let mut specs = vec![embedding];
    let reranker = &config.runtime.supervision.reranker;
    if reranker.managed.is_some() {
        let managed = super::managed::ManagedRequest::from_config(
            config,
            cortana_core::model_catalog::ModelTask::Rerank,
        )?;
        specs.push(ChildSpec {
            name: "reranker",
            program: String::new(),
            arguments: Vec::new(),
            environment: std::collections::HashMap::new(),
            startup_timeout: Duration::from_secs(reranker.startup_timeout_seconds),
            memory_limit_mb: reranker.memory_limit_mb,
            probe: Probe::Reranker(Box::new(config.clone())),
            managed: Some(managed),
        });
    } else if let Some((program, arguments)) = reranker.command.split_first() {
        let health_url = reranker
            .health_url
            .as_deref()
            .map(reqwest::Url::parse)
            .transpose()
            .context("parse reranker health URL")?;
        if let Some(url) = health_url.as_ref() {
            anyhow::ensure!(
                super::is_loopback_host(url),
                "reranker health URL must use a loopback host"
            );
            anyhow::ensure!(
                url.username().is_empty() && url.password().is_none(),
                "reranker health URL must not contain credentials"
            );
        }
        specs.push(ChildSpec {
            name: "reranker",
            program: program.clone(),
            arguments: arguments.to_vec(),
            environment: config.environment.clone(),
            startup_timeout: Duration::from_secs(reranker.startup_timeout_seconds),
            memory_limit_mb: reranker.memory_limit_mb,
            probe: Probe::Http(health_url),
            managed: None,
        });
    }

    let mut shutdown = ShutdownSignal::install().context("install shutdown signal handlers")?;
    let status = StatusStore::new(status_path(&config.data_dir));
    let (shutdown_sender, shutdown_receiver) = watch::channel(false);
    let mut children = tokio::task::JoinSet::new();
    for spec in specs {
        children.spawn(run_child(spec, status.clone(), shutdown_receiver.clone()));
    }

    keep_status_fresh(&status, &mut children, shutdown.recv()).await;
    let _ = shutdown_sender.send(true);
    while let Some(result) = children.join_next().await {
        if let Err(error) = result {
            tracing::warn!(%error, "supervised runtime task did not stop cleanly");
        }
    }
    Ok(())
}

/// Heartbeat the published status until shutdown is requested.
async fn keep_status_fresh(
    status: &StatusStore,
    children: &mut tokio::task::JoinSet<()>,
    shutdown: impl Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    let mut heartbeat = tokio::time::interval(STATUS_HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut supervising = true;
    loop {
        tokio::select! {
            () = &mut shutdown => return,
            Some(finished) = children.join_next() => {
                if let Err(error) = finished {
                    // Nobody updates this child any more: let its last state
                    // go stale instead of vouching for it.
                    tracing::warn!(%error, "supervised runtime task stopped unexpectedly");
                    supervising = false;
                }
            }
            _ = heartbeat.tick(), if supervising => status.heartbeat(),
        }
    }
}

async fn run_child(spec: ChildSpec, status: StatusStore, mut shutdown: watch::Receiver<bool>) {
    let log = Arc::new(OperationalLog::default());
    let client = match probe_client() {
        Ok(client) => client,
        Err(_error) => {
            log.record("runtime HTTP client initialization failed");
            update_state(
                &spec,
                &status,
                "failed",
                None,
                0,
                None,
                None,
                None,
                None,
                Some("runtime HTTP client could not be initialized".into()),
                Some(&log),
            );
            return;
        }
    };
    let mut restarts = 0_u32;
    let mut last_exit_code = None;
    loop {
        if *shutdown.borrow() {
            update_state(
                &spec,
                &status,
                "stopped",
                None,
                restarts,
                None,
                last_exit_code,
                None,
                None,
                None,
                Some(&log),
            );
            return;
        }
        update_state(
            &spec,
            &status,
            "starting",
            None,
            restarts,
            None,
            last_exit_code,
            None,
            None,
            None,
            Some(&log),
        );
        let (mut child, mut process_owner) = match spawn_with_shutdown(&spec, &mut shutdown).await {
            Ok(child) => child,
            Err(_error) => {
                if !*shutdown.borrow() {
                    log.record("runtime process could not be started");
                    let delay = super::restart_backoff(restarts);
                    log.record("restart scheduled with bounded backoff");
                    update_state(
                        &spec,
                        &status,
                        "restarting",
                        None,
                        restarts,
                        Some(delay.as_secs()),
                        last_exit_code,
                        None,
                        None,
                        Some("runtime process could not be started".into()),
                        Some(&log),
                    );
                    restarts = restarts.saturating_add(1);
                    if sleep_or_shutdown(delay, &mut shutdown).await {
                        continue;
                    }
                }
                update_state(
                    &spec,
                    &status,
                    "stopped",
                    None,
                    restarts,
                    None,
                    last_exit_code,
                    None,
                    None,
                    None,
                    Some(&log),
                );
                return;
            }
        };
        let pid = child.id();
        log.record("runtime process spawned");
        let started = Instant::now();
        update_state(
            &spec,
            &status,
            "starting",
            pid,
            restarts,
            None,
            last_exit_code,
            None,
            None,
            None,
            Some(&log),
        );

        let mut ready = false;
        let startup_deadline = tokio::time::Instant::now() + spec.startup_timeout;
        let mut sample = tokio::time::interval(Duration::from_secs(1));
        sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_resource_sample = Instant::now() - RESOURCE_SAMPLE_INTERVAL;
        let mut resource_enforcement_unavailable = false;
        let mut exit_message = None;
        while !ready {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        let stopped = stop(&mut child, &mut process_owner).await;
                        let cleanup_error = stopped.cleanup.error_message();
                        if cleanup_error.is_some() {
                            log.record("runtime process-tree cleanup incomplete");
                        }
                        log.record("runtime process stopped");
                        last_exit_code = stopped.status.code();
                        update_state(&spec, &status, "stopped", None, restarts, None, last_exit_code, None, None, cleanup_error, Some(&log));
                        return;
                    }
                }
                _ = sample.tick() => {
                    match child_exit_observed(&mut child, &process_owner) {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(error) => { tracing::warn!(child = spec.name, %error, "could not poll supervised child"); }
                    }
                    let mut committed = None;
                    let mut cpu = None;
                    let mut sampled = false;
                    let (rss, gpu) = if last_resource_sample.elapsed() >= RESOURCE_SAMPLE_INTERVAL {
                        last_resource_sample = Instant::now();
                        sampled = true;
                        let sample = resource_sample(pid, &mut process_owner).await;
                        committed = sample.2;
                        cpu = sample.3;
                        (sample.0, sample.1)
                    } else {
                        (None, None)
                    };
                    update_state(&spec, &status, "starting", pid, restarts, None, last_exit_code, rss, gpu, None, Some(&log));
                    if sampled {
                        status.update_resources(spec.name, rss, gpu, committed, cpu);
                        if exited_before_sampling(&mut child, &process_owner, rss) {
                            break;
                        }
                        if memory_limit_unavailable(spec.memory_limit_mb, rss) {
                            resource_enforcement_unavailable = true;
                            log.record("memory enforcement unavailable; child stopped");
                            exit_message = Some("configured memory limit cannot be enforced because process-tree RSS is unavailable".into());
                            break;
                        }
                        if over_memory_limit(spec.memory_limit_mb, rss) {
                            log.record("memory limit exceeded; restart scheduled");
                            exit_message = Some("child exceeded its configured memory limit".into());
                            break;
                        }
                    }
                    if probe(&client, &spec, true).await {
                        ready = true;
                    } else if tokio::time::Instant::now() >= startup_deadline {
                        update_state(&spec, &status, "restarting", pid, restarts, None, last_exit_code, rss, gpu, Some("child did not become healthy before the startup timeout".into()), Some(&log));
                        exit_message = Some("child did not become healthy before the startup timeout".into());
                        break;
                    }
                }
            }
        }

        if ready {
            update_state(
                &spec,
                &status,
                "running",
                pid,
                restarts,
                None,
                last_exit_code,
                None,
                None,
                None,
                Some(&log),
            );
            log.record("readiness probe passed");
            let mut interval = tokio::time::interval(HEALTH_SAMPLE_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut liveness = tokio::time::interval(LIVENESS_SAMPLE_INTERVAL);
            liveness.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut failed_probes = 0_u32;
            loop {
                tokio::select! {
                    _ = liveness.tick() => {
                        match child_exit_observed(&mut child, &process_owner) {
                            Ok(true) => break,
                            Ok(false) => {}
                            Err(error) => { tracing::warn!(child = spec.name, %error, "could not poll supervised child"); }
                        }
                    }
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            let stopped = stop(&mut child, &mut process_owner).await;
                            let cleanup_error = stopped.cleanup.error_message();
                            if cleanup_error.is_some() {
                                log.record("runtime process-tree cleanup incomplete");
                            }
                            log.record("runtime process stopped");
                            last_exit_code = stopped.status.code();
                            update_state(&spec, &status, "stopped", None, restarts, None, last_exit_code, None, None, cleanup_error, Some(&log));
                            return;
                        }
                    }
                    _ = interval.tick() => {
                        match child_exit_observed(&mut child, &process_owner) {
                            Ok(true) => break,
                            Ok(false) => {}
                            Err(error) => { tracing::warn!(child = spec.name, %error, "could not poll supervised child"); }
                        }
                        let sample = resource_sample(pid, &mut process_owner).await;
                        let (rss, gpu) = (sample.0, sample.1);
                        status.update_resources(spec.name, rss, gpu, sample.2, sample.3);
                        if exited_before_sampling(&mut child, &process_owner, rss) {
                            break;
                        }
                        if memory_limit_unavailable(spec.memory_limit_mb, rss) {
                            resource_enforcement_unavailable = true;
                            exit_message = Some("configured memory limit cannot be enforced because process-tree RSS is unavailable".into());
                            break;
                        }
                        if over_memory_limit(spec.memory_limit_mb, rss) {
                            exit_message = Some("child exceeded its configured memory limit".into());
                            break;
                        }
                        if probe(&client, &spec, false).await {
                            failed_probes = 0;
                            update_state(&spec, &status, "running", pid, restarts, None, last_exit_code, rss, gpu, None, Some(&log));
                        } else {
                            failed_probes = failed_probes.saturating_add(1);
                            update_state(&spec, &status, "degraded", pid, restarts, None, last_exit_code, rss, gpu, Some(format!("health probe failed {failed_probes} consecutive times")), Some(&log));
                            if failed_probes >= super::MAX_CONSECUTIVE_PROBE_FAILURES {
                                log.record("health checks failed; restart scheduled");
                                exit_message = Some("health checks failed repeatedly".into());
                                break;
                            }
                        }
                    }
                }
            }
        }

        let stopped = stop(&mut child, &mut process_owner).await;
        log.record("runtime process exited; restart scheduled");
        if stopped.cleanup != CleanupOutcome::Complete {
            log.record("runtime process-tree cleanup incomplete");
        }
        last_exit_code = stopped.status.code();
        let cleanup_error = stopped.cleanup.error_message();
        if !should_restart_child(resource_enforcement_unavailable, &stopped.cleanup) {
            update_state(
                &spec,
                &status,
                "failed",
                None,
                restarts,
                None,
                last_exit_code,
                None,
                None,
                combine_cleanup_error(exit_message, cleanup_error),
                Some(&log),
            );
            return;
        }
        let runtime = started.elapsed();
        if ready && runtime >= STABLE_UPTIME {
            restarts = 0;
        }
        let delay = super::restart_backoff(restarts);
        log.record("restart scheduled with bounded backoff");
        let exit_message = combine_cleanup_error(
            exit_message.or_else(|| Some(format!("child exited with {}", stopped.status))),
            cleanup_error,
        );
        update_state(
            &spec,
            &status,
            "restarting",
            None,
            restarts,
            Some(delay.as_secs()),
            last_exit_code,
            None,
            None,
            exit_message,
            Some(&log),
        );
        restarts = restarts.saturating_add(1);
        if !sleep_or_shutdown(delay, &mut shutdown).await {
            update_state(
                &spec,
                &status,
                "stopped",
                None,
                restarts,
                None,
                last_exit_code,
                None,
                None,
                None,
                Some(&log),
            );
            return;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn update_state(
    spec: &ChildSpec,
    status: &StatusStore,
    state: &str,
    pid: Option<u32>,
    restarts: u32,
    restart_backoff_seconds: Option<u64>,
    last_exit_code: Option<i32>,
    rss_mb: Option<u64>,
    gpu_memory_mb: Option<u64>,
    last_error: Option<String>,
    log: Option<&Arc<OperationalLog>>,
) {
    status.update(RuntimeChildStatus {
        name: spec.name.into(),
        model_alias: spec
            .managed
            .as_ref()
            .and_then(|request| request.model_alias())
            .map(String::from),
        runtime_binding: spec
            .managed
            .as_ref()
            .map(|request| request.runtime_binding().into()),
        state: state.into(),
        pid,
        restarts,
        restart_backoff_seconds,
        last_exit_code,
        rss_mb,
        rss_state: if rss_mb.is_some() {
            "measured"
        } else {
            "not_sampled"
        }
        .into(),
        rss_reason: None,
        committed_memory_mb: None,
        committed_memory_state: "not_sampled".into(),
        committed_memory_reason: None,
        gpu_memory_mb,
        cpu_percent: None,
        gpu_memory_state: if gpu_memory_mb.is_some() {
            "measured"
        } else {
            "not_sampled"
        }
        .into(),
        gpu_memory_basis: gpu_memory_mb.map(|_| gpu_memory_basis().into()),
        gpu_memory_reason: None,
        memory_limit_enforcement: memory_limit_enforcement(spec.memory_limit_mb, rss_mb).into(),
        readiness_basis: spec.probe.readiness_basis().into(),
        last_error,
        log: log.map_or_else(String::new, |tail| tail.read()),
    });
}

#[derive(Default)]
struct OperationalLog(Mutex<VecDeque<u8>>);

impl OperationalLog {
    fn record(&self, event: &'static str) {
        let Ok(mut tail) = self.0.lock() else {
            return;
        };
        tail.extend(event.bytes().chain(std::iter::once(b'\n')));
        while tail.len() > MAX_LOG_BYTES {
            tail.pop_front();
        }
    }

    fn read(&self) -> String {
        self.0
            .lock()
            .map(|tail| {
                let bytes = tail.iter().copied().collect::<Vec<_>>();
                String::from_utf8_lossy(&bytes).into_owned()
            })
            .unwrap_or_default()
    }
}

#[cfg(all(test, unix))]
async fn spawn(spec: &ChildSpec) -> Result<(Child, ProcessOwner)> {
    let (_sender, mut receiver) = watch::channel(false);
    spawn_with_shutdown(spec, &mut receiver).await
}

async fn await_managed_verification(
    verification: impl Future<Output = Result<super::managed::ManagedLaunch>>,
    cancellation: &cortana_core::model_download::DownloadCancellation,
    timeout: Duration,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<super::managed::ManagedLaunch> {
    tokio::pin!(verification);
    let launch = tokio::select! {
        biased;
        _ = async {
            while !*shutdown.borrow() {
                if shutdown.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        } => {
            cancellation.cancel();
            let _ = verification.await;
            anyhow::bail!("managed_runtime_start_cancelled");
        }
        _ = tokio::time::sleep(timeout) => {
            cancellation.cancel();
            let _ = verification.await;
            anyhow::bail!("managed_runtime_verification_timed_out");
        }
        result = &mut verification => result?,
    };
    anyhow::ensure!(!*shutdown.borrow(), "managed_runtime_start_cancelled");
    Ok(launch)
}

async fn spawn_with_shutdown(
    spec: &ChildSpec,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(Child, ProcessOwner)> {
    let managed_launch = match &spec.managed {
        Some(request) => {
            let cancellation = cortana_core::model_download::DownloadCancellation::default();
            let launch = await_managed_verification(
                request.resolve(&cancellation),
                &cancellation,
                spec.startup_timeout,
                shutdown,
            )
            .await?;
            Some(launch)
        }
        None => None,
    };
    #[cfg(unix)]
    let mut managed_launch = managed_launch;
    let environment_lease = if managed_launch.is_none() {
        cortana_core::runtime_environment::ManagedEnvironmentLease::for_program(Path::new(
            &spec.program,
        ))?
    } else {
        None
    };
    let mut command = if let Some(launch) = &managed_launch {
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.arguments)
            .env_clear()
            .envs(&launch.environment);
        command
    } else {
        let mut command = Command::new(&spec.program);
        command.args(&spec.arguments).envs(&spec.environment);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(lease) = &environment_lease {
        command.envs(lease.command_environment()?);
    }
    #[cfg(unix)]
    let mut liveness = managed_launch
        .as_ref()
        .map(|_| std::os::unix::net::UnixStream::pair())
        .transpose()?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        command.process_group(0);
        if let Some(launch) = &mut managed_launch {
            let mut descriptors = vec![
                launch._binding.inherited_lease_fd(),
                launch._worker.inherited_fd(),
            ];
            if let Some((_, inherited)) = &liveness {
                if launch._worker.is_native() {
                    let input: std::os::fd::OwnedFd = inherited.try_clone()?.into();
                    command.stdin(Stdio::from(input));
                } else {
                    let descriptor = inherited.as_raw_fd();
                    anyhow::ensure!(
                        descriptor >= 3,
                        "managed_runtime_liveness_descriptor_invalid"
                    );
                    command.env("CORTANA_MODEL_PARENT_LIVENESS_FD", descriptor.to_string());
                    descriptors.push(descriptor);
                }
            }
            // SAFETY: only async-signal-safe fcntl runs after fork; all descriptors
            // are held until spawn completes and remain owned by the running child.
            unsafe {
                command.pre_exec(move || {
                    for descriptor in &descriptors {
                        let flags = libc::fcntl(*descriptor, libc::F_GETFD);
                        if flags == -1
                            || libc::fcntl(*descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC)
                                == -1
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        if let Some(lease) = &environment_lease {
            let descriptor = lease.as_raw_fd();
            // SAFETY: only async-signal-safe fcntl runs after fork. The child inherits
            // this shared flock so parent loss cannot unlock a still-running runtime.
            unsafe {
                command.pre_exec(move || {
                    if libc::fcntl(descriptor, libc::F_SETFD, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
    #[cfg(windows)]
    {
        command.creation_flags(cortana_process_job::SUSPENDED_CREATION_FLAG);
    }
    #[cfg(windows)]
    let job = cortana_process_job::JobObject::new_with_memory_limit_mb(
        (spec.memory_limit_mb > 0).then_some(spec.memory_limit_mb),
    )
    .context("create runtime process job")?;
    #[allow(unused_mut)]
    let mut child = command
        .spawn()
        .with_context(|| format!("start {} runtime", spec.name))?;
    #[cfg(unix)]
    if managed_launch
        .as_ref()
        .is_some_and(|launch| launch._worker.is_native())
    {
        use std::io::Write;
        let (parent, _) = liveness
            .as_mut()
            .context("managed_native_liveness_missing")?;
        parent
            .write_all(b"start\n")
            .context("release managed native startup gate")?;
    }
    #[cfg(windows)]
    let owner = {
        let assignment = child
            .raw_handle()
            .ok_or_else(|| std::io::Error::other("runtime process handle unavailable"))
            .and_then(|handle| {
                // The child retains this handle until the synchronous assignment returns.
                let process = unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(handle) };
                job.assign_and_resume_suspended(process, child.id().unwrap_or_default())
            });
        if let Err(error) = assignment {
            let _ = job.terminate_members();
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(error).context("assign and resume runtime process in job");
        }
        ProcessOwner {
            job,
            last_cpu_sample: None,
            _environment_lease: environment_lease,
            _managed_launch: managed_launch,
        }
    };
    #[cfg(unix)]
    let owner = ProcessOwner {
        process_group: child.id(),
        leader_reaped: false,
        _environment_lease: environment_lease,
        _managed_launch: managed_launch,
        _parent_liveness: liveness.map(|(parent, _)| parent),
    };
    #[cfg(not(any(unix, windows)))]
    let owner = ProcessOwner {
        _environment_lease: environment_lease,
        _managed_launch: managed_launch,
    };
    Ok((child, owner))
}

#[cfg(windows)]
struct ProcessOwner {
    job: cortana_process_job::JobObject,
    last_cpu_sample: Option<(Instant, Duration)>,
    _environment_lease: Option<cortana_core::runtime_environment::ManagedEnvironmentLease>,
    _managed_launch: Option<super::managed::ManagedLaunch>,
}
#[cfg(unix)]
struct ProcessOwner {
    process_group: Option<u32>,
    leader_reaped: bool,
    _environment_lease: Option<cortana_core::runtime_environment::ManagedEnvironmentLease>,
    _managed_launch: Option<super::managed::ManagedLaunch>,
    _parent_liveness: Option<std::os::unix::net::UnixStream>,
}
#[cfg(not(any(unix, windows)))]
struct ProcessOwner {
    _environment_lease: Option<cortana_core::runtime_environment::ManagedEnvironmentLease>,
    _managed_launch: Option<super::managed::ManagedLaunch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CleanupOutcome {
    Complete,
    TimedOut,
    Unavailable(String),
}

impl CleanupOutcome {
    fn error_message(&self) -> Option<String> {
        match self {
            Self::Complete => None,
            Self::TimedOut => Some("child process-tree cleanup timed out".into()),
            Self::Unavailable(reason) => Some(format!(
                "child process-tree cleanup could not be verified: {reason}"
            )),
        }
    }
}

fn combine_cleanup_error(primary: Option<String>, cleanup: Option<String>) -> Option<String> {
    match (primary, cleanup) {
        (Some(primary), Some(cleanup)) => Some(format!("{primary}; {cleanup}")),
        (primary, cleanup) => primary.or(cleanup),
    }
}

fn should_restart_child(resource_enforcement_unavailable: bool, cleanup: &CleanupOutcome) -> bool {
    !resource_enforcement_unavailable && *cleanup == CleanupOutcome::Complete
}

#[cfg(any(unix, test))]
fn process_state_is_live(state: char) -> bool {
    !matches!(state, 'Z' | 'X')
}

struct StopOutcome {
    status: std::process::ExitStatus,
    cleanup: CleanupOutcome,
}

async fn wait_for_cleanup<F, Fut>(timeout: Duration, mut probe_empty: F) -> CleanupOutcome
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<bool, String>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match probe_empty().await {
            Ok(true) => return CleanupOutcome::Complete,
            Ok(false) => {}
            Err(reason) => return CleanupOutcome::Unavailable(reason),
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return CleanupOutcome::TimedOut;
        }
        tokio::time::sleep(Duration::from_millis(20).min(deadline - now)).await;
    }
}

#[cfg(unix)]
impl ProcessOwner {
    fn signal_group(&self, signal: libc::c_int) -> std::io::Result<()> {
        if self.leader_reaped {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to signal a process group after its leader was reaped",
            ));
        }
        let Some(pgid) = self
            .process_group
            .filter(|pgid| *pgid > 0 && *pgid <= i32::MAX as u32)
        else {
            return Ok(());
        };
        // SAFETY: the dedicated group leader remains unreaped, reserving its
        // process-group ID until all group signals have been delivered.
        let result = unsafe { libc::kill(-(pgid as libc::pid_t), signal) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

#[cfg(unix)]
async fn stop(child: &mut Child, owner: &mut ProcessOwner) -> StopOutcome {
    let _ = owner.signal_group(libc::SIGTERM);
    let deadline = tokio::time::Instant::now() + TERMINATE_GRACE;
    while tokio::time::Instant::now() < deadline {
        if child_exit_observed(child, owner).unwrap_or(false) {
            // Give descendants a brief chance to handle the same TERM before
            // forcing the rest of this still-owned group down.
            tokio::time::sleep(Duration::from_millis(100)).await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Always deliver the final group signal before wait() reaps the leader:
    // the unreaped zombie reserves the PGID and prevents reuse during cleanup.
    let kill_error = owner
        .signal_group(libc::SIGKILL)
        .err()
        .filter(|error| error.raw_os_error() != Some(libc::ESRCH));
    if kill_error.is_some() {
        // The process handle still pins the leader identity, so it is safe to
        // kill the direct child as a fallback before waiting and reaping it.
        let _ = child.start_kill();
    }
    let leader_pid = child.id().unwrap_or_default();
    let group_cleanup = wait_for_cleanup(TERMINATE_GRACE, || async {
        unix_group_has_no_live_descendants(owner.process_group, leader_pid)
            .await
            .map_err(|error| error.to_string())
    })
    .await;
    let status = child
        .wait()
        .await
        .expect("supervised child must be waitable after group termination");
    owner.leader_reaped = true;
    let cleanup = match (group_cleanup, kill_error) {
        (CleanupOutcome::Complete, _) => CleanupOutcome::Complete,
        (_, Some(error)) => CleanupOutcome::Unavailable(error.to_string()),
        (outcome, None) => outcome,
    };
    StopOutcome { status, cleanup }
}

#[cfg(not(unix))]
async fn stop(child: &mut Child, owner: &mut ProcessOwner) -> StopOutcome {
    #[cfg(windows)]
    let termination_error = owner.job.terminate_members().err();
    #[cfg(not(windows))]
    let _ = owner;

    #[cfg(windows)]
    let mut cleanup = wait_for_cleanup(TERMINATE_GRACE, || async {
        owner
            .job
            .active_processes()
            .map(|active| active == 0)
            .map_err(|error| error.to_string())
    })
    .await;
    #[cfg(not(windows))]
    let mut cleanup = CleanupOutcome::Complete;
    #[cfg(windows)]
    if cleanup != CleanupOutcome::Complete {
        let retry_error = owner.job.terminate_members().err();
        let retry = wait_for_cleanup(Duration::from_millis(500), || async {
            owner
                .job
                .active_processes()
                .map(|active| active == 0)
                .map_err(|error| error.to_string())
        })
        .await;
        cleanup = match retry {
            CleanupOutcome::Complete => CleanupOutcome::Complete,
            other => retry_error.map_or(other, |error| {
                CleanupOutcome::Unavailable(error.to_string())
            }),
        };
    }
    let mut status = child.try_wait().ok().flatten();
    if status.is_none() {
        let _ = child.start_kill();
        status = child.wait().await.ok();
    }
    let status = status.unwrap_or_else(|| {
        child
            .try_wait()
            .ok()
            .flatten()
            .expect("terminated child has an exit status")
    });
    #[cfg(windows)]
    if cleanup != CleanupOutcome::Complete
        && let Some(error) = termination_error
    {
        cleanup = CleanupOutcome::Unavailable(error.to_string());
    }
    StopOutcome { status, cleanup }
}

fn child_exit_observed(child: &mut Child, _owner: &ProcessOwner) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        let Some(pid) = child.id() else {
            return Ok(true);
        };
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // WNOWAIT observes exit while leaving the leader unreaped, retaining
        // ownership of its process-group ID until stop() finishes signalling.
        loop {
            // SAFETY: info points to writable siginfo storage and pid is a live
            // child returned by Tokio's Child handle.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result == 0 {
                // SAFETY: successful waitid initialized the siginfo value.
                let info = unsafe { info.assume_init() };
                // SAFETY: waitid filled the SIGCHLD siginfo union.
                return Ok(unsafe { info.si_pid() } == pid as libc::pid_t);
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    #[cfg(not(unix))]
    {
        child.try_wait().map(|status| status.is_some())
    }
}

/// A child that exits while it is being sampled has no memory left to measure.
/// That is an ordinary exit to restart from, not a limit that cannot be
/// enforced.
fn exited_before_sampling(child: &mut Child, owner: &ProcessOwner, rss_mb: Option<u64>) -> bool {
    rss_mb.is_none() && child_exit_observed(child, owner).unwrap_or(false)
}

#[cfg(target_os = "linux")]
async fn unix_group_has_no_live_descendants(
    process_group: Option<u32>,
    leader_pid: u32,
) -> std::io::Result<bool> {
    let Some(pgid) = process_group.filter(|pgid| *pgid > 0) else {
        return Ok(true);
    };
    tokio::task::spawn_blocking(move || {
        let entries = std::fs::read_dir("/proc")?;
        let mut scanned = 0_usize;
        for entry in entries {
            let entry = entry?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if pid == leader_pid {
                continue;
            }
            scanned += 1;
            if scanned > 65_536 {
                return Err(std::io::Error::other("process scan exceeded its bound"));
            }
            let stat = match std::fs::read_to_string(entry.path().join("stat")) {
                Ok(stat) => stat,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let Some((state, group)) = linux_process_state_and_group(&stat) else {
                continue;
            };
            if group == pgid && process_state_is_live(state) {
                return Ok(false);
            }
        }
        Ok(true)
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(target_os = "linux")]
fn linux_process_state_and_group(stat: &str) -> Option<(char, u32)> {
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let _parent_pid = fields.next()?;
    let process_group = fields.next()?.parse().ok()?;
    Some((state, process_group))
}

#[cfg(all(unix, not(target_os = "linux")))]
async fn unix_group_has_no_live_descendants(
    process_group: Option<u32>,
    leader_pid: u32,
) -> std::io::Result<bool> {
    let Some(pgid) = process_group.filter(|pgid| *pgid > 0) else {
        return Ok(true);
    };
    let output = bounded_command_output(
        "ps",
        &["-axo", "pid=,pgid=,stat="],
        Duration::from_secs(2),
        4 * 1024 * 1024,
        None,
    )
    .await
    .ok_or_else(|| std::io::Error::other("bounded process-group query failed"))?;
    let output = String::from_utf8(output)
        .map_err(|_| std::io::Error::other("process-group query returned invalid UTF-8"))?;
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(group), Some(state)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if pid.parse::<u32>().ok() != Some(leader_pid)
            && group.parse::<u32>().ok() == Some(pgid)
            && state.chars().next().is_some_and(process_state_is_live)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn probe(client: &reqwest::Client, spec: &ChildSpec, startup: bool) -> bool {
    match &spec.probe {
        Probe::Embedding(config) => {
            let Ok(probe_url) = super::embedding_probe_url(config) else {
                return false;
            };
            if startup {
                super::healthy(client, &probe_url, config).await
            } else {
                let Ok(health_url) = super::embedding_health_url(config) else {
                    return false;
                };
                super::liveness_healthy(client, &health_url, &probe_url, config).await
            }
        }
        Probe::Http(None) => true,
        Probe::Reranker(config) => super::check_local_reranker(config).await == Some(true),
        Probe::Http(Some(url)) => client
            .get(url.clone())
            .send()
            .await
            .is_ok_and(|response| response.status().is_success()),
    }
}

async fn resource_sample(
    pid: Option<u32>,
    owner: &mut ProcessOwner,
) -> (Option<u64>, Option<u64>, Option<u64>, Option<f64>) {
    #[cfg(windows)]
    let rss = owner.job.resident_memory_mb().ok();
    #[cfg(all(unix, not(target_os = "macos")))]
    let rss = resident_memory_mb(pid).await;
    #[cfg(not(any(unix, windows)))]
    let rss = {
        let _ = pid;
        None
    };
    #[cfg(target_os = "macos")]
    let (rss, gpu) = unix_process_tree_memory(pid)
        .await
        .map_or((None, None), |(rss, gpu)| (Some(rss), gpu));
    #[cfg(not(target_os = "macos"))]
    let gpu = gpu_memory_mb(pid).await;
    #[cfg(windows)]
    let committed = owner.job.committed_memory_mb().ok();
    #[cfg(not(windows))]
    let committed = None;
    let cpu = cpu_sample(pid, owner).await;
    (rss, gpu, committed, cpu)
}

#[cfg(windows)]
async fn cpu_sample(_pid: Option<u32>, owner: &mut ProcessOwner) -> Option<f64> {
    let now = Instant::now();
    let total = owner.job.cpu_time().ok()?;
    let (previous_at, previous_total) = owner.last_cpu_sample.replace((now, total))?;
    let elapsed = now.duration_since(previous_at).as_secs_f64();
    (elapsed > 0.0).then(|| total.saturating_sub(previous_total).as_secs_f64() * 100.0 / elapsed)
}

#[cfg(unix)]
async fn cpu_sample(pid: Option<u32>, _owner: &mut ProcessOwner) -> Option<f64> {
    let pid = pid?.to_string();
    let output = bounded_command_output(
        "ps",
        &["-p", &pid, "-o", "%cpu="],
        Duration::from_secs(1),
        128,
        None,
    )
    .await?;
    let value: f64 = std::str::from_utf8(&output).ok()?.trim().parse().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

#[cfg(not(any(unix, windows)))]
async fn cpu_sample(_pid: Option<u32>, _owner: &mut ProcessOwner) -> Option<f64> {
    None
}

#[cfg(not(target_os = "macos"))]
async fn gpu_memory_mb(pid: Option<u32>) -> Option<u64> {
    let pid = pid?;
    let output = bounded_command_output(
        "nvidia-smi",
        &[
            "--query-compute-apps=pid,used_memory",
            "--format=csv,noheader,nounits",
        ],
        Duration::from_secs(2),
        64 * 1024,
        None,
    )
    .await?;
    parse_nvidia_memory(&output, pid)
}

#[cfg(any(not(target_os = "macos"), test))]
fn parse_nvidia_memory(output: &[u8], pid: u32) -> Option<u64> {
    let output = String::from_utf8_lossy(output);
    let mut matched = false;
    let total = output.lines().fold(0_u64, |total, line| {
        let Some((process, memory)) = line.trim().split_once(',') else {
            return total;
        };
        if process.trim().parse::<u32>().ok() != Some(pid) {
            return total;
        }
        let Some(memory) = memory.trim().parse::<u64>().ok() else {
            return total;
        };
        matched = true;
        total.saturating_add(memory)
    });
    Some(if matched { total } else { 0 })
}

fn over_memory_limit(limit_mb: u64, rss_mb: Option<u64>) -> bool {
    #[cfg(windows)]
    {
        // The Job Object applies this ceiling in the kernel before resuming the
        // process. Its committed-memory accounting is distinct from RSS.
        let _ = (limit_mb, rss_mb);
        false
    }
    #[cfg(not(windows))]
    {
        limit_mb > 0 && rss_mb.is_none_or(|rss| rss > limit_mb)
    }
}

fn memory_limit_unavailable(limit_mb: u64, rss_mb: Option<u64>) -> bool {
    if limit_mb == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        let _ = rss_mb;
        false
    }
    #[cfg(unix)]
    {
        rss_mb.is_none()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = rss_mb;
        true
    }
}

fn memory_limit_enforcement(limit_mb: u64, rss_mb: Option<u64>) -> &'static str {
    if limit_mb == 0 {
        return "disabled";
    }
    #[cfg(windows)]
    {
        let _ = rss_mb;
        "windows_job_committed_memory_ceiling"
    }
    #[cfg(unix)]
    {
        if rss_mb.is_some() {
            "process_tree_rss"
        } else {
            "unavailable_fail_closed"
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = rss_mb;
        "unavailable_fail_closed"
    }
}

fn rss_unknown_reason() -> &'static str {
    #[cfg(unix)]
    {
        "process-tree RSS sample unavailable"
    }
    #[cfg(windows)]
    {
        "Windows Job Object working-set query unavailable"
    }
    #[cfg(not(any(unix, windows)))]
    {
        "resident-set sampler unsupported on this platform"
    }
}

fn gpu_memory_basis() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos_graphics_ledger"
    } else {
        "nvidia_compute_process"
    }
}

fn gpu_unknown_reason() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "graphics accounting unavailable for the supervised process tree"
    }
    #[cfg(target_os = "windows")]
    {
        "per-process GPU sampler unavailable for this Windows backend"
    }
    #[cfg(target_os = "linux")]
    {
        "NVIDIA per-process sampler unavailable; other GPU backends are not sampled"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "per-process GPU sampler unsupported on this platform"
    }
}

fn committed_memory_unknown_reason() -> &'static str {
    #[cfg(windows)]
    {
        "Windows Job Object committed-memory query unavailable"
    }
    #[cfg(not(windows))]
    {
        "committed-memory telemetry not provided on this platform"
    }
}

#[cfg(target_os = "linux")]
async fn resident_memory_mb(pid: Option<u32>) -> Option<u64> {
    use std::collections::HashMap;

    let pid = pid?;
    let mut entries = tokio::fs::read_dir("/proc").await.ok()?;
    let mut processes = HashMap::new();
    let mut scanned = 0_usize;
    while scanned < 65_536 {
        let Some(entry) = entries.next_entry().await.ok()? else {
            break;
        };
        let Some(process) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        scanned += 1;
        let Ok(status) = tokio::fs::read_to_string(entry.path().join("status")).await else {
            continue;
        };
        let mut parent = None;
        let mut rss_kib = None;
        for line in status.lines() {
            if let Some(value) = line.strip_prefix("PPid:") {
                parent = value.trim().parse::<u32>().ok();
            } else if let Some(value) = line.strip_prefix("VmRSS:") {
                rss_kib = value.split_whitespace().next()?.parse::<u64>().ok();
            }
            if parent.is_some() && rss_kib.is_some() {
                break;
            }
        }
        if let (Some(parent), Some(rss_kib)) = (parent, rss_kib) {
            processes.insert(process, (parent, rss_kib));
        }
    }
    let mut pending = vec![pid];
    let mut seen = HashMap::new();
    let mut total_kib = 0_u64;
    while let Some(parent) = pending.pop() {
        let Some((_, rss_kib)) = processes.get(&parent).copied() else {
            continue;
        };
        if seen.insert(parent, ()).is_some() {
            continue;
        }
        total_kib = total_kib.saturating_add(rss_kib);
        pending.extend(
            processes
                .iter()
                .filter_map(|(&process, &(process_parent, _))| {
                    (process_parent == parent && !seen.contains_key(&process)).then_some(process)
                }),
        );
    }
    (!seen.is_empty()).then(|| total_kib.div_ceil(1024))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
async fn resident_memory_mb(pid: Option<u32>) -> Option<u64> {
    unix_process_tree_memory(pid).await.map(|(rss, _)| rss)
}

#[cfg(all(unix, not(target_os = "linux")))]
async fn unix_process_tree_memory(pid: Option<u32>) -> Option<(u64, Option<u64>)> {
    use std::collections::HashMap;

    let pid = pid?;
    let output = bounded_command_output(
        "ps",
        &["-axo", "pid=,ppid=,rss="],
        Duration::from_secs(2),
        4 * 1024 * 1024,
        None,
    )
    .await?;
    let processes = String::from_utf8(output)
        .ok()?
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((
                fields.next()?.parse::<u32>().ok()?,
                fields.next()?.parse::<u32>().ok()?,
                fields.next()?.parse::<u64>().ok()?,
            ))
        })
        .map(|(process, parent, rss_kib)| (process, (parent, rss_kib)))
        .collect::<HashMap<_, _>>();
    let mut pending = vec![pid];
    let mut seen = HashMap::new();
    let mut total_kib = 0_u64;
    while let Some(parent) = pending.pop() {
        let Some((_, rss_kib)) = processes.get(&parent).copied() else {
            continue;
        };
        if seen.insert(parent, ()).is_some() {
            continue;
        }
        total_kib = total_kib.saturating_add(rss_kib);
        pending.extend(
            processes
                .iter()
                .filter_map(|(&process, &(process_parent, _))| {
                    (process_parent == parent && !seen.contains_key(&process)).then_some(process)
                }),
        );
    }
    if seen.is_empty() {
        return None;
    }
    #[cfg(target_os = "macos")]
    let graphics_mb = seen
        .keys()
        .copied()
        .try_fold(0_u64, |total, pid| {
            Some(total.saturating_add(macos_graphics_bytes(pid)?))
        })
        .map(|bytes| bytes.div_ceil(1024 * 1024));
    #[cfg(not(target_os = "macos"))]
    let graphics_mb = None;
    Some((total_kib.div_ceil(1024), graphics_mb))
}

#[cfg(target_os = "macos")]
fn macos_graphics_bytes(pid: u32) -> Option<u64> {
    unsafe extern "C" {
        fn cortana_macos_graphics_memory(pid: libc::c_int, bytes: *mut u64) -> libc::c_int;
    }

    let pid = libc::c_int::try_from(pid).ok()?;
    let mut bytes = 0;
    // SAFETY: The C helper takes a PID and one writable u64, and releases its task name port.
    (unsafe { cortana_macos_graphics_memory(pid, &mut bytes) } == 1).then_some(bytes)
}

#[cfg(not(any(unix, windows)))]
async fn resident_memory_mb(_pid: Option<u32>) -> Option<u64> {
    None
}

pub(crate) async fn bounded_command_output(
    program: &str,
    arguments: &[&str],
    timeout: Duration,
    max_bytes: usize,
    environment: Option<(&str, &str)>,
) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    let mut command = Command::new(program);
    command
        .args(arguments)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some((key, value)) = environment {
        command.env(key, value);
    }
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?.take(max_bytes as u64 + 1);
    let result = tokio::time::timeout(timeout, async {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).await.ok()?;
        if bytes.len() > max_bytes {
            return None;
        }
        child.wait().await.ok()?.success().then_some(bytes)
    })
    .await
    .ok()
    .flatten();
    let _ = child.kill().await;
    result
}

async fn sleep_or_shutdown(delay: Duration, shutdown: &mut watch::Receiver<bool>) -> bool {
    if *shutdown.borrow() {
        return false;
    }
    tokio::select! {
        _ = tokio::time::sleep(delay) => true,
        _ = shutdown.changed() => !*shutdown.borrow(),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn consumed_shutdown_does_not_wait_through_restart_backoff() {
        let (sender, mut receiver) = watch::channel(false);
        sender.send(true).unwrap();
        receiver.changed().await.unwrap();
        let restart = tokio::time::timeout(
            Duration::from_millis(1),
            sleep_or_shutdown(Duration::from_secs(60), &mut receiver),
        )
        .await
        .expect("an observed shutdown must bypass the restart delay");
        assert!(!restart);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_managed_verification_settles_before_start_returns() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for timed_out in [false, true] {
            let settled = Arc::new(AtomicBool::new(false));
            let completed = settled.clone();
            let verification = async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                completed.store(true, Ordering::SeqCst);
                Err(anyhow::anyhow!("synthetic verifier stopped"))
            };
            let cancellation = cortana_core::model_download::DownloadCancellation::default();
            let (sender, mut receiver) = watch::channel(false);
            let shutdown = async {
                tokio::time::sleep(Duration::from_millis(1)).await;
                if !timed_out {
                    sender.send(true).unwrap();
                }
            };
            let timeout = if timed_out {
                Duration::from_millis(1)
            } else {
                Duration::from_secs(60)
            };
            let (result, ()) = tokio::join!(
                await_managed_verification(verification, &cancellation, timeout, &mut receiver),
                shutdown
            );
            assert!(
                settled.load(Ordering::SeqCst),
                "verification cleanup must finish before returning"
            );
            let expected = if timed_out {
                "managed_runtime_verification_timed_out"
            } else {
                "managed_runtime_start_cancelled"
            };
            assert_eq!(result.err().unwrap().to_string(), expected);
        }
    }

    #[tokio::test]
    async fn shutdown_after_a_failed_start_publishes_stopped_status() {
        let data = tempfile::tempdir().unwrap();
        let path = status_path(data.path());
        let status = StatusStore::new(path.clone());
        let mut spec = fixture_spec("embedding", "long", None);
        spec.program = data
            .path()
            .join("absent-owned-program")
            .display()
            .to_string();
        let (sender, receiver) = watch::channel(false);
        let running = tokio::spawn(run_child(spec, status, receiver));
        wait_for_status(&path, |status| {
            status
                .children
                .iter()
                .any(|child| child.state == "restarting")
        })
        .await;
        sender.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), running)
            .await
            .unwrap()
            .unwrap();
        let status = read_status(&path).unwrap();
        assert_eq!(status.children[0].state, "stopped");
        assert_eq!(status.children[0].restart_backoff_seconds, None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_child_that_exits_during_memory_sampling_is_restarted() {
        let data = tempfile::tempdir().unwrap();
        let mut spec = fixture_spec("embedding", "long", None);
        spec.program = "/bin/false".into();
        spec.arguments.clear();
        spec.memory_limit_mb = 4096;

        let (mut child, mut owner) = spawn(&spec).await.unwrap();
        while !child_exit_observed(&mut child, &owner).unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let rss = resident_memory_mb(child.id()).await;
        assert!(memory_limit_unavailable(spec.memory_limit_mb, rss));
        assert!(exited_before_sampling(&mut child, &owner, rss));
        stop(&mut child, &mut owner).await;

        let path = status_path(data.path());
        let (sender, receiver) = watch::channel(false);
        let running = tokio::spawn(run_child(spec, StatusStore::new(path.clone()), receiver));
        let status = wait_for_status(&path, |status| {
            status.children.iter().any(|child| {
                child.state == "failed" || (child.state == "restarting" && child.restarts == 2)
            })
        })
        .await;
        assert_eq!(status.children[0].state, "restarting");
        assert_eq!(status.children[0].last_exit_code, Some(1));
        sender.send(true).unwrap();
        running.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_child_keeps_its_state_while_the_supervisor_is_alive() {
        let data = tempfile::tempdir().unwrap();
        let path = status_path(data.path());
        let status = StatusStore::new(path.clone());
        status.update(RuntimeChildStatus {
            name: "embedding".into(),
            state: "restarting".into(),
            restart_backoff_seconds: Some(60),
            last_error: Some("child exited with exit status: 1".into()),
            ..RuntimeChildStatus::default()
        });
        let mut published: RuntimeStatus =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        published.updated_at_unix_seconds -= 45;
        write_status(&path, &published).unwrap();
        assert_eq!(read_status(&path).unwrap().children[0].state, "unknown");

        let mut children = tokio::task::JoinSet::new();
        children.spawn(async {});
        keep_status_fresh(
            &status,
            &mut children,
            tokio::time::sleep(STATUS_HEARTBEAT_INTERVAL + Duration::from_secs(1)),
        )
        .await;
        let child = &read_status(&path).unwrap().children[0];
        assert_eq!(child.state, "restarting");
        assert_eq!(child.restart_backoff_seconds, Some(60));
        assert_eq!(
            child.last_error.as_deref(),
            Some("child exited with exit status: 1")
        );
    }

    #[test]
    fn a_status_that_cannot_be_published_leaves_no_temporary_file() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("supervisor-status.json");
        std::fs::create_dir(&path).unwrap();
        for _ in 0..3 {
            assert!(write_status(&path, &RuntimeStatus::default()).is_err());
        }
        assert_eq!(std::fs::read_dir(data.path()).unwrap().count(), 1);
    }

    #[test]
    fn status_reader_rejects_directory_files() {
        let directory = tempfile::tempdir().unwrap();
        assert!(read_status(directory.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn status_reader_rejects_fifo_without_waiting_for_a_writer() {
        use std::os::unix::ffi::OsStrExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("status.json");
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the owned fixture path is NUL-terminated and valid for this call.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        assert!(read_status(&path).is_err());
        assert!(!std::fs::symlink_metadata(path).unwrap().is_file());
    }

    const FIXTURE_MODE: &str = "CORTANA_SUPERVISOR_FIXTURE_MODE";
    const FIXTURE_MARKER: &str = "CORTANA_SUPERVISOR_FIXTURE_MARKER";

    #[cfg(unix)]
    #[test]
    fn process_group_signalling_is_refused_after_leader_reap() {
        let owner = ProcessOwner {
            process_group: None,
            leader_reaped: true,
            _environment_lease: None,
            _managed_launch: None,
            _parent_liveness: None,
        };
        let error = owner
            .signal_group(libc::SIGKILL)
            .expect_err("a reaped leader no longer owns a safe PGID");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn zombie_only_groups_do_not_hold_cleanup_open() {
        let group_states = ['Z', 'X'];
        let outcome = wait_for_cleanup(Duration::from_secs(1), || async {
            Ok(!group_states.into_iter().any(process_state_is_live))
        })
        .await;
        assert_eq!(outcome, CleanupOutcome::Complete);
    }

    #[tokio::test]
    async fn cleanup_wait_is_bounded_when_a_group_never_becomes_empty() {
        assert!(process_state_is_live('S'));
        let outcome = wait_for_cleanup(Duration::from_millis(25), || async { Ok(false) }).await;
        assert_eq!(outcome, CleanupOutcome::TimedOut);
    }

    #[tokio::test]
    async fn cleanup_wait_reports_probe_errors_without_retrying_forever() {
        let outcome = wait_for_cleanup(Duration::from_secs(10), || async {
            Err("synthetic process accounting failure".into())
        })
        .await;
        assert_eq!(
            outcome,
            CleanupOutcome::Unavailable("synthetic process accounting failure".into())
        );
    }

    #[test]
    fn incomplete_cleanup_fails_closed_instead_of_restarting_a_child() {
        assert!(should_restart_child(false, &CleanupOutcome::Complete));
        assert!(!should_restart_child(false, &CleanupOutcome::TimedOut));
        assert!(!should_restart_child(
            false,
            &CleanupOutcome::Unavailable("accounting failed".into())
        ));
        assert!(!should_restart_child(true, &CleanupOutcome::Complete));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_rss_sampling_uses_proc_without_a_ps_dependency() {
        let rss = resident_memory_mb(Some(std::process::id())).await;
        assert!(
            rss.is_some(),
            "the current process is visible through /proc"
        );
    }

    #[test]
    #[allow(clippy::zombie_processes)] // These fixture children intentionally outlive their launcher.
    fn fixture_child() {
        let Ok(mode) = std::env::var(FIXTURE_MODE) else {
            return;
        };
        match mode.as_str() {
            "long" => {
                use std::io::Write;
                print!("Authorization: Bearer ");
                std::io::stdout().flush().expect("flush fixture prefix");
                println!("{}private-secret-suffix", "x".repeat(MAX_LOG_BYTES * 2));
                println!("GET /v1/documents?source=private-source content=private-request");
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            "bounded-output" => {
                println!("{}", "overflow".repeat(64 * 1024));
            }
            "spawner" => {
                let marker = PathBuf::from(std::env::var_os(FIXTURE_MARKER).expect("marker"));
                let child =
                    std::process::Command::new(std::env::current_exe().expect("test executable"))
                        .args([
                            "--exact",
                            "supervisor::runtime::tests::fixture_child",
                            "--nocapture",
                        ])
                        .env(FIXTURE_MODE, "long")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .expect("spawn shutdown fixture descendant");
                std::fs::write(marker, child.id().to_string()).expect("write descendant pid");
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            "crash-once" => {
                let marker = PathBuf::from(std::env::var_os(FIXTURE_MARKER).expect("marker"));
                if marker.exists() {
                    std::fs::write(&marker, "restarted").expect("write restart marker");
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                }
                std::fs::write(&marker, "crashed").expect("write crash marker");
                panic!("synthetic first-launch crash");
            }
            "parent-exits" => {
                let marker = PathBuf::from(std::env::var_os(FIXTURE_MARKER).expect("marker"));
                if marker.exists() {
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                }
                let child =
                    std::process::Command::new(std::env::current_exe().expect("test executable"))
                        .args([
                            "--exact",
                            "supervisor::runtime::tests::fixture_child",
                            "--nocapture",
                        ])
                        .env(FIXTURE_MODE, "long")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .expect("spawn orphan fixture");
                std::fs::write(marker, child.id().to_string()).expect("write orphan pid");
            }
            other => panic!("unknown fixture mode: {other}"),
        }
    }

    fn fixture_spec(name: &'static str, mode: &str, marker: Option<&Path>) -> ChildSpec {
        let mut environment = std::collections::HashMap::new();
        environment.insert(FIXTURE_MODE.into(), mode.into());
        if let Some(marker) = marker {
            environment.insert(FIXTURE_MARKER.into(), marker.display().to_string());
        }
        ChildSpec {
            name,
            program: std::env::current_exe()
                .expect("current test executable")
                .display()
                .to_string(),
            arguments: vec![
                "--exact".into(),
                "supervisor::runtime::tests::fixture_child".into(),
                "--nocapture".into(),
            ],
            environment,
            startup_timeout: Duration::from_secs(3),
            memory_limit_mb: 0,
            probe: Probe::Http(None),
            managed: None,
        }
    }

    #[tokio::test]
    async fn managed_reranker_readiness_requires_an_authenticated_identity_bound_score() {
        use axum::{Json, Router, http::HeaderMap, routing::post};
        use std::sync::atomic::{AtomicBool, Ordering};
        let data = tempfile::tempdir().unwrap();
        let ledger = data.path().join("reranker-readiness-listener.json");
        std::fs::write(
            &ledger,
            br#"{"owner":"managed reranker readiness test","state":"planned"}"#,
        )
        .unwrap();
        let correct_identity = Arc::new(AtomicBool::new(false));
        let selected = correct_identity.clone();
        let token = "x".repeat(43);
        let expected_token = format!("Bearer {token}");
        let app = Router::new().route("/v1/rerank", post(move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
            let selected = selected.clone(); let expected_token = expected_token.clone();
            async move {
                assert_eq!(headers.get("authorization").unwrap(), expected_token.as_str());
                assert_eq!(body["model"], "cortana-managed/synthetic");
                Json(serde_json::json!({"model":if selected.load(Ordering::SeqCst) { "cortana-managed/synthetic" } else { "wrong/model" },"results":[{"index":0,"relevance_score":0.5}]}))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        std::fs::write(&ledger, serde_json::to_vec(&serde_json::json!({"owner":"managed reranker readiness test","state":"listening","address":address.to_string()})).unwrap()).unwrap();
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let mut config = Config::default();
        config
            .environment
            .insert("CORTANA_SYNTHETIC_RERANK_TOKEN".into(), token);
        config.query.local_reranker = Some(cortana_core::config::LocalRerankerConfig {
            endpoint: format!("http://{address}/v1/rerank"),
            model: "cortana-managed/synthetic".into(),
            revision: "a".repeat(40),
            api_key_env: "CORTANA_SYNTHETIC_RERANK_TOKEN".into(),
            request_timeout_seconds: 2,
        });
        let mut spec = fixture_spec("reranker", "long", None);
        spec.probe = Probe::Reranker(Box::new(config));
        let client = probe_client().unwrap();
        let wrong = probe(&client, &spec, true).await;
        correct_identity.store(true, Ordering::SeqCst);
        let ready = probe(&client, &spec, true).await;
        let _ = shutdown.send(());
        server.await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::net::TcpStream::connect(address).await.is_ok() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "fixture listener did not close"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&ledger, br#"{"owner":"managed reranker readiness test","state":"stopped_task_joined_port_closed"}"#).unwrap();
        assert!(!wrong);
        assert!(ready);
        assert_eq!(spec.probe.readiness_basis(), "score_probe");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_child_holds_environment_lease_through_process_cleanup() {
        use std::os::fd::AsRawFd;
        let data = tempfile::tempdir().unwrap();
        let data_root = data.path().canonicalize().unwrap();
        let id = "a".repeat(64);
        let directory = data_root.join("python-environments").join(&id);
        let program = directory.join("environment/bin/python");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        let base = directory.join("python-dist/python/bin/python3.11");
        std::fs::create_dir_all(base.parent().unwrap()).unwrap();
        std::fs::copy(std::env::current_exe().unwrap(), &base).unwrap();
        std::os::unix::fs::symlink(&base, &program).unwrap();
        let lock_path = data_root.join(".cortana-python-runtime.lock");
        std::fs::write(&lock_path, b"0").unwrap();
        std::fs::write(directory.join(".cortana-runtime.json"), serde_json::to_vec(&serde_json::json!({
            "contract_version":"cortana.python-runtime-install.v2", "installation_id":"b".repeat(32),
            "plan_digest":id, "python":"environment/bin/python", "adapter":"adapter.pyz"
        })).unwrap()).unwrap();
        let mut spec = fixture_spec("embedding", "long", None);
        spec.program = program.display().to_string();
        let (mut child, mut owner) = spawn(&spec).await.unwrap();
        // Close the parent copy while the exec'd child is still alive.
        // The inherited descriptor must independently keep removal blocked.
        drop(owner._environment_lease.take());
        let removal = std::fs::File::open(&lock_path).unwrap();
        // SAFETY: this test owns the valid descriptor and uses flock only on its synthetic lock.
        let blocked =
            unsafe { libc::flock(removal.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0;
        if !blocked {
            // SAFETY: release this test's exclusive lock before child cleanup.
            unsafe {
                libc::flock(removal.as_raw_fd(), libc::LOCK_UN);
            }
        }
        let stopped = stop(&mut child, &mut owner).await;
        drop(owner);
        assert_eq!(stopped.cleanup, CleanupOutcome::Complete);
        assert!(
            blocked,
            "a running managed child must prevent runtime removal"
        );
        // SAFETY: the descriptor is still owned by this test; process cleanup must release the lease.
        assert_eq!(
            unsafe { libc::flock(removal.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
    }

    async fn wait_for_status(
        path: &Path,
        predicate: impl Fn(&RuntimeStatus) -> bool,
    ) -> RuntimeStatus {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            if let Ok(status) = read_status(path)
                && predicate(&status)
            {
                return status;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "status condition timed out"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn supervises_two_children_and_keeps_logs_bounded() {
        let directory = tempfile::tempdir().expect("status directory");
        let store = StatusStore::new(directory.path().join("runtime.json"));
        let (sender, receiver) = watch::channel(false);
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(run_child(
            fixture_spec("embedding", "long", None),
            store.clone(),
            receiver.clone(),
        ));
        tasks.spawn(run_child(
            fixture_spec("reranker", "long", None),
            store.clone(),
            receiver,
        ));

        let status = wait_for_status(&store.path, |status| {
            status.children.len() == 2
                && status
                    .children
                    .iter()
                    .all(|child| child.state == "running" && child.pid.is_some())
        })
        .await;
        assert_eq!(
            status
                .children
                .iter()
                .map(|child| child.name.as_str())
                .collect::<Vec<_>>(),
            ["embedding", "reranker"]
        );
        let status = wait_for_status(&store.path, |status| {
            status.children.iter().all(|child| !child.log.is_empty())
        })
        .await;
        assert!(
            status
                .children
                .iter()
                .all(|child| child.log.len() <= MAX_LOG_BYTES)
        );
        assert!(status.children.iter().all(|child| {
            !child.log.contains("private-secret-suffix")
                && !child.log.contains("private-source")
                && !child.log.contains("private-request")
                && child.log.contains("runtime process spawned")
        }));

        let _ = sender.send(true);
        tokio::time::timeout(Duration::from_secs(5), async {
            while tasks.join_next().await.is_some() {}
        })
        .await
        .expect("children stop within the cleanup bound");
        let stopped = read_status(&store.path).expect("final status");
        assert!(
            stopped
                .children
                .iter()
                .all(|child| child.state == "stopped")
        );
    }

    #[tokio::test]
    async fn a_crashing_child_restarts_after_its_backoff() {
        let directory = tempfile::tempdir().expect("fixture directory");
        let marker = directory.path().join("restart.marker");
        let store = StatusStore::new(directory.path().join("runtime.json"));
        let (sender, receiver) = watch::channel(false);
        let task = tokio::spawn(run_child(
            fixture_spec("reranker", "crash-once", Some(&marker)),
            store.clone(),
            receiver,
        ));

        let status = wait_for_status(&store.path, |status| {
            status.children.iter().any(|child| {
                child.name == "reranker"
                    && child.state == "restarting"
                    && child.restart_backoff_seconds == Some(1)
            })
        })
        .await;
        assert_eq!(status.children[0].restarts, 0);
        let status = wait_for_status(&store.path, |status| {
            status.children.iter().any(|child| {
                child.name == "reranker" && child.state == "running" && child.restarts == 1
            })
        })
        .await;
        assert_eq!(status.children[0].restart_backoff_seconds, None);
        assert_eq!(
            std::fs::read_to_string(marker).expect("fixture marker"),
            "restarted"
        );

        let _ = sender.send(true);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("restart child cleanup bound")
            .expect("supervisor task joins");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_parent_exit_cleans_up_its_orphaned_descendant_before_restart() {
        let directory = tempfile::tempdir().expect("fixture directory");
        let marker = directory.path().join("orphan.pid");
        let store = StatusStore::new(directory.path().join("runtime.json"));
        let (sender, receiver) = watch::channel(false);
        let task = tokio::spawn(run_child(
            fixture_spec("reranker", "parent-exits", Some(&marker)),
            store.clone(),
            receiver,
        ));
        let _status = wait_for_status(&store.path, |status| {
            marker.exists()
                && status.children.iter().any(|child| {
                    child.name == "reranker" && child.restarts >= 1 && child.pid.is_some()
                })
        })
        .await;
        let orphan_pid = std::fs::read_to_string(&marker)
            .expect("orphan pid")
            .parse::<u32>()
            .expect("valid orphan pid");
        let orphan_survived = unix_process_is_running(orphan_pid);
        // Keep this RED-stage regression self-cleaning even before process-tree
        // termination is implemented.
        unsafe {
            let _ = libc::kill(orphan_pid as libc::pid_t, libc::SIGKILL);
        }
        let _ = sender.send(true);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("supervisor cleanup bound")
            .expect("supervisor task joins");
        assert!(
            !orphan_survived,
            "supervisor must clean the descendant tree when its parent exits"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_cleans_up_a_running_child_tree() {
        let directory = tempfile::tempdir().expect("fixture directory");
        let marker = directory.path().join("descendant.pid");
        let store = StatusStore::new(directory.path().join("runtime.json"));
        let (sender, receiver) = watch::channel(false);
        let task = tokio::spawn(run_child(
            fixture_spec("embedding", "spawner", Some(&marker)),
            store.clone(),
            receiver,
        ));
        let _status = wait_for_status(&store.path, |status| {
            marker.exists()
                && status
                    .children
                    .iter()
                    .any(|child| child.name == "embedding" && child.state == "running")
        })
        .await;
        let descendant_pid = std::fs::read_to_string(&marker)
            .expect("descendant pid")
            .parse::<u32>()
            .expect("valid descendant pid");
        let _ = sender.send(true);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("supervisor cleanup bound")
            .expect("supervisor task joins");
        let survived = unix_process_is_running(descendant_pid);
        unsafe {
            let _ = libc::kill(descendant_pid as libc::pid_t, libc::SIGKILL);
        }
        assert!(
            !survived,
            "shutdown must terminate the full child process group"
        );
    }

    #[cfg(unix)]
    fn unix_process_is_running(pid: u32) -> bool {
        let output = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()
            .expect("inspect fixture process");
        output.status.success()
            && !String::from_utf8_lossy(&output.stdout)
                .trim()
                .starts_with('Z')
    }

    #[test]
    fn missing_resource_samples_stay_unknown_and_do_not_trigger_limits() {
        let polls_rss = !cfg!(windows);
        assert_eq!(memory_limit_unavailable(1024, None), polls_rss);
        assert_eq!(over_memory_limit(1024, None), polls_rss);
        assert!(!memory_limit_unavailable(1024, Some(512)));
        assert_eq!(over_memory_limit(1024, Some(1025)), polls_rss);
        assert!(!over_memory_limit(0, Some(u64::MAX)));
    }

    #[test]
    fn reports_the_basis_for_process_liveness_and_endpoint_readiness() {
        assert_eq!(Probe::Http(None).readiness_basis(), "process_liveness");
        assert_eq!(
            Probe::Http(Some(
                reqwest::Url::parse("http://127.0.0.1/health").unwrap()
            ))
            .readiness_basis(),
            "health_endpoint"
        );
    }

    #[test]
    fn gpu_memory_parser_is_pid_scoped_and_saturating() {
        let output = b"10, 40\n20, 12\n10, 30\n";
        assert_eq!(parse_nvidia_memory(output, 10), Some(70));
        assert_eq!(parse_nvidia_memory(output, 30), Some(0));
    }

    #[test]
    fn unavailable_resource_telemetry_has_explicit_reasons() {
        let directory = tempfile::tempdir().expect("status directory");
        let path = directory.path().join("runtime.json");
        let store = StatusStore::new(path.clone());
        let spec = fixture_spec("reranker", "long", None);
        update_state(
            &spec,
            &store,
            "running",
            Some(10),
            0,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        store.update_resources("reranker", Some(200), Some(4), None, Some(17.0));
        let sampled = read_status(&path).expect("sampled status");
        let child = &sampled.children[0];
        assert_eq!(child.cpu_percent, Some(17.0));
        assert_eq!(child.gpu_memory_mb, Some(4));
        assert_eq!(child.gpu_memory_state, "measured");
        assert_eq!(child.gpu_memory_basis.as_deref(), Some(gpu_memory_basis()));

        store.update_resources("reranker", None, None, None, None);
        let status = read_status(&path).expect("status");
        let child = &status.children[0];
        assert_eq!(child.cpu_percent, None);
        assert_eq!(child.rss_state, "unknown");
        assert!(child.rss_reason.is_some());
        assert_eq!(child.gpu_memory_state, "unknown");
        assert!(child.gpu_memory_reason.is_some());
        assert!(child.gpu_memory_basis.is_none());
        assert_eq!(child.committed_memory_state, "unknown");
        assert!(child.committed_memory_reason.is_some());
    }

    #[tokio::test]
    async fn telemetry_helper_output_is_bounded() {
        let binary = std::env::current_exe().expect("test executable");
        let result = bounded_command_output(
            binary.to_str().expect("test executable path"),
            &[
                "--exact",
                "supervisor::runtime::tests::fixture_child",
                "--nocapture",
            ],
            Duration::from_secs(2),
            64,
            Some((FIXTURE_MODE, "bounded-output")),
        )
        .await;
        assert!(
            result.is_none(),
            "oversized helper output must be discarded"
        );
    }

    #[test]
    fn status_reader_rejects_oversized_files() {
        let directory = tempfile::tempdir().expect("status directory");
        let path = directory.path().join("runtime.json");
        std::fs::write(&path, vec![b' '; MAX_STATUS_FILE_BYTES as usize + 1])
            .expect("write oversized status");
        assert!(read_status(&path).is_err());
    }

    #[test]
    fn stale_status_does_not_claim_a_child_is_still_running() {
        let directory = tempfile::tempdir().expect("status directory");
        let path = directory.path().join("runtime.json");
        write_status(
            &path,
            &RuntimeStatus {
                updated_at_unix_seconds: 1,
                children: vec![RuntimeChildStatus {
                    name: "embedding".into(),
                    state: "running".into(),
                    pid: Some(42),
                    ..RuntimeChildStatus::default()
                }],
            },
        )
        .expect("persist stale status");

        let status = read_status(&path).expect("read stale status");
        assert_eq!(status.children[0].state, "unknown");
        assert_eq!(status.children[0].pid, None);
        assert_eq!(
            status.children[0].last_error.as_deref(),
            Some("supervisor status heartbeat is stale")
        );
    }

    #[test]
    fn future_status_cannot_claim_a_running_child() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runtime.json");
        write_status(
            &path,
            &RuntimeStatus {
                updated_at_unix_seconds: unix_now().saturating_add(60),
                children: vec![RuntimeChildStatus {
                    name: "embedding".into(),
                    state: "running".into(),
                    pid: Some(42),
                    ..RuntimeChildStatus::default()
                }],
            },
        )
        .unwrap();
        let status = read_status(&path).unwrap();
        assert_eq!(status.children[0].state, "unknown");
        assert_eq!(status.children[0].pid, None);
    }

    #[test]
    fn runtime_status_records_the_immutable_managed_alias_without_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runtime.json");
        let status = StatusStore::new(path.clone());
        let mut config = Config::default();
        config.embedding.base_url = "http://127.0.0.1:6999/v1".into();
        config.embedding.model = format!("cortana-managed/{}", "a".repeat(64));
        config.embedding.api_key_env = Some("CORTANA_SYNTHETIC_STATUS_TOKEN".into());
        config
            .environment
            .insert("CORTANA_SYNTHETIC_STATUS_TOKEN".into(), "x".repeat(43));
        config.embedding.service.managed = Some(serde_json::from_value(serde_json::json!({
            "selection":{"catalog_digest":"a".repeat(64),"model_id":"synthetic/model","quantization":"fp32","runtime":"sentence-transformers","backend":"cpu","task":"embed","context_tokens":2048},
            "environment":"b".repeat(64),"adapter_sha256":"c".repeat(64)
        })).unwrap());
        let mut spec = fixture_spec("embedding", "long", None);
        spec.managed = Some(
            super::super::managed::ManagedRequest::from_config(
                &config,
                cortana_core::model_catalog::ModelTask::Embed,
            )
            .unwrap(),
        );
        update_state(
            &spec,
            &status,
            "starting",
            Some(42),
            0,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let report = read_status(&path).unwrap();
        assert_eq!(
            report.children[0].model_alias.as_deref(),
            Some(config.embedding.model.as_str())
        );
        assert_eq!(
            report.children[0].runtime_binding.as_deref(),
            Some(
                super::super::managed::binding_digest(
                    config.embedding.service.managed.as_ref().unwrap(),
                    &config.embedding.model,
                    &config.embedding.base_url
                )
                .unwrap()
                .as_str()
            )
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&"x".repeat(43)));
        let old: RuntimeChildStatus =
            serde_json::from_str(r#"{"name":"embedding","state":"running","pid":42}"#).unwrap();
        assert_eq!(old.model_alias, None);
        assert_eq!(old.runtime_binding, None);
        config.embedding.model = "/private/synthetic-model-path".into();
        spec.managed = Some(
            super::super::managed::ManagedRequest::from_config(
                &config,
                cortana_core::model_catalog::ModelTask::Embed,
            )
            .unwrap(),
        );
        update_state(
            &spec,
            &status,
            "restarting",
            None,
            0,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("synthetic-model-path")
        );
        spec.managed = None;
        update_state(
            &spec,
            &status,
            "starting",
            Some(43),
            0,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(read_status(&path).unwrap().children[0].model_alias, None);
    }

    #[test]
    fn generated_operational_log_is_bounded() {
        let tail = OperationalLog::default();
        for _ in 0..MAX_LOG_BYTES {
            tail.record("runtime process spawned");
        }
        let log = tail.read();
        assert!(log.len() <= MAX_LOG_BYTES);
    }

    #[cfg(unix)]
    #[test]
    fn persisted_supervisor_status_has_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("status directory");
        let path = directory.path().join("runtime").join("status.json");
        write_status(&path, &RuntimeStatus::default()).expect("persist status");
        assert_eq!(
            std::fs::metadata(path.parent().expect("status parent"))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[cfg(unix)]
    #[test]
    fn status_reader_rejects_symlink_files() {
        let directory = tempfile::tempdir().expect("status directory");
        let target = directory.path().join("target.json");
        let path = directory.path().join("runtime.json");
        std::fs::write(&target, b"{}").expect("write target");
        std::os::unix::fs::symlink(&target, &path).expect("symlink status");
        assert!(read_status(&path).is_err());
    }
}
