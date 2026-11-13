use super::*;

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
    // Loading the configuration and token files is file I/O.
    let result = run_store(move || -> Result<AuthPolicy> {
        let mut config = Config::load(Some(&path))?;
        config.load_environment()?;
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
