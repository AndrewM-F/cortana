use super::*;

impl Store {
    pub fn ensure_fingerprint(&self, fingerprint: &str) -> Result<()> {
        let connection = self.connection.lock().expect("store lock poisoned");
        let current: Option<String> = connection
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(index_fingerprint) = current.as_deref().filter(|value| *value != fingerprint) {
            bail!(
                "embedding model differs from this index (index: {index_fingerprint}; configured: {fingerprint}); rebuild into a new generation"
            );
        }
        connection.execute(
            "INSERT OR IGNORE INTO meta(key,value) VALUES('embedding_fingerprint',?1)",
            [fingerprint],
        )?;
        Ok(())
    }

    /// Adopt a reviewed embedding generation without touching indexed documents.
    ///
    /// This is intentionally stricter than `ensure_fingerprint`: callers must
    /// name the exact generation currently stored in the index. The operation
    /// invalidates derived caches because their vectors were produced under the
    /// old generation, while leaving documents and their stored vectors in
    /// place for an explicit operator-approved migration.
    pub fn migrate_embedding_fingerprint(&self, from: &str, to: &str) -> Result<()> {
        anyhow::ensure!(
            !from.trim().is_empty(),
            "source embedding fingerprint is empty"
        );
        anyhow::ensure!(
            !to.trim().is_empty(),
            "target embedding fingerprint is empty"
        );
        anyhow::ensure!(
            from != to,
            "source and target embedding generations are identical"
        );

        let mut connection = self.connection.lock().expect("store lock poisoned");
        let transaction = connection.transaction()?;
        let current: Option<String> = transaction
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            bail!(
                "the index has no embedding generation; initialize it with the configured provider first"
            );
        };
        anyhow::ensure!(
            current == from,
            "embedding generation changed while preparing migration (expected: {from}; actual: {current})"
        );
        let changed = transaction.execute(
            "UPDATE meta SET value=?1 WHERE key='embedding_fingerprint' AND value=?2",
            params![to, from],
        )?;
        anyhow::ensure!(
            changed == 1,
            "embedding generation migration did not update the index"
        );
        transaction.execute("DELETE FROM embedding_cache", [])?;
        transaction.execute("DELETE FROM query_cache", [])?;
        transaction.commit()?;
        Ok(())
    }

    /// Prepare an atomic, full-corpus embedding rebuild.
    ///
    /// New vectors are staged separately from the live chunk vectors. The
    /// active generation is not changed until `commit_embedding_rebuild`
    /// verifies that every chunk has a replacement vector, so an interrupted
    /// provider call leaves the old index usable.
    pub fn begin_embedding_rebuild(&self, from: &str, to: &str) -> Result<usize> {
        anyhow::ensure!(
            !from.trim().is_empty(),
            "source embedding fingerprint is empty"
        );
        anyhow::ensure!(
            !to.trim().is_empty(),
            "target embedding fingerprint is empty"
        );
        anyhow::ensure!(
            from != to,
            "source and target embedding generations are identical"
        );

        let mut connection = self.connection.lock().expect("store lock poisoned");
        let transaction = connection.transaction()?;
        let current: Option<String> = transaction
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            bail!(
                "the index has no embedding generation; initialize it with the configured provider first"
            );
        };
        anyhow::ensure!(
            current == from,
            "embedding generation changed while preparing rebuild (expected: {from}; actual: {current})"
        );
        let chunks: i64 =
            transaction.query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))?;
        transaction.execute(
            "CREATE TABLE IF NOT EXISTS embedding_rebuild(
               chunk_id TEXT PRIMARY KEY,
               embedding_blob BLOB NOT NULL
             )",
            [],
        )?;
        transaction.execute("DELETE FROM embedding_rebuild", [])?;
        transaction.commit()?;
        Ok(usize::try_from(chunks).unwrap_or(usize::MAX))
    }

    /// Return a stable, bounded page of chunk text for an embedding rebuild.
    pub fn embedding_rebuild_chunks(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        let connection = self.connection.lock().expect("store lock poisoned");
        let mut statement = connection.prepare(
            "SELECT id,content FROM chunks
             WHERE (?1 IS NULL OR id>?1)
             ORDER BY id LIMIT ?2",
        )?;
        let rows = statement.query_map(
            params![after_id, i64::try_from(limit.max(1)).unwrap_or(i64::MAX)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Stage replacement vectors without changing the live index.
    pub fn stage_embedding_rebuild(&self, vectors: &[(String, Vec<f32>)]) -> Result<()> {
        let mut connection = self.connection.lock().expect("store lock poisoned");
        let transaction = connection.transaction()?;
        for (chunk_id, embedding) in vectors {
            anyhow::ensure!(
                !embedding.is_empty(),
                "embedding rebuild produced an empty vector"
            );
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM chunks WHERE id=?1)",
                [chunk_id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(exists, "embedding rebuild referenced an unknown chunk");
            transaction.execute(
                "INSERT INTO embedding_rebuild(chunk_id,embedding_blob) VALUES(?1,?2)
                 ON CONFLICT(chunk_id) DO UPDATE SET embedding_blob=excluded.embedding_blob",
                params![chunk_id, encode_embedding(embedding)],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Atomically install staged vectors and adopt the target generation.
    pub fn commit_embedding_rebuild(&self, from: &str, to: &str) -> Result<usize> {
        let mut connection = self.connection.lock().expect("store lock poisoned");
        let transaction = connection.transaction()?;
        let current: Option<String> = transaction
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        anyhow::ensure!(
            current.as_deref() == Some(from),
            "embedding generation changed while committing rebuild"
        );
        let total: i64 =
            transaction.query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))?;
        let staged: i64 =
            transaction.query_row("SELECT COUNT(*) FROM embedding_rebuild", [], |row| {
                row.get(0)
            })?;
        anyhow::ensure!(
            staged == total,
            "embedding rebuild is incomplete: staged {staged} of {total} chunks"
        );
        let changed = transaction.execute(
            "UPDATE chunks SET embedding_json='[]',embedding_blob=(
                 SELECT embedding_blob FROM embedding_rebuild
                 WHERE embedding_rebuild.chunk_id=chunks.id
             )",
            [],
        )?;
        anyhow::ensure!(
            i64::try_from(changed).unwrap_or(i64::MAX) == total,
            "embedding rebuild updated an unexpected number of chunks"
        );
        let generation_changed = transaction.execute(
            "UPDATE meta SET value=?1 WHERE key='embedding_fingerprint' AND value=?2",
            params![to, from],
        )?;
        anyhow::ensure!(
            generation_changed == 1,
            "embedding generation rebuild did not update the index"
        );
        transaction.execute("DELETE FROM embedding_cache", [])?;
        transaction.execute("DELETE FROM query_cache", [])?;
        bump_corpus_revision(&transaction)?;
        transaction.execute("DROP TABLE embedding_rebuild", [])?;
        transaction.commit()?;
        Ok(usize::try_from(total).unwrap_or(usize::MAX))
    }

    /// Remove a staged rebuild after a provider or validation failure.
    pub fn discard_embedding_rebuild(&self) -> Result<()> {
        let connection = self.connection.lock().expect("store lock poisoned");
        connection.execute("DROP TABLE IF EXISTS embedding_rebuild", [])?;
        Ok(())
    }

    pub fn cached_embedding(&self, fingerprint: &str, content: &str) -> Result<Option<Vec<f32>>> {
        self.cached_embedding_with_dimension(fingerprint, content, None)
    }

    /// Read an embedding only when it satisfies the provider's explicit dimension contract.
    /// A rejected row is evicted only if its bytes are still the ones observed here, so a
    /// concurrent repair cannot be removed by a stale reader.
    pub fn cached_embedding_with_dimension(
        &self,
        fingerprint: &str,
        content: &str,
        expected_dimension: Option<usize>,
    ) -> Result<Option<Vec<f32>>> {
        anyhow::ensure!(
            expected_dimension != Some(0),
            "expected embedding dimension must be greater than zero"
        );
        let hash = hex_digest(content.as_bytes());
        let connection = self.connection.lock().expect("store lock poisoned");
        let value: Option<(Option<Vec<u8>>, String)> = connection
            .query_row(
                "SELECT embedding_blob,embedding_json FROM embedding_cache
                 WHERE fingerprint=?1 AND content_hash=?2",
                params![fingerprint, hash],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((blob, json)) = value else {
            return Ok(None);
        };
        let decoded: Result<Vec<f32>> = match blob.as_deref() {
            Some(bytes) => decode_embedding(bytes),
            None => serde_json::from_str(&json).map_err(Into::into),
        };
        let vector = match decoded {
            Ok(vector) if embedding_is_compatible(&vector, expected_dimension) => vector,
            _ => {
                // Evict only the bytes we actually read: another process may
                // have repaired this entry between the read and the delete.
                evict_embedding_if_unchanged(
                    &connection,
                    fingerprint,
                    &hash,
                    blob.as_deref(),
                    &json,
                )?;
                return Ok(None);
            }
        };
        optional_write(&connection, || {
            connection.execute(
                "UPDATE embedding_cache SET hits=hits+1,last_used_at=?3
                 WHERE fingerprint=?1 AND content_hash=?2",
                params![fingerprint, hash, Utc::now().to_rfc3339()],
            )
        })?;
        Ok(Some(vector))
    }

    /// Atomically cache a provider batch. Existing entries that satisfy the explicit dimension
    /// contract win over a result computed after a cache miss, which prevents a slower repair
    /// from overwriting a newer valid repair. Returns the vectors selected for the batch, or
    /// `None` when the best-effort cache write could not acquire SQLite's write lock.
    pub fn cache_embeddings_if_available_with_dimension(
        &self,
        fingerprint: &str,
        embeddings: &[(&str, &[f32])],
        expected_dimension: Option<usize>,
    ) -> Result<Option<Vec<Vec<f32>>>> {
        anyhow::ensure!(
            expected_dimension != Some(0),
            "expected embedding dimension must be greater than zero"
        );
        for (_, embedding) in embeddings {
            anyhow::ensure!(
                embedding_is_compatible(embedding, expected_dimension),
                "embedding does not satisfy the nonempty, finite dimension contract"
            );
        }
        if embeddings.is_empty() {
            return Ok(Some(Vec::new()));
        }

        let mut connection = self.connection.lock().expect("store lock poisoned");
        connection.busy_timeout(Duration::ZERO)?;
        let result = (|| -> rusqlite::Result<Vec<Vec<f32>>> {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut selected = Vec::with_capacity(embeddings.len());
            let now = Utc::now().to_rfc3339();
            for (content, embedding) in embeddings {
                let hash = hex_digest(content.as_bytes());
                let cached: Option<(Option<Vec<u8>>, String)> = transaction
                    .query_row(
                        "SELECT embedding_blob,embedding_json FROM embedding_cache
                         WHERE fingerprint=?1 AND content_hash=?2",
                        params![fingerprint, hash],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let compatible = cached.and_then(|(blob, json)| {
                    let decoded = match blob.as_deref() {
                        Some(bytes) => decode_embedding(bytes).ok(),
                        None => serde_json::from_str(&json).ok(),
                    }?;
                    embedding_is_compatible(&decoded, expected_dimension).then_some(decoded)
                });
                if let Some(vector) = compatible {
                    transaction.execute(
                        "UPDATE embedding_cache SET hits=hits+1,last_used_at=?3
                         WHERE fingerprint=?1 AND content_hash=?2",
                        params![fingerprint, hash, now],
                    )?;
                    selected.push(vector);
                    continue;
                }

                transaction.execute(
                    "INSERT INTO embedding_cache(
                       fingerprint,content_hash,embedding_json,embedding_blob,hits,created_at,last_used_at)
                     VALUES(?1,?2,'[]',?3,0,?4,?4)
                     ON CONFLICT(fingerprint,content_hash) DO UPDATE SET
                       embedding_json='[]',embedding_blob=excluded.embedding_blob,
                       last_used_at=excluded.last_used_at",
                    params![fingerprint, hash, encode_embedding(embedding), now],
                )?;
                selected.push(embedding.to_vec());
            }
            transaction.commit()?;
            Ok(selected)
        })();
        let timeout_reset = connection.busy_timeout(DATABASE_BUSY_TIMEOUT);
        if let Err(error) = timeout_reset {
            return Err(error.into());
        }
        match result {
            Ok(vectors) => Ok(Some(vectors)),
            Err(error)
                if matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn cache_embedding(
        &self,
        fingerprint: &str,
        content: &str,
        embedding: &[f32],
    ) -> Result<()> {
        let connection = self.connection.lock().expect("store lock poisoned");
        cache_embedding_with_connection(&connection, fingerprint, content, embedding)
    }

    pub fn cache_embedding_if_available(
        &self,
        fingerprint: &str,
        content: &str,
        embedding: &[f32],
    ) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let connection = self.connection.lock().expect("store lock poisoned");
        optional_write(&connection, || {
            connection.execute(
                "INSERT INTO embedding_cache(
                   fingerprint,content_hash,embedding_json,embedding_blob,hits,created_at,last_used_at)
                 VALUES(?1,?2,'[]',?3,0,?4,?4)
                 ON CONFLICT(fingerprint,content_hash) DO UPDATE SET
                   embedding_json='[]',embedding_blob=excluded.embedding_blob,
                   last_used_at=excluded.last_used_at",
                params![
                    fingerprint,
                    hex_digest(content.as_bytes()),
                    encode_embedding(embedding),
                    now
                ],
            )
        })
        .map(|result| result.is_some())
    }

    pub fn prune_embedding_cache(&self, max_entries: usize) -> Result<usize> {
        let connection = self.connection.lock().expect("store lock poisoned");
        let count: i64 =
            connection.query_row("SELECT COUNT(*) FROM embedding_cache", [], |row| row.get(0))?;
        let maximum = i64::try_from(max_entries).unwrap_or(i64::MAX);
        let remove = (count - maximum).max(0);
        if remove == 0 {
            return Ok(0);
        }
        let deleted = connection.execute(
            "DELETE FROM embedding_cache WHERE rowid IN (
               SELECT rowid FROM embedding_cache
               ORDER BY last_used_at ASC,created_at ASC LIMIT ?1
             )",
            [remove],
        )?;
        Ok(deleted)
    }
}
