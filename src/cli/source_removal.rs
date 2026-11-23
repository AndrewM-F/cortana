use super::*;
use std::io::Write;

/// Config removal alone preserves evidence. A purge is an explicit, irreversible
/// store transaction; native memory and backups remain separately owned.
pub(crate) fn remove_source(config_path: &std::path::Path, action: &SourceAction) -> Result<()> {
    let SourceAction::Remove {
        name,
        purge,
        plan,
        expected_fingerprint,
    } = action;
    let parent = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let filename = config_path
        .file_name()
        .context("configuration needs a filename")?
        .to_string_lossy();
    let lock_path = parent.join(format!(".{filename}.lock"));
    anyhow::ensure!(
        !std::fs::symlink_metadata(&lock_path).is_ok_and(|m| m.file_type().is_symlink()),
        "configuration lock must not be a symlink"
    );
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let config_lock = options.open(lock_path)?;
    fs2::FileExt::lock_exclusive(&config_lock)?;
    anyhow::ensure!(
        !std::fs::symlink_metadata(config_path)?
            .file_type()
            .is_symlink(),
        "configuration must not be a symlink"
    );
    let body = std::fs::read_to_string(config_path)?;
    let config = Config::load(Some(config_path))?;
    let source = config
        .sources
        .iter()
        .find(|s| &s.name == name)
        .context("configured source was not found")?;
    let _sync_lock = SyncLock::acquire(&config.data_dir.join("sync.lock"))?;
    let store = if *purge {
        Some(Store::open(&config.database_path())?)
    } else {
        None
    };
    let corpus_revision = store
        .as_ref()
        .map(Store::corpus_revision)
        .transpose()?
        .unwrap_or(0);
    let incarnation = store
        .as_ref()
        .map(|store| store.meta_get(cortana::sync_engine::SYNC_INCARNATION_META))
        .transpose()?
        .flatten();
    let database_identity = if *purge {
        config.database_path().canonicalize()?
    } else {
        std::env::current_dir()?.join(config.database_path())
    };
    // Bind approval to the selected source, actual store and corpus snapshot,
    // as well as configuration. A sync or config edit requires a new preview.
    let configuration_fingerprint = cortana::local_lane::prefixed_sha256(
        format!(
            "{:?}\n{:?}\n{name}\n{corpus_revision}\n{incarnation:?}\n{body}",
            config_path.canonicalize()?,
            database_identity
        )
        .as_bytes(),
    );
    anyhow::ensure!(
        expected_fingerprint
            .as_ref()
            .is_none_or(|expected| expected == &configuration_fingerprint),
        "source configuration changed since the preview, or indexed evidence changed; run --purge --plan again"
    );
    if *plan {
        let store = store
            .as_ref()
            .context("source purge preview requires the store")?;
        let (documents, chunks) = store.source_evidence_counts(
            source.source.as_deref().unwrap_or(&source.name),
            &source.project,
        )?;
        println!(
            "{}",
            serde_json::json!({"source": name, "project": source.project, "documents": documents, "chunks": chunks, "configuration_fingerprint": configuration_fingerprint, "plan": true})
        );
        return Ok(());
    }
    let mut root: toml::Value = toml::from_str(&body)?;
    root.get_mut("sources")
        .and_then(toml::Value::as_array_mut)
        .context("configuration has no sources")?
        .retain(|s| s.get("name").and_then(toml::Value::as_str) != Some(name));
    if let Some(bindings) = root
        .get_mut("gitlab_projects")
        .and_then(toml::Value::as_table_mut)
    {
        bindings.remove(name);
    }
    let rendered = toml::to_string_pretty(&root)?;
    // Stage the replacement before deleting anything, to catch ordinary write
    // failures while all evidence is still intact.
    let temporary = parent.join(format!(".cortana-source-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(rendered.as_bytes())?;
        file.sync_all()?;
        drop(file);
        let deleted = if let Some(store) = store.as_ref() {
            store.purge_source_at_revision(
                source.source.as_deref().unwrap_or(&source.name),
                &source.project,
                expected_fingerprint.as_ref().map(|_| corpus_revision),
            )?
        } else {
            0
        };
        std::fs::rename(&temporary, config_path).context(
            "source operation completed but configuration replacement failed; retry removal",
        )?;
        // Windows does not support opening a directory this way. As with the
        // Desktop atomic-write helper, directory sync is best effort on Unix
        // after the replacement file itself has been synced successfully.
        #[cfg(unix)]
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        println!(
            "{}",
            serde_json::json!({"source": name, "project": source.project, "purged": purge, "deleted_documents": deleted, "indexed_data_retained": !purge})
        );
        Ok(())
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}
