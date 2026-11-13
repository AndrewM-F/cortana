use super::*;

impl Store {
    pub fn stats(&self) -> Result<StoreStats> {
        // Status and readiness are control-plane endpoints. Keep their
        // grouped full-corpus reads off the shared document-read connection
        // so a long retrieval cannot consume the readiness request deadline.
        let mut stats_connection = lock_recovering(&self.stats_connection, "store stats");
        let mut stats = cached_stats_snapshot(
            &mut stats_connection,
            StatsCacheKey::Owner,
            Self::read_stats_from_connection,
        )?;
        drop(stats_connection);
        // Hits this process counted but has not written yet.
        let (embedding_hits, query_hits) = self.cache_hits.pending_hits();
        stats.embedding_cache_hits += embedding_hits;
        stats.query_cache_hits += query_hits;
        Ok(stats)
    }

    pub(super) fn read_stats_from_connection(connection: &Connection) -> Result<StoreStats> {
        let documents =
            connection.query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))?;
        let embedding_fingerprint = connection
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let (embedding_cache_entries, embedding_cache_hits) = connection.query_row(
            "SELECT COUNT(*),COALESCE(SUM(hits),0) FROM embedding_cache",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (query_cache_entries, query_cache_hits) = connection.query_row(
            "SELECT COUNT(*),COALESCE(SUM(hits),0) FROM query_cache",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        // The chunk-count pass reads every chunk's vector-index entry, so it
        // also counts them (a separate COUNT(*) read the wide chunk index).
        let (sources, chunks) = source_stats(connection, None)?;
        let mut sync_statement = connection.prepare(
            "SELECT source,project,status,started_at,completed_at,documents,bytes,deleted,
                    progress_documents,progress_bytes,progress_updated_at,
                    budget_documents,budget_bytes,budget_seconds,
                    secret_documents_redacted,secret_documents_skipped
             FROM (
               SELECT sync_runs.*,
                      ROW_NUMBER() OVER (
                        PARTITION BY source,project
                        ORDER BY started_at DESC,rowid DESC
                      ) AS rank
               FROM sync_runs
             )
             WHERE rank=1
             ORDER BY project,source",
        )?;
        let sync_runs = sync_statement
            .query_map([], |row| {
                Ok(SourceSyncStats {
                    source: row.get(0)?,
                    project: row.get(1)?,
                    status: row.get(2)?,
                    started_at: row.get(3)?,
                    completed_at: row.get(4)?,
                    documents: row.get(5)?,
                    bytes: row.get(6)?,
                    deleted: row.get(7)?,
                    progress_documents: row.get(8)?,
                    progress_bytes: row.get(9)?,
                    progress_updated_at: row.get(10)?,
                    budget_documents: row.get(11)?,
                    budget_bytes: row.get(12)?,
                    budget_seconds: row.get(13)?,
                    secret_documents_redacted: row.get(14)?,
                    secret_documents_skipped: row.get(15)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(StoreStats {
            documents,
            chunks,
            embedding_fingerprint,
            embedding_cache_entries,
            embedding_cache_hits,
            query_cache_entries,
            query_cache_hits,
            sources,
            sync_runs,
        })
    }

    /// Scoped variant of [`Self::stats`] counting only ACL-visible documents
    /// and their sources. `allowed_sync_sources` carries the canonical
    /// (source, project) keys of ACL-visible configured sources so sync
    /// outcomes stay visible for authorized sources that have not indexed any
    /// documents yet; runs for sources outside both sets are omitted.
    pub fn stats_scoped(
        &self,
        principal_acl: &[String],
        allowed_sync_sources: &HashSet<(String, String)>,
    ) -> Result<StoreStats> {
        let key = scoped_stats_cache_key(principal_acl, allowed_sync_sources);
        let mut stats_connection = lock_recovering(&self.stats_connection, "store stats");
        let mut stats = cached_stats_snapshot(&mut stats_connection, key, |connection| {
            Self::read_scoped_stats_from_connection(connection, principal_acl, allowed_sync_sources)
        })?;
        drop(stats_connection);
        let (embedding_hits, query_hits) = self.cache_hits.pending_hits();
        stats.embedding_cache_hits += embedding_hits;
        stats.query_cache_hits += query_hits;
        Ok(stats)
    }

    fn read_scoped_stats_from_connection(
        connection: &Connection,
        principal_acl: &[String],
        allowed_sync_sources: &HashSet<(String, String)>,
    ) -> Result<StoreStats> {
        let embedding_fingerprint = connection
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let (embedding_cache_entries, embedding_cache_hits) = connection.query_row(
            "SELECT COUNT(*),COALESCE(SUM(hits),0) FROM embedding_cache",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (query_cache_entries, query_cache_hits) = connection.query_row(
            "SELECT COUNT(*),COALESCE(SUM(hits),0) FROM query_cache",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        let (sources, _) = source_stats(connection, Some(principal_acl))?;
        let documents = sources.iter().map(|source| source.documents).sum();
        let chunks = sources.iter().map(|source| source.chunks).sum();
        let allowed_sources = sources
            .iter()
            .map(|source| (source.source.clone(), source.project.clone()))
            .collect::<HashSet<_>>();
        let mut sync_statement = connection.prepare(
            "SELECT source,project,status,started_at,completed_at,documents,bytes,deleted,
                    progress_documents,progress_bytes,progress_updated_at,
                    budget_documents,budget_bytes,budget_seconds,
                    secret_documents_redacted,secret_documents_skipped
             FROM (
               SELECT sync_runs.*,
                      ROW_NUMBER() OVER (
                        PARTITION BY source,project
                        ORDER BY started_at DESC,rowid DESC
                      ) AS rank
               FROM sync_runs
             )
             WHERE rank=1
             ORDER BY project,source",
        )?;
        let sync_runs = sync_statement
            .query_map([], |row| {
                Ok(SourceSyncStats {
                    source: row.get(0)?,
                    project: row.get(1)?,
                    status: row.get(2)?,
                    started_at: row.get(3)?,
                    completed_at: row.get(4)?,
                    documents: row.get(5)?,
                    bytes: row.get(6)?,
                    deleted: row.get(7)?,
                    progress_documents: row.get(8)?,
                    progress_bytes: row.get(9)?,
                    progress_updated_at: row.get(10)?,
                    budget_documents: row.get(11)?,
                    budget_bytes: row.get(12)?,
                    budget_seconds: row.get(13)?,
                    secret_documents_redacted: row.get(14)?,
                    secret_documents_skipped: row.get(15)?,
                })
            })?
            .filter_map(|row| match row {
                Ok(sync) => {
                    let key = (sync.source.clone(), sync.project.clone());
                    if allowed_sources.contains(&key) || allowed_sync_sources.contains(&key) {
                        Some(Ok(sync))
                    } else {
                        None
                    }
                }
                Err(error) => Some(Err(error)),
            })
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(StoreStats {
            documents,
            chunks,
            embedding_fingerprint,
            embedding_cache_entries,
            embedding_cache_hits,
            query_cache_entries,
            query_cache_hits,
            sources,
            sync_runs,
        })
    }
}
