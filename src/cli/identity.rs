use super::*;

pub(crate) fn manage_identity(
    config: &Config,
    store: &Store,
    action: &IdentityAction,
) -> Result<()> {
    use cortana::device_identity;
    let audit_max = config.auth.audit_max_events;
    match action {
        IdentityAction::Init { name } => {
            let outcome = device_identity::initialize(store, name, audit_max)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&outcome.local_device)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
            // Human-facing ceremony output stays on stderr so piped stdout
            // (the machine-readable device record) never captures the key.
            eprintln!(
                "\nRecovery key (store it outside this machine; it is never shown again):\n{}\n",
                outcome.recovery_key.expose()
            );
        }
        IdentityAction::Export {
            device_id,
            recovery_key_env,
        } => {
            let registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let mut exported = device_identity::export_device(&registry, device_id)?;
            if let Ok(recovery) = recovery_key_from_env(recovery_key_env) {
                device_identity::prove_export(&mut exported, &recovery)?;
            } else {
                eprintln!(
                    "{recovery_key_env} is not set: a new device can adopt this export, but a \
                     device that is already paired will refuse it"
                );
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&exported)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        IdentityAction::Adopt {
            from,
            recovery_key_env,
        } => {
            let raw = std::fs::read_to_string(from)
                .with_context(|| format!("failed to read device export {}", from.display()))?;
            let exported: device_identity::DeviceExport = serde_json::from_str(&raw)
                .with_context(|| format!("device export {} is not valid JSON", from.display()))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            let adopted =
                device_identity::adopt(store, &exported, &recovery, config.auth.audit_max_events)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&adopted)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        IdentityAction::Show => {
            let registry = device_identity::load(store)?.ok_or_else(|| {
                anyhow::anyhow!("device identity is not initialized; run `cortana identity init`")
            })?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "contract_version": registry.contract_version,
                    "key_hierarchy_version": registry.key_hierarchy_version,
                    "account_id": registry.account_id,
                    "root_generation": registry.root_generation,
                    "root_signing_fingerprint": registry.root_signing_public,
                    "devices": device_identity::trust_view(&registry),
                }))?
            );
        }
        IdentityAction::Enroll {
            name,
            recovery_key_env,
        } => {
            let mut registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            let enrolled =
                device_identity::enroll(store, &mut registry, &recovery, name, audit_max)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&enrolled)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        IdentityAction::Rotate {
            device_id,
            recovery_key_env,
        } => {
            let mut registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            let rotated = device_identity::rotate_device(
                store,
                &mut registry,
                &recovery,
                device_id,
                audit_max,
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&rotated)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        IdentityAction::Revoke { device_id } => {
            let mut registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let revoked =
                device_identity::revoke_device(store, &mut registry, device_id, audit_max)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&revoked)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        IdentityAction::Wipe { device_id } => {
            let mut registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let wiped = device_identity::wipe_device(store, &mut registry, device_id, audit_max)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&wiped)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        IdentityAction::Recover {
            recovery_key_env,
            new_recovery_key_env,
        } => {
            let mut registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            let fresh = recovery_key_from_env(new_recovery_key_env)?;
            device_identity::recover(store, &mut registry, &recovery, &fresh, audit_max)?;
            println!("identity material resealed under the new recovery key");
        }
        IdentityAction::RotateRoot { recovery_key_env } => {
            let mut registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            device_identity::rotate_root(store, &mut registry, &recovery, audit_max)?;
            println!("root rotated to generation {}", registry.root_generation);
        }
    }
    Ok(())
}
