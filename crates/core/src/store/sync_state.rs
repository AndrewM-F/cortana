use super::*;

impl Store {
    pub fn begin_sync(
        &self,
        source: &str,
        project: &str,
        budget_documents: usize,
        budget_bytes: u64,
        budget_seconds: u64,
    ) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        transaction.execute(
            "INSERT INTO sync_runs(
               id,source,project,status,started_at,
               progress_updated_at,
               budget_documents,budget_bytes,budget_seconds)
             VALUES(?1,?2,?3,'running',?4,?4,?5,?6,?7)",
            params![
                id,
                source,
                project,
                Utc::now().to_rfc3339(),
                i64::try_from(budget_documents).unwrap_or(i64::MAX),
                i64::try_from(budget_bytes).unwrap_or(i64::MAX),
                i64::try_from(budget_seconds).unwrap_or(i64::MAX),
            ],
        )?;
        transaction.execute(
            "DELETE FROM sync_runs
             WHERE id IN (
               SELECT id FROM sync_runs
               WHERE source=?1 AND project=?2
               ORDER BY started_at DESC,rowid DESC
               LIMIT -1 OFFSET ?3
             )",
            params![
                source,
                project,
                i64::try_from(SYNC_RUNS_PER_SOURCE).unwrap_or(i64::MAX)
            ],
        )?;
        transaction.commit()?;
        Ok(id)
    }

    pub fn finish_sync(
        &self,
        id: &str,
        status: SyncRunStatus,
        documents: Option<usize>,
        bytes: Option<u64>,
        deleted: Option<usize>,
    ) -> Result<()> {
        let connection = self.writer();
        let changed = connection.execute(
            "UPDATE sync_runs
             SET status=?2,completed_at=?3,documents=?4,bytes=?5,deleted=?6,
                 progress_documents=COALESCE(?4,progress_documents),
                 progress_bytes=COALESCE(?5,progress_bytes),
                 progress_updated_at=?3
             WHERE id=?1 AND status='running'",
            params![
                id,
                status.as_str(),
                Utc::now().to_rfc3339(),
                documents.map(|value| i64::try_from(value).unwrap_or(i64::MAX)),
                bytes.map(|value| i64::try_from(value).unwrap_or(i64::MAX)),
                deleted.map(|value| i64::try_from(value).unwrap_or(i64::MAX)),
            ],
        )?;
        anyhow::ensure!(changed == 1, "sync run is missing or already completed");
        Ok(())
    }

    /// Persist bounded in-flight progress for an active source run. This is
    /// metadata-only: it never changes indexed documents and is safe to
    /// expose through status, MCP, and the Desktop control plane.
    pub fn update_sync_progress(&self, id: &str, documents: usize, bytes: u64) -> Result<()> {
        let connection = self.writer();
        let changed = connection.execute(
            "UPDATE sync_runs
             SET progress_documents=?2,progress_bytes=?3,progress_updated_at=?4
             WHERE id=?1 AND status='running'",
            params![
                id,
                i64::try_from(documents).unwrap_or(i64::MAX),
                i64::try_from(bytes).unwrap_or(i64::MAX),
                Utc::now().to_rfc3339(),
            ],
        )?;
        anyhow::ensure!(changed == 1, "sync run is missing or already completed");
        Ok(())
    }

    /// Accumulate metadata-only secret-scan document counts for an active run.
    pub fn record_sync_secret_scan(&self, id: &str, redacted: usize, skipped: usize) -> Result<()> {
        if redacted == 0 && skipped == 0 {
            return Ok(());
        }
        let connection = self.writer();
        let changed = connection.execute(
            "UPDATE sync_runs
             SET secret_documents_redacted=secret_documents_redacted+?2,
                 secret_documents_skipped=secret_documents_skipped+?3
             WHERE id=?1 AND status='running'",
            params![
                id,
                i64::try_from(redacted).unwrap_or(i64::MAX),
                i64::try_from(skipped).unwrap_or(i64::MAX),
            ],
        )?;
        anyhow::ensure!(changed == 1, "sync run is missing or already completed");
        Ok(())
    }

    /// Recover sync runs left `running` by an interrupted process.
    ///
    /// Marks every still-`running` run as `cancelled` with a completion
    /// timestamp. Completed and failed runs are left untouched, including any
    /// recorded outcome counters and completion timestamps.
    /// Callers must hold the global sync lock first so no live sync can own the
    /// affected records. This is metadata-only: it never touches document,
    /// chunk, or index data, and it does not delete run history or alter the
    /// per-source retention bound. Returns the number of recovered runs.
    pub fn recover_interrupted_syncs(&self) -> Result<usize> {
        let connection = self.writer();
        let changed = connection.execute(
            "UPDATE sync_runs
             SET status=?1,completed_at=?2,progress_updated_at=?2
             WHERE status='running'",
            params![SyncRunStatus::Cancelled.as_str(), Utc::now().to_rfc3339()],
        )?;
        Ok(changed)
    }

    /// Write-side connection for the sync engine, which owns its transactions.
    #[cfg(test)]
    pub(crate) fn sync_write_connection(&self) -> &std::sync::Mutex<Connection> {
        &self.connection
    }

    /// Enforce tenant data-plane quotas inside the caller's transaction.
    ///
    /// Only tenant data planes carry the marker bounds; local stores have no
    /// quota meta and pay one lookup. New documents count against the
    /// document quota through the maintained `tenant.documents` count (see
    /// [`tenant_document_count`]); storage accounting tracks content bytes
    /// incrementally so updates and deletions correct the running total.
    pub(crate) fn enforce_tenant_quota(
        transaction: &Transaction<'_>,
        document_id: &str,
        incoming_bytes: u64,
    ) -> Result<()> {
        let meta_value = |key: &str| -> Option<u64> {
            transaction
                .prepare_cached("SELECT value FROM meta WHERE key = ?1")
                .and_then(|mut statement| {
                    statement.query_row(params![key], |row| row.get::<_, String>(0))
                })
                .ok()
                .and_then(|value| value.parse().ok())
        };
        let Some(max_documents) = meta_value("tenant.max_documents") else {
            return Ok(());
        };
        let exists: bool = transaction
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM documents WHERE id = ?1)")?
            .query_row(params![document_id], |row| row.get(0))
            .unwrap_or(false);
        if !exists {
            let count = tenant_document_count(transaction)?;
            if count >= max_documents {
                bail!("tenant document quota exceeded: {count} of {max_documents} documents");
            }
            put_tenant_document_count(transaction, count + 1)?;
        }
        let Some(storage_quota) = meta_value("tenant.storage_quota_bytes") else {
            return Ok(());
        };
        let old_bytes: u64 = transaction
            .query_row(
                "SELECT COALESCE(octet_length(content), 0) FROM documents WHERE id = ?1",
                params![document_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .unsigned_abs();
        let used: u64 = meta_value("tenant.bytes_used").unwrap_or(0);
        let new_used = used
            .saturating_add(incoming_bytes)
            .saturating_sub(old_bytes);
        if new_used > storage_quota {
            bail!("tenant storage quota exceeded: {new_used} of {storage_quota} bytes");
        }
        transaction.execute(
            "INSERT INTO meta(key, value) VALUES('tenant.bytes_used', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![new_used.to_string()],
        )?;
        Ok(())
    }

    /// Correct the tenant byte accounting and document count before a
    /// document is deleted. Nothing changes when it does not exist.
    pub(crate) fn release_tenant_bytes(
        transaction: &Transaction<'_>,
        document_id: &str,
    ) -> Result<()> {
        let marked: bool = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM meta WHERE key = 'tenant.max_documents')",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !marked {
            return Ok(());
        }
        let Some(freed) = transaction
            .prepare_cached(
                "SELECT COALESCE(octet_length(content), 0) FROM documents WHERE id = ?1",
            )?
            .query_row(params![document_id], |row| row.get::<_, i64>(0))
            .optional()?
            .map(i64::unsigned_abs)
        else {
            return Ok(());
        };
        let count = tenant_document_count(transaction)?;
        put_tenant_document_count(transaction, count.saturating_sub(1))?;
        let used: u64 = transaction
            .query_row(
                "SELECT value FROM meta WHERE key = 'tenant.bytes_used'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let new_used = used.saturating_sub(freed);
        transaction.execute(
            "INSERT INTO meta(key, value) VALUES('tenant.bytes_used', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![new_used.to_string()],
        )?;
        Ok(())
    }
}

/// The document count of a tenant data plane, kept in `tenant.documents` so
/// the document quota is checked without counting the documents table on
/// every new document. Every write path that adds a document checks the
/// quota and every delete path releases its bytes, and both adjust the
/// count in the writing transaction; `Store::open` recounts it, which
/// repairs any drift from a writer that does not (an older binary, raw
/// SQL). A missing count is taken from the table once.
pub(super) fn tenant_document_count(connection: &Connection) -> Result<u64> {
    let stored = connection
        .prepare_cached("SELECT value FROM meta WHERE key='tenant.documents'")?
        .query_row([], |row| row.get::<_, String>(0))
        .optional()?
        .and_then(|value| value.parse::<u64>().ok());
    match stored {
        Some(count) => Ok(count),
        None => Ok(connection
            .query_row("SELECT COUNT(*) FROM documents", [], |row| {
                row.get::<_, i64>(0)
            })?
            .unsigned_abs()),
    }
}

fn put_tenant_document_count(connection: &Connection, count: u64) -> Result<()> {
    connection
        .prepare_cached(
            "INSERT INTO meta(key, value) VALUES('tenant.documents', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )?
        .execute([count.to_string()])?;
    Ok(())
}

/// Recount `tenant.documents` on a tenant data plane, writing only when it
/// changed. Counting walks the smallest documents index (a few ms at a
/// million documents), once per open.
pub(super) fn recount_tenant_documents(connection: &Connection) -> Result<()> {
    let marked: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE key='tenant.max_documents')",
        [],
        |row| row.get(0),
    )?;
    if !marked {
        return Ok(());
    }
    connection.execute(
        "INSERT INTO meta(key,value) SELECT 'tenant.documents',CAST(count(*) AS TEXT) FROM documents
         WHERE true
         ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE value IS NOT excluded.value",
        [],
    )?;
    Ok(())
}
