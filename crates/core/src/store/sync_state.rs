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
        let mut connection = self.connection.lock().expect("store lock poisoned");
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
        let connection = self.connection.lock().expect("store lock poisoned");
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
        let connection = self.connection.lock().expect("store lock poisoned");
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
        let connection = self.connection.lock().expect("store lock poisoned");
        let changed = connection.execute(
            "UPDATE sync_runs
             SET status=?1,completed_at=?2,progress_updated_at=?2
             WHERE status='running'",
            params![SyncRunStatus::Cancelled.as_str(), Utc::now().to_rfc3339()],
        )?;
        Ok(changed)
    }

    /// Write-side connection for the sync engine, which owns its transactions.
    pub(crate) fn sync_write_connection(&self) -> &std::sync::Mutex<Connection> {
        &self.connection
    }

    /// Enforce tenant data-plane quotas inside the caller's transaction.
    ///
    /// Only tenant data planes carry the marker bounds; local stores have no
    /// quota meta and pay nothing. New documents count against the document
    /// quota; storage accounting tracks content bytes incrementally so
    /// updates and deletions correct the running total.
    pub(crate) fn enforce_tenant_quota(
        transaction: &Transaction<'_>,
        document_id: &str,
        incoming_bytes: u64,
    ) -> Result<()> {
        let meta_value = |key: &str| -> Option<u64> {
            transaction
                .query_row(
                    "SELECT value FROM meta WHERE key = ?1",
                    params![key],
                    |row| row.get::<_, String>(0),
                )
                .ok()
                .and_then(|value| value.parse().ok())
        };
        let Some(max_documents) = meta_value("tenant.max_documents") else {
            return Ok(());
        };
        let exists: bool = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM documents WHERE id = ?1)",
                params![document_id],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if !exists {
            let count: i64 =
                transaction.query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))?;
            if count as u64 >= max_documents {
                bail!("tenant document quota exceeded: {count} of {max_documents} documents");
            }
        }
        let Some(storage_quota) = meta_value("tenant.storage_quota_bytes") else {
            return Ok(());
        };
        let old_bytes: u64 = transaction
            .query_row(
                "SELECT COALESCE(length(content), 0) FROM documents WHERE id = ?1",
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

    /// Correct the tenant byte accounting after a document deletion.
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
        let freed: u64 = transaction
            .query_row(
                "SELECT COALESCE(length(content), 0) FROM documents WHERE id = ?1",
                params![document_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .unsigned_abs();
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
