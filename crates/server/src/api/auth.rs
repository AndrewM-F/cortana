use super::*;
use crate::auth::{
    ManagedPrincipalEdit, edit_managed_principal, managed_principals, validate_managed_user,
};
use axum::extract::Query;

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct AuthReloadResponse {
    reloaded: bool,
    requires_token: bool,
}

pub(super) async fn reload_auth(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<AuthReloadResponse>, ApiError> {
    let started = Instant::now();
    let _guard = state.auth_admin.lock().await;
    let Some(path) = state.auth_config_path.as_ref() else {
        record_audit(
            &state,
            &principal,
            "auth.reload",
            None,
            None,
            "failed",
            None,
            started,
        );
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "auth reload requires a file-backed configuration".into(),
        ));
    };
    let path = path.clone();
    let store = state.store.clone();
    // Loading the configuration and token files is file I/O.
    let result = run_store(move || -> Result<AuthPolicy> {
        let mut config = Config::load(Some(&path))?;
        config.load_environment()?;
        store.validate_gitlab_sources(&config)?;
        AuthPolicy::from_config_file_preferred(&config)
    })
    .await;
    let policy = match result {
        Ok(policy) => policy,
        Err(_error) => {
            record_audit(
                &state,
                &principal,
                "auth.reload",
                None,
                None,
                "failed",
                None,
                started,
            );
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "auth policy reload failed validation".into(),
            ));
        }
    };
    let requires_token = policy.requires_token();
    if let Err(error) = state.replace_auth_policy(policy) {
        record_audit(
            &state,
            &principal,
            "auth.reload",
            None,
            None,
            "failed",
            None,
            started,
        );
        return Err(ApiError::new(StatusCode::CONFLICT, error.to_string()));
    }
    record_audit(
        &state,
        &principal,
        "auth.reload",
        None,
        None,
        "succeeded",
        None,
        started,
    );
    Ok(Json(AuthReloadResponse {
        reloaded: true,
        requires_token,
    }))
}

#[derive(serde::Deserialize)]
pub(super) struct ManagedPrincipalFilter {
    user: Option<String>,
}

pub(super) async fn list_principals(
    State(state): State<AppState>,
    Query(filter): Query<ManagedPrincipalFilter>,
) -> Result<Response, ApiError> {
    if let Some(user) = filter.user.as_deref() {
        validate_managed_user(user)
            .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error.to_string()))?;
    }
    let path = principal_config_path(&state)?;
    let mut principals =
        run_store(move || Config::load(Some(&path)).map(|config| managed_principals(&config)))
            .await
            .map_err(|_| {
                ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "could not read managed principals".into(),
                )
            })?;
    if let Some(user) = filter.user.as_deref() {
        principals.retain(|principal| principal.user.as_deref() == Some(user));
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(principals)).into_response())
}

pub(super) async fn edit_principal(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(edit): Json<ManagedPrincipalEdit>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let path = principal_config_path(&state)?;
    let action = edit.audit_action();
    let guard = state.auth_admin.clone().lock_owned().await;
    let remote = state.auth_snapshot().remote_listener;
    let outcome = run_store(move || {
        // Keep the disk update and the live policy together if a caller disconnects.
        let _guard = guard;
        let outcome = edit_managed_principal(&path, edit, |policy| {
            state
                .store
                .validate_gitlab_sources(&Config::load(Some(&path))?)?;
            validate_listener_policy(remote, policy)
        })
        .and_then(|(policy, receipt)| {
            state.replace_auth_policy(policy)?;
            Ok(receipt)
        });
        record_audit(
            &state,
            &principal,
            action,
            None,
            None,
            if outcome.is_ok() {
                "succeeded"
            } else {
                "failed"
            },
            None,
            started,
        );
        outcome
    })
    .await;
    let receipt = outcome.map_err(|_| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "managed principal change was rejected".into(),
        )
    })?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(receipt)).into_response())
}

fn principal_config_path(state: &AppState) -> Result<std::path::PathBuf, ApiError> {
    state.auth_config_path.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "principal management requires a file-backed configuration".into(),
        )
    })
}
