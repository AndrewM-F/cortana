use serde::Serialize;

use crate::{config::Config, service::ServiceObservation};

use super::{DoctorCheck, DoctorState};

#[derive(Debug, Serialize)]
pub struct DoctorServiceCheck {
    pub name: &'static str,
    pub code: &'static str,
    pub state: DoctorState,
}

pub(super) async fn inspect(config: &Config) -> (DoctorCheck, Vec<DoctorServiceCheck>) {
    let observations =
        crate::service::bounded_runtime_status(crate::supervisor::uses_local_service(config)).await;
    classify(observations, !cfg!(target_os = "windows"))
}

fn classify(
    observations: Vec<ServiceObservation>,
    require_pid: bool,
) -> (DoctorCheck, Vec<DoctorServiceCheck>) {
    let services: Vec<_> = observations
        .into_iter()
        .map(|(name, status)| {
            let (code, state) = match status {
                None => ("service_status_unavailable", DoctorState::NotChecked),
                Some(status) if status.name != name => {
                    ("service_status_unavailable", DoctorState::NotChecked)
                }
                Some(status) if !status.installed => ("service_not_installed", DoctorState::Failed),
                Some(status) if !status.loaded => ("service_not_running", DoctorState::Failed),
                Some(status) => match status.state.as_deref() {
                    Some("running") if !require_pid || status.pid.is_some_and(|pid| pid > 0) => {
                        ("service_running", DoctorState::Passed)
                    }
                    Some(
                        "waiting" | "ready" | "queued" | "stopped" | "disabled" | "inactive"
                        | "failed" | "activating" | "deactivating" | "dead" | "exited",
                    ) => ("service_not_running", DoctorState::Failed),
                    _ => ("service_status_unavailable", DoctorState::NotChecked),
                },
            };
            DoctorServiceCheck { name, code, state }
        })
        .collect();
    let (code, state) = if services
        .iter()
        .any(|service| service.state == DoctorState::Failed)
    {
        ("services_failed", DoctorState::Failed)
    } else if !services.is_empty()
        && services
            .iter()
            .all(|service| service.state == DoctorState::Passed)
    {
        ("services_healthy", DoctorState::Passed)
    } else {
        ("services_not_checked", DoctorState::NotChecked)
    };
    (DoctorCheck { code, state }, services)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{doctor::DoctorState, service::ServiceStatus};

    fn running(name: &'static str) -> ServiceStatus {
        ServiceStatus {
            name,
            label: "ai.cortana.synthetic",
            installed: true,
            loaded: true,
            state: Some("running".into()),
            pid: Some(123),
            last_exit_status: Some(0),
        }
    }

    #[test]
    fn service_diagnostics_require_every_requested_job_to_be_running() {
        let (check, jobs) = classify(
            vec![
                ("server", Some(running("server"))),
                ("embedding", Some(running("embedding"))),
            ],
            true,
        );
        assert_eq!(check.code, "services_healthy");
        assert_eq!(check.state, DoctorState::Passed);
        assert_eq!(jobs.len(), 2);
        let mut stopped = running("embedding");
        stopped.state = Some("waiting".into());
        stopped.pid = None;
        let (check, jobs) = classify(
            vec![
                ("server", Some(running("server"))),
                ("embedding", Some(stopped)),
            ],
            true,
        );
        assert_eq!(check.code, "services_failed");
        assert_eq!(check.state, DoctorState::Failed);
        assert_eq!(jobs[1].code, "service_not_running");
    }

    #[test]
    fn service_diagnostics_keep_unavailable_or_unrecognized_observations_unverified() {
        let mut unknown = running("server");
        unknown.state = Some("unrecognized-fixture-state".into());
        for observation in [None, Some(unknown)] {
            let (check, jobs) = classify(vec![("server", observation)], true);
            assert_eq!(check.code, "services_not_checked");
            assert_eq!(check.state, DoctorState::NotChecked);
            assert_eq!(jobs[0].code, "service_status_unavailable");
        }
        let mut missing_pid = running("server");
        missing_pid.pid = None;
        assert_eq!(
            classify(vec![("server", Some(missing_pid))], true).0.state,
            DoctorState::NotChecked
        );
        let mut zero_pid = running("server");
        zero_pid.pid = Some(0);
        assert_eq!(
            classify(vec![("server", Some(zero_pid))], true).0.state,
            DoctorState::NotChecked
        );
        assert_eq!(classify(Vec::new(), true).0.state, DoctorState::NotChecked);
    }

    #[test]
    fn service_diagnostics_accept_windows_running_tasks_without_a_reported_pid() {
        let mut task = running("server");
        task.pid = None;
        task.last_exit_status = Some(267009);
        assert_eq!(
            classify(vec![("server", Some(task))], false).0.state,
            DoctorState::Passed
        );
        let mut missing = running("server");
        missing.installed = false;
        missing.loaded = false;
        missing.state = None;
        let (check, jobs) = classify(vec![("server", Some(missing))], false);
        assert_eq!(check.state, DoctorState::Failed);
        assert_eq!(jobs[0].code, "service_not_installed");
    }
}
