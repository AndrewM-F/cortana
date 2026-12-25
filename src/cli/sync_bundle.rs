use super::*;

pub(crate) async fn manage_sync(
    config: &Config,
    store: &Store,
    action: &SyncBundleAction,
) -> Result<()> {
    use cortana::device_identity;
    let _ = config;
    match action {
        SyncBundleAction::Export {
            device_id,
            output,
            force,
            recovery_key_env,
            limit,
        } => {
            let registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            anyhow::ensure!(
                *force || !output.exists(),
                "bundle destination already exists: {}; rerun with --force",
                output.display()
            );
            reject_symlink_path(output)?;
            let export = store.sync_export_bundle(device_id, *limit)?;
            let (entries, up_to) = (&export.entries, export.up_to);
            let payload = export.payload(store.sync_self_device()?);
            let bundle = device_identity::seal_sync_bundle(
                store,
                &registry,
                &recovery,
                device_id,
                payload.to_string().as_bytes(),
            )?;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            configure_no_follow(&mut options);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options
                .open(output)
                .with_context(|| format!("failed to create sync bundle {}", output.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(&bundle)?;
            println!(
                "sync bundle wrote {} entries up to journal {} for {}: {}",
                entries.len(),
                up_to,
                device_id,
                output.display()
            );
        }
        SyncBundleAction::Import {
            input,
            recovery_key_env,
        } => {
            let registry = device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            let bundle = std::fs::read(input)
                .with_context(|| format!("failed to read sync bundle {}", input.display()))?;
            let (_, report) = import_bundle(store, &registry, &recovery, &bundle)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report)
                    .unwrap_or_else(|_| "{\"error\":\"serialization-failed\"}".into())
            );
        }
        SyncBundleAction::Status => {
            println!("{}", serde_json::to_string_pretty(&store.sync_status()?)?);
        }
        SyncBundleAction::Conflicts { limit } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&store.sync_list_conflicts(*limit)?)?
            );
        }
        SyncBundleAction::Quarantine { limit } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&store.sync_list_quarantine(*limit)?)?
            );
        }
        SyncBundleAction::Compact => {
            let removed = store.sync_compact()?;
            println!("compacted {removed} journal entries");
        }
        SyncBundleAction::Push {
            relay_url,
            device_id,
            recovery_key_env,
            token_env,
            limit,
        } => {
            let registry = cortana::device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            let token = std::env::var(token_env)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            let (export, bundle) = seal_page_within(
                store,
                &registry,
                &recovery,
                device_id,
                *limit,
                cortana::relay::BUNDLE_BYTE_LIMIT,
            )?;
            let (entries, up_to) = (&export.entries, export.up_to);
            let id = cortana::relay::push_bundle(relay_url, device_id, token.as_deref(), &bundle)
                .await?;
            println!(
                "pushed bundle {id} ({} entries up to journal {}) for {device_id}",
                entries.len(),
                up_to
            );
        }
        SyncBundleAction::Pull {
            relay_url,
            recovery_key_env,
            token_env,
        } => {
            let registry = cortana::device_identity::load(store)?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let recovery = recovery_key_from_env(recovery_key_env)?;
            let token = std::env::var(token_env)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            let self_device = store
                .sync_self_device()?
                .ok_or_else(|| anyhow::anyhow!("device identity is not initialized"))?;
            let bundles =
                cortana::relay::list_remote_bundles(relay_url, &self_device, token.as_deref())
                    .await?;
            let bundles_len = bundles.len();
            let mut failed = Vec::new();
            for bundle in bundles {
                // One unreadable or unimportable bundle must not block every
                // later one. It is left on the relay (only applied bundles are
                // deleted) so it can be inspected or retried.
                if let Err(error) = pull_one_bundle(
                    store,
                    &registry,
                    &recovery,
                    relay_url,
                    &self_device,
                    token.as_deref(),
                    bundle.id,
                )
                .await
                {
                    eprintln!(
                        "bundle {} could not be applied and was left on the relay: {error:#}",
                        bundle.id
                    );
                    failed.push(bundle.id);
                }
            }
            anyhow::ensure!(
                failed.is_empty(),
                "pull finished with {} of {bundles_len} bundles left on the relay: {failed:?}",
                failed.len()
            );
            println!("pull complete: {bundles_len} bundles processed");
        }
        SyncBundleAction::Resolve {
            conflict_id,
            keep_local,
        } => {
            store.sync_resolve_conflict(*conflict_id, !*keep_local)?;
            println!("conflict {conflict_id} resolved");
        }
    }
    Ok(())
}

/// Seals the next page for a device, sending fewer entries when the page would
/// exceed `byte_limit`: a relay refuses it whole, and the same page would be
/// refused again on every retry. A single entry over the limit is returned as
/// it is for the caller to report.
pub(crate) fn seal_page_within(
    store: &Store,
    registry: &cortana::device_identity::Registry,
    recovery: &str,
    device_id: &str,
    limit: usize,
    byte_limit: usize,
) -> Result<(cortana::sync_engine::SyncExport, Vec<u8>)> {
    let mut limit = limit;
    loop {
        let export = store.sync_export_bundle(device_id, limit)?;
        let bundle = cortana::device_identity::seal_sync_bundle(
            store,
            registry,
            recovery,
            device_id,
            export.payload(None).to_string().as_bytes(),
        )?;
        if bundle.len() <= byte_limit || export.entries.len() <= 1 {
            return Ok((export, bundle));
        }
        limit = export.entries.len() / 2;
    }
}

/// Opens a sealed bundle and applies it, returning the sending device and what
/// the import did.
fn import_bundle(
    store: &Store,
    registry: &cortana::device_identity::Registry,
    recovery: &str,
    bundle: &[u8],
) -> Result<(String, cortana::sync_engine::ApplyReport)> {
    let (header, payload_bytes) =
        cortana::device_identity::open_sync_bundle(store, registry, recovery, bundle)?;
    let sender_device = header
        .get("sender_device")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("bundle header is missing the sender"))?
        .to_string();
    let payload: serde_json::Value = serde_json::from_slice(&payload_bytes)?;
    let (entries, up_to, fence) = cortana::sync_engine::parse_sync_payload(&payload)?;
    let report = store.sync_import_bundle(&sender_device, fence.as_ref(), entries, up_to)?;
    if fence.is_none()
        && let Some(ack) = header
            .get("ack_for_peer")
            .and_then(serde_json::Value::as_i64)
    {
        // Bundles from binaries that predate restore fencing carry the ack only
        // in the header.
        store.sync_acknowledge_peer(&sender_device, ack)?;
    }
    Ok((sender_device, report))
}

#[allow(clippy::too_many_arguments)]
async fn pull_one_bundle(
    store: &Store,
    registry: &cortana::device_identity::Registry,
    recovery: &str,
    relay_url: &str,
    self_device: &str,
    token: Option<&str>,
    bundle_id: i64,
) -> Result<()> {
    let ciphertext =
        cortana::relay::fetch_remote_bundle(relay_url, self_device, bundle_id, token).await?;
    let (sender_device, report) = import_bundle(store, registry, recovery, &ciphertext)?;
    cortana::relay::delete_remote_bundle(relay_url, self_device, bundle_id, token).await?;
    println!(
        "applied bundle {}: applied {} acknowledged {} conflicts recorded {}",
        bundle_id, report.applied, report.acknowledged, report.conflicts_recorded_local
    );
    if report.peer_restored {
        println!(
            "peer {sender_device} was restored from a backup: its state was \
                 reconciled as a recovery; review conflicts with `sync-bundle conflicts`"
        );
    }
    if report.stale_replay {
        println!(
            "bundle {} from {sender_device} was an older copy of changes already \
                 applied: nothing changed",
            bundle_id
        );
    }
    if report.stale_incarnation {
        println!(
            "bundle {} from {sender_device} was queued before that peer was \
                 restored: its entries were reconciled as recovery candidates; review \
                 conflicts with `sync-bundle conflicts`",
            bundle_id
        );
    }
    if report.quarantined {
        println!(
            "bundle {} from {sender_device} contradicts what that peer already sent \
                 (it was likely rolled back outside a fenced restore): nothing was \
                 applied and the bundle is kept; inspect it with `sync-bundle quarantine`",
            bundle_id
        );
    }
    if report.quarantined_entries > 0 {
        println!(
            "bundle {} from {sender_device}: {} older entries this device cannot \
                 prove it received were kept, not applied; inspect them with \
                 `sync-bundle quarantine`",
            bundle_id, report.quarantined_entries
        );
    }
    if report.needs_resync {
        println!(
            "peer {sender_device} assumed this device holds changes it does not \
                 (this device was restored or lost a bundle): nothing was applied; push \
                 a bundle to {sender_device} so it resends from this device's watermark"
        );
    }
    Ok(())
}
