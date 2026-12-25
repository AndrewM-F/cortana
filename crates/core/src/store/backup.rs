use super::*;

impl Store {
    pub fn integrity_check(&self) -> Result<()> {
        let reader = self.reader();
        let connection = reader.unchecked_transaction()?;
        // A pooled reader remembers the layout of a search index it has read.
        // FTS5 checks that against the newest commit when a table is opened,
        // but not for `integrity_check`, which then reports an index another
        // connection has written to since as damaged. So open both first.
        for table in ["chunks_fts", "memories_fts"] {
            connection
                .query_row(
                    &format!("SELECT rowid FROM {table} LIMIT 1"),
                    [],
                    |_| Ok(()),
                )
                .optional()?;
        }
        let result: String =
            connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        anyhow::ensure!(result == "ok", "database integrity check failed: {result}");
        Ok(())
    }

    pub fn backup(&self, destination: &Path) -> Result<()> {
        self.backup_with_publisher(destination, publish_verified_backup)
    }

    pub(super) fn backup_with_publisher(
        &self,
        destination: &Path,
        publish: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<()> {
        reject_database_symlinks(destination)?;
        anyhow::ensure!(
            !destination.exists(),
            "backup already exists: {}",
            destination.display()
        );
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = destination.with_extension(format!("{}.partial", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            // Queued audit rows belong in the snapshot.
            self.flush_audit()?;
            // VACUUM INTO only reads the source, so it runs on a pooled
            // reader and ingest keeps the writer while the copy is made.
            let connection = self.reader();
            connection.execute("VACUUM INTO ?1", [temporary.to_string_lossy().as_ref()])?;
            drop(connection);
            secure_file(&temporary)?;
            verify_database(&temporary)?;
            publish(&temporary, destination)?;
            Ok(())
        })();
        if result.is_err() && temporary.exists() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    pub fn verify(path: &Path) -> Result<()> {
        verify_database(path)
    }

    pub fn restore(database: &Path, source: &Path, recovery_backup: Option<&Path>) -> Result<()> {
        Self::restore_after_verification(database, source, recovery_backup, || Ok(()))
    }

    pub(super) fn restore_after_verification(
        database: &Path,
        source: &Path,
        recovery_backup: Option<&Path>,
        after_verification: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        reject_database_symlinks(database)?;
        reject_database_symlinks(source)?;
        if let Some(recovery) = recovery_backup {
            reject_database_symlinks(recovery)?;
        }
        // Pin verification and copying to one read snapshot. Stage the copy
        // before touching the destination, so source/destination aliases do not
        // hold a read lock while the destination or recovery backup is written.
        let source_connection = open_verified_database(source)?;
        let source_sync = inspect_sync_snapshot(&source_connection)
            .context("inspect sync state in restore source")?;
        let destination_sync = if database.exists() {
            database_sync_snapshot(database).with_context(|| {
                format!(
                    "cannot safely inspect existing database {}; restore refused before changing files",
                    database.display()
                )
            })?
        } else {
            SyncSnapshot::absent()
        };
        anyhow::ensure!(
            source_sync.consistent && destination_sync.consistent,
            "{SYNC_RESTORE_INCONSISTENT_MESSAGE}"
        );
        if let Some(device) = destination_sync.self_device.as_deref() {
            anyhow::ensure!(
                source_sync.self_device.as_deref() == Some(device),
                "{SYNC_RESTORE_IDENTITY_MESSAGE}"
            );
        }
        after_verification()?;
        let parent = database
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        // SQLite may create WAL or shared-memory sidecars beside the staged
        // database. A private temporary directory owns all of them, including
        // on early failure, rather than cleaning up only the main file.
        let staging_dir = tempfile::Builder::new()
            .prefix(".cortana-restore-")
            .tempdir_in(parent)
            .context("create restore staging directory")?;
        let staged = tempfile::Builder::new()
            .suffix(".sqlite3")
            .tempfile_in(staging_dir.path())
            .context("create restore staging file")?;
        {
            let mut staging_connection = Connection::open(staged.path())?;
            let backup =
                rusqlite::backup::Backup::new(&source_connection, &mut staging_connection)?;
            backup.run_to_completion(128, Duration::from_millis(10), None)?;
            drop(backup);
            let has_membership: bool = staging_connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master
                               WHERE type='table' AND name='gitlab_permission_snapshots')",
                [],
                |row| row.get(0),
            )?;
            if has_membership {
                staging_connection
                    .execute("UPDATE gitlab_permission_snapshots SET expires_at=NULL", [])?;
            }
        }
        drop(source_connection);
        if source_sync.self_device.is_some() {
            // A restore forks this device's journal history: IDs issued after
            // the backup was taken may already sit in peers' cursors and acks.
            // Fence the private staged copy so the replacement and the new
            // incarnation land together.
            let generation = source_sync
                .generation
                .max(destination_sync.generation)
                .saturating_add(1);
            fence_restored_snapshot(staged.path(), generation)?;
        }
        let staged_connection = open_verified_database(staged.path())?;
        if database.exists()
            && let Some(recovery) = recovery_backup
        {
            Self::open(database)?.backup(recovery)?;
        }
        let mut destination = Connection::open(database)?;
        let backup = rusqlite::backup::Backup::new(&staged_connection, &mut destination)?;
        backup.run_to_completion(128, Duration::from_millis(10), None)?;
        drop(backup);
        drop(destination);
        secure_database_files(database)?;
        verify_database(database)
    }
}

/// What a database image says about this device's sync identity.
struct SyncSnapshot {
    /// Identity blob and device id agree, and history implies an identity.
    /// False (unknown or partial) fails closed; a plain local-only image is
    /// consistent.
    consistent: bool,
    self_device: Option<String>,
    generation: i64,
}

impl SyncSnapshot {
    /// No database at all: nothing to be inconsistent with.
    fn absent() -> Self {
        Self {
            consistent: true,
            self_device: None,
            generation: 0,
        }
    }

    /// An image whose state could not be understood.
    fn unknown() -> Self {
        Self {
            consistent: false,
            ..Self::absent()
        }
    }
}

/// Inspect identity, restore generation, and history. Missing sync tables are
/// expected in legacy snapshots. A missing `meta` table is treated as unknown
/// rather than local-only, so it cannot bypass the checks.
fn inspect_sync_snapshot(connection: &Connection) -> Result<SyncSnapshot> {
    let has_meta: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
        [],
        |row| row.get(0),
    )?;
    if !has_meta {
        return Ok(SyncSnapshot::unknown());
    }
    let meta = |key: &str| -> Result<Option<String>> {
        Ok(connection
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
                row.get::<_, String>(0)
            })
            .optional()?)
    };
    let has_blob = meta(DEVICE_IDENTITY_META_KEY)?.is_some();
    let self_device = meta(SYNC_SELF_DEVICE_META_KEY)?;
    let generation = meta(SYNC_GENERATION_META_KEY)?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let mut has_history = false;
    for table in SYNC_STATE_TABLES {
        let table_exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |row| row.get(0),
        )?;
        if table_exists {
            // Table names come from the fixed allowlist above.
            let has_rows: bool = connection
                .query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM {table} LIMIT 1)"),
                    [],
                    |row| row.get(0),
                )
                .with_context(|| format!("inspect {table} restore state"))?;
            has_history |= has_rows;
        }
    }
    let consistent = has_blob == self_device.is_some() && (has_blob || !has_history);
    Ok(SyncSnapshot {
        consistent,
        self_device,
        generation,
    })
}

fn database_sync_snapshot(path: &Path) -> Result<SyncSnapshot> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open {} read-only for restore preflight", path.display()))?;
    connection.execute_batch("BEGIN")?;
    inspect_sync_snapshot(&connection)
}

/// Start a new journal incarnation in a staged restore image.
///
/// Journal IDs from the backup will be reused by changes made after the
/// restore, so peers must stop treating them as the same sequence. The image
/// keeps its imported watermarks and per-object cursors (they describe what
/// the backup really holds), but every acknowledgement of *its own* journal is
/// dropped: no peer has acknowledged anything in the new incarnation, so the
/// next export sends each peer the latest state of every object.
fn fence_restored_snapshot(staged: &Path, generation: i64) -> Result<()> {
    let mut connection = Connection::open(staged)
        .with_context(|| format!("open staged restore image {}", staged.display()))?;
    let transaction = connection.transaction()?;
    for (key, value) in [
        (
            SYNC_INCARNATION_META_KEY,
            uuid::Uuid::new_v4().simple().to_string(),
        ),
        (SYNC_GENERATION_META_KEY, generation.to_string()),
    ] {
        transaction.execute(
            "INSERT INTO meta(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
    }
    let has_watermarks: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sync_watermarks')",
        [],
        |row| row.get(0),
    )?;
    if has_watermarks {
        transaction.execute("UPDATE sync_watermarks SET acked_watermark=0", [])?;
    }
    transaction.commit()?;
    Ok(())
}

pub(super) fn publish_verified_backup(temporary: &Path, destination: &Path) -> Result<()> {
    publish_verified_backup_with_unlink(temporary, destination, |path| std::fs::remove_file(path))
}

pub(super) fn publish_verified_backup_with_unlink(
    temporary: &Path,
    destination: &Path,
    unlink: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<()> {
    // Both paths are in the same directory. Creating a hard link is atomic
    // and fails if another writer created the destination after our check.
    std::fs::hard_link(temporary, destination).with_context(|| {
        format!(
            "failed to publish backup without replacing {}",
            destination.display()
        )
    })?;
    unlink(temporary).with_context(|| {
        format!(
            "backup was published but temporary file could not be removed: {}",
            temporary.display()
        )
    })?;
    Ok(())
}
