use super::*;

/// Matches a document `d` that came from a paired device and was never indexed
/// here: another device made its latest version and it has no chunks. Two
/// devices can use one source name for different folders, so a source sync
/// here says nothing about such a document. Its own device deletes it.
const ONLY_FROM_PEER: &str = "(NOT EXISTS(SELECT 1 FROM chunks c WHERE c.document_id=d.id)
     AND COALESCE((SELECT j.origin_device FROM sync_journal j
                   WHERE j.object_kind='document' AND j.object_id=d.id
                   ORDER BY j.revision DESC LIMIT 1)
                  <>(SELECT value FROM meta WHERE key='sync.self_device'),0))";

fn clear_emptied(connection: &Connection, source: &str, project: &str) -> Result<()> {
    connection.execute(
        "DELETE FROM emptied_sources WHERE source=?1 AND project=?2",
        params![source, project],
    )?;
    Ok(())
}

impl Store {
    pub fn source_evidence_counts(&self, source: &str, project: &str) -> Result<(usize, usize)> {
        self.reader().query_row(
            "SELECT COUNT(*),COALESCE(SUM((SELECT COUNT(*) FROM chunks c WHERE c.document_id=d.id)),0) FROM documents d WHERE d.source=?1 AND d.project=?2",
            params![source, project], |row| Ok((
                usize::try_from(row.get::<_, i64>(0)?).unwrap_or(usize::MAX),
                usize::try_from(row.get::<_, i64>(1)?).unwrap_or(usize::MAX),
            )),
        ).map_err(Into::into)
    }

    /// Explicitly delete one source's evidence in one workspace. Derived
    /// tables cascade from documents; FTS needs explicit row deletion.
    /// Memory, backups and evidence in other scopes are deliberately retained.
    pub fn purge_source(&self, source: &str, project: &str) -> Result<usize> {
        self.purge_source_at_revision(source, project, None)
    }

    pub fn purge_source_at_revision(
        &self,
        source: &str,
        project: &str,
        expected_revision: Option<u64>,
    ) -> Result<usize> {
        anyhow::ensure!(
            !source.is_empty() && !project.is_empty(),
            "purge needs an exact source and workspace"
        );
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        if let Some(expected) = expected_revision {
            let revision: String = transaction.query_row(
                "SELECT value FROM meta WHERE key='corpus_revision'",
                [],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                revision.parse::<u64>()? == expected,
                "source evidence changed since the preview; preview again"
            );
        }
        let ids = {
            let mut statement =
                transaction.prepare("SELECT id FROM documents WHERE source=?1 AND project=?2")?;
            statement
                .query_map(params![source, project], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        delete_documents_chunk_fts(&transaction, &ids)?;
        for id in &ids {
            Self::release_tenant_bytes(&transaction, id)?;
            transaction.execute("DELETE FROM documents WHERE id=?1", [id])?;
            crate::sync_engine::journal_in_transaction(&transaction, "document", id)?;
        }
        // Caches are rebuildable and not source-scoped. Clear them rather than
        // retaining deleted content or vectors under a content hash.
        transaction.execute("DELETE FROM query_cache", [])?;
        transaction.execute("DELETE FROM embedding_cache", [])?;
        bump_corpus_revision(&transaction)?;
        anyhow::ensure!(
            record_audit_in_transaction(
                &transaction,
                "owner",
                "source.purge",
                Some(project),
                Some(source),
                "succeeded",
                Some(ids.len()),
                DEFAULT_AUDIT_MAX_EVENTS,
            ),
            "source purge audit could not be recorded"
        );
        transaction.commit()?;
        self.vector_cache.invalidate();
        Ok(ids.len())
    }

    pub fn upsert(&self, document: &Document, chunks: &[(String, Vec<f32>)]) -> Result<bool> {
        self.upsert_generic(document, chunks)
    }

    /// Insert or update a pre-embedded document without moving an existing
    /// identity to a different project. Chunk state is compared by ordered
    /// text and vector; the check and write share a SQLite write transaction.
    #[cfg(test)]
    pub fn upsert_preserving_project(
        &self,
        document: &Document,
        chunks: &[(String, Vec<f32>)],
    ) -> Result<bool> {
        self.upsert_preembedded_preserving_project(document, chunks, None)
    }

    /// Import pre-embedded chunks without moving an existing identity to a
    /// different project. The stored generation is checked and the chunk,
    /// FTS, and embedding-cache changes share one SQLite write transaction.
    pub fn upsert_preserving_project_with_fingerprint(
        &self,
        document: &Document,
        chunks: &[(String, Vec<f32>)],
        embedding_fingerprint: &str,
    ) -> Result<bool> {
        anyhow::ensure!(
            !embedding_fingerprint.trim().is_empty(),
            "embedding fingerprint is empty"
        );
        self.upsert_preembedded_preserving_project(document, chunks, Some(embedding_fingerprint))
    }

    fn upsert_generic(&self, document: &Document, chunks: &[(String, Vec<f32>)]) -> Result<bool> {
        let id = stable_id(&document.source, &document.source_id);
        let hash = document_hash(document)?;
        let mut connection = self.writer();
        if StoredDocumentState::load(&connection, &id)?.is_some_and(|stored| {
            stored.is_current(&hash, document) && (chunks.is_empty() || stored.has_chunks)
        }) {
            return Ok(false);
        }
        let transaction = connection.transaction()?;
        Self::enforce_tenant_quota(&transaction, &id, document.content.len() as u64)?;
        delete_document_chunk_fts(&transaction, &id)?;
        self.vector_index.delete_chunks(&transaction, &id)?;
        write_document_and_links(&transaction, &id, &hash, document)?;
        for (ordinal, (content, embedding)) in chunks.iter().enumerate() {
            insert_ordinal_chunk(
                self.vector_index.as_ref(),
                &transaction,
                &id,
                ordinal,
                &document.title,
                content,
                embedding,
            )?;
        }
        replace_code_index(&transaction, &id, document)?;
        crate::sync_engine::journal_in_transaction(&transaction, "document", &id)?;
        bump_corpus_revision(&transaction)?;
        transaction.commit()?;
        Ok(true)
    }

    fn upsert_preembedded_preserving_project(
        &self,
        document: &Document,
        chunks: &[(String, Vec<f32>)],
        embedding_fingerprint: Option<&str>,
    ) -> Result<bool> {
        let id = stable_id(&document.source, &document.source_id);
        let hash = document_hash(document)?;
        let mut connection = self.writer();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing_project: Option<String> = transaction
            .query_row("SELECT project FROM documents WHERE id=?1", [&id], |row| {
                row.get(0)
            })
            .optional()?;
        anyhow::ensure!(
            existing_project
                .as_ref()
                .is_none_or(|project| project == &document.project),
            "embedded document identity already belongs to a different project"
        );
        if let Some(expected_fingerprint) = embedding_fingerprint {
            let current_fingerprint: Option<String> = transaction
                .query_row(
                    "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            anyhow::ensure!(
                current_fingerprint.as_deref() == Some(expected_fingerprint),
                "embedding model differs from this index (configured fingerprint: {expected_fingerprint})"
            );
        }
        if self.preembedded_upsert_is_unchanged(&transaction, &id, &hash, document, chunks)? {
            if let Some(fingerprint) = embedding_fingerprint {
                for (content, embedding) in chunks {
                    cache_embedding_with_connection(&transaction, fingerprint, content, embedding)?;
                }
            }
            transaction.commit()?;
            return Ok(false);
        }

        let existing_chunks = if chunks.is_empty() {
            None
        } else {
            self.vector_index
                .stored_chunks_with_matching_content(&transaction, &id, chunks)?
        };
        if let Some(existing_chunks) = existing_chunks {
            // The pre-embedded format carries ordered text and vectors, but no
            // stable chunk key or lineage. When each ordinal still contains
            // the same text, preserve its existing identity and metadata while
            // refreshing vectors and canonical document metadata in place.
            let previous_title: String =
                transaction.query_row("SELECT title FROM documents WHERE id=?1", [&id], |row| {
                    row.get(0)
                })?;
            Self::enforce_tenant_quota(&transaction, &id, document.content.len() as u64)?;
            write_document_and_links(&transaction, &id, &hash, document)?;
            if previous_title != document.title {
                transaction.execute(
                    "UPDATE chunks_fts SET title=?2 WHERE rowid IN
                     (SELECT rowid FROM chunks WHERE document_id=?1)
                     AND chunk_id IN (SELECT id FROM chunks WHERE document_id=?1)",
                    params![id, document.title],
                )?;
            }
            for (existing, (content, embedding)) in existing_chunks.iter().zip(chunks) {
                if !same_embedding_bits(&existing.embedding, embedding) {
                    self.vector_index
                        .replace(&transaction, &existing.id, embedding)?;
                }
                if let Some(fingerprint) = embedding_fingerprint {
                    cache_embedding_with_connection(&transaction, fingerprint, content, embedding)?;
                }
            }
            replace_code_index(&transaction, &id, document)?;
            crate::sync_engine::journal_in_transaction(&transaction, "document", &id)?;
            bump_corpus_revision(&transaction)?;
            transaction.commit()?;
            return Ok(true);
        }

        // A content, order, or count mismatch has no safe stable-ID mapping in
        // this import contract, so replace the complete derived chunk set.
        Self::enforce_tenant_quota(&transaction, &id, document.content.len() as u64)?;
        delete_document_chunk_fts(&transaction, &id)?;
        self.vector_index.delete_chunks(&transaction, &id)?;
        write_document_and_links(&transaction, &id, &hash, document)?;
        for (ordinal, (content, embedding)) in chunks.iter().enumerate() {
            insert_ordinal_chunk(
                self.vector_index.as_ref(),
                &transaction,
                &id,
                ordinal,
                &document.title,
                content,
                embedding,
            )?;
            if let Some(fingerprint) = embedding_fingerprint {
                cache_embedding_with_connection(&transaction, fingerprint, content, embedding)?;
            }
        }
        replace_code_index(&transaction, &id, document)?;
        crate::sync_engine::journal_in_transaction(&transaction, "document", &id)?;
        bump_corpus_revision(&transaction)?;
        transaction.commit()?;
        Ok(true)
    }

    fn preembedded_upsert_is_unchanged(
        &self,
        connection: &Connection,
        id: &str,
        hash: &str,
        document: &Document,
        chunks: &[(String, Vec<f32>)],
    ) -> Result<bool> {
        if !StoredDocumentState::load(connection, id)?
            .is_some_and(|stored| stored.is_current(hash, document))
        {
            return Ok(false);
        }
        if chunks.is_empty() {
            // No derived chunk state was supplied. An unchanged canonical
            // record must therefore preserve any locally derived chunks.
            return Ok(true);
        }
        // `chunks_fts.chunk_id` is UNINDEXED, so verifying it here would scan
        // the complete FTS corpus once per unchanged document. Supported
        // mutations update chunks and FTS in one transaction; identical
        // imports rely on that invariant, and externally damaged FTS is not
        // repaired by this no-op path.
        let Some(existing_chunks) = self
            .vector_index
            .stored_chunks_with_matching_content(connection, id, chunks)?
        else {
            return Ok(false);
        };
        Ok(existing_chunks
            .iter()
            .zip(chunks)
            .all(|(stored, (_, embedding))| same_embedding_bits(&stored.embedding, embedding)))
    }

    /// Insert a clean, provider-free evaluation corpus in one transaction.
    /// This is intentionally scoped to synthetic evaluation data: production
    /// ingestion keeps the per-document upsert semantics above so a partial
    /// sync can be resumed safely.
    pub fn insert_evaluation_corpus(
        &self,
        documents: &[Document],
        embedding: &[f32],
    ) -> Result<()> {
        anyhow::ensure!(!embedding.is_empty(), "evaluation embedding is empty");
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        for document in documents {
            let id = stable_id(&document.source, &document.source_id);
            let hash = document_hash(document)?;
            transaction.execute(
                "INSERT INTO documents(id,source,source_id,title,uri,content_hash,updated_at,project,acl_json,metadata_json,content)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                params![
                    id,
                    document.source,
                    document.source_id,
                    document.title,
                    document.uri,
                    hash,
                    document.updated_at.to_rfc3339(),
                    document.project,
                    serde_json::to_string(&document.acl)?,
                    document.metadata.to_string(),
                    document.content,
                ],
            )?;
            for target in metadata_reference_strings(&document.metadata) {
                transaction.execute(
                    "INSERT OR IGNORE INTO document_links(document_id,target) VALUES(?1,?2)",
                    params![id, target],
                )?;
            }
            insert_ordinal_chunk(
                self.vector_index.as_ref(),
                &transaction,
                &id,
                0,
                &document.title,
                &document.content,
                embedding,
            )?;
            replace_code_index(&transaction, &id, document)?;
            bump_corpus_revision(&transaction)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Upsert a document using the versioned structured-chunk contract. The
    /// canonical document row is identical to `upsert`; only derived chunk
    /// identity and lineage fields differ. This makes rollout reversible by
    /// deleting/rebuilding derived chunks without rewriting source content.
    pub fn upsert_structured(
        &self,
        document: &Document,
        chunks: &[(ChunkSpec, Vec<f32>)],
    ) -> Result<bool> {
        let id = stable_id(&document.source, &document.source_id);
        let hash = document_hash(document)?;
        let mut connection = self.writer();
        if StoredDocumentState::load(&connection, &id)?.is_some_and(|stored| {
            stored.is_current(&hash, document)
                && stored.chunk_policy.as_deref() == Some(CHUNKING_CONTRACT_VERSION)
        }) {
            return Ok(false);
        }
        let transaction = connection.transaction()?;
        Self::enforce_tenant_quota(&transaction, &id, document.content.len() as u64)?;
        delete_document_chunk_fts(&transaction, &id)?;
        self.vector_index.delete_chunks(&transaction, &id)?;
        write_document_and_links(&transaction, &id, &hash, document)?;
        for (spec, embedding) in chunks {
            let chunk_id = format!("{id}:{}", spec.key);
            self.vector_index
                .insert_structured(&transaction, &chunk_id, &id, spec, embedding)?;
            index_inserted_chunk(
                self.vector_index.as_ref(),
                &transaction,
                &id,
                &chunk_id,
                &document.title,
                &spec.content,
                embedding,
            )?;
        }
        replace_code_index(&transaction, &id, document)?;
        crate::sync_engine::journal_in_transaction(&transaction, "document", &id)?;
        bump_corpus_revision(&transaction)?;
        transaction.commit()?;
        Ok(true)
    }

    pub fn needs_update(&self, document: &Document) -> Result<bool> {
        let id = stable_id(&document.source, &document.source_id);
        let hash = document_hash(document)?;
        // Ingest calls this outside any write transaction; the upsert that
        // follows re-checks the stored hash under the writer.
        let connection = self.reader();
        Ok(!StoredDocumentState::load(&connection, &id)?
            .is_some_and(|stored| stored.is_current(&hash, document)))
    }

    /// Structured chunking is a derived-index revision. A document with the
    /// same canonical hash still needs one rebuild when its chunks were
    /// created by the legacy ordinal-only policy.
    pub fn needs_structured_update(&self, document: &Document) -> Result<bool> {
        let id = stable_id(&document.source, &document.source_id);
        let hash = document_hash(document)?;
        let connection = self.reader();
        Ok(
            !StoredDocumentState::load(&connection, &id)?.is_some_and(|stored| {
                stored.is_current(&hash, document)
                    && stored.chunk_policy.as_deref() == Some(CHUNKING_CONTRACT_VERSION)
            }),
        )
    }

    /// Finish a sync of a document whose stored copy is current.
    pub fn refresh_timestamp(&self, document: &Document) -> Result<()> {
        let id = stable_id(&document.source, &document.source_id);
        self.retry_timed_out_code_index(&id, document)?;
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let updated_at = document.updated_at.to_rfc3339();
        let changed = transaction.execute(
            "UPDATE documents SET updated_at=?2 WHERE id=?1 AND updated_at<>?2",
            params![id, updated_at],
        )?;
        if changed > 0 {
            bump_corpus_revision(&transaction)?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn reconcile(
        &self,
        source: &str,
        project: &str,
        seen_source_ids: &[String],
    ) -> Result<usize> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let deleted =
            Self::reconcile_in_transaction(&transaction, source, project, seen_source_ids, false)?;
        transaction.commit()?;
        Ok(deleted)
    }

    /// Reconcile a completed source snapshot, but keep the indexed documents
    /// when it holds none at all: an unmounted drive or a site behind a login
    /// page looks exactly like an emptied source. The kept state is recorded
    /// until documents return, or until `remove_emptied` confirms the source
    /// is empty. The scope is one source in one project, without the documents
    /// that only a paired device indexed.
    pub fn reconcile_snapshot(
        &self,
        source: &str,
        project: &str,
        seen_source_ids: &[String],
        remove_emptied: bool,
    ) -> Result<SnapshotOutcome> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        if seen_source_ids.is_empty() && !remove_emptied {
            let kept: i64 = transaction.query_row(
                &format!(
                    "SELECT COUNT(*) FROM documents d
                     WHERE d.source=?1 AND d.project=?2 AND NOT {ONLY_FROM_PEER}"
                ),
                params![source, project],
                |row| row.get(0),
            )?;
            if kept > 0 {
                // A repeated empty sync is the same occurrence: keep its time.
                transaction.execute(
                    "INSERT OR IGNORE INTO emptied_sources(source,project,since)
                     VALUES(?1,?2,?3)",
                    params![source, project, Utc::now().to_rfc3339()],
                )?;
                transaction.commit()?;
                return Ok(SnapshotOutcome {
                    deleted: 0,
                    kept: usize::try_from(kept).unwrap_or(usize::MAX),
                });
            }
        }
        let deleted =
            Self::reconcile_in_transaction(&transaction, source, project, seen_source_ids, true)?;
        clear_emptied(&transaction, source, project)?;
        transaction.commit()?;
        Ok(SnapshotOutcome { deleted, kept: 0 })
    }

    /// Forget that a source came back empty, once a sync found documents.
    pub fn clear_emptied_source(&self, source: &str, project: &str) -> Result<()> {
        clear_emptied(&self.writer(), source, project)
    }

    fn reconcile_in_transaction(
        transaction: &Transaction<'_>,
        source: &str,
        project: &str,
        seen_source_ids: &[String],
        keep_only_from_peer: bool,
    ) -> Result<usize> {
        transaction.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS reconcile_seen(
               source_id TEXT PRIMARY KEY
             ) WITHOUT ROWID;
             DELETE FROM reconcile_seen;",
        )?;
        {
            let mut insert = transaction
                .prepare("INSERT OR IGNORE INTO reconcile_seen(source_id) VALUES(?1)")?;
            for source_id in seen_source_ids {
                insert.execute([source_id])?;
            }
        }
        let stale = {
            let mut statement = transaction.prepare(&format!(
                "SELECT d.id FROM documents d
                 WHERE d.source=?1 AND d.project=?2
                   AND NOT EXISTS(
                     SELECT 1 FROM reconcile_seen s WHERE s.source_id=d.source_id
                   )
                   AND NOT (?3 AND {ONLY_FROM_PEER})"
            ))?;
            statement
                .query_map(params![source, project, keep_only_from_peer], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        delete_documents_chunk_fts(transaction, &stale)?;
        for id in &stale {
            Self::release_tenant_bytes(transaction, id)?;
            transaction.execute("DELETE FROM documents WHERE id=?1", [id])?;
            crate::sync_engine::journal_in_transaction(transaction, "document", id)?;
        }
        if !stale.is_empty() {
            bump_corpus_revision(transaction)?;
        }
        Ok(stale.len())
    }

    pub fn list_documents_scoped(
        &self,
        project: Option<&str>,
        source: Option<&str>,
        query: Option<&str>,
        cursor: Option<&DocumentCursor>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<DocumentPage> {
        let mut connection = self.reader();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
        // Select only candidate metadata first. Body and chunk summaries are
        // expensive on large corpora, so compute them only after ACL filtering
        // has identified the rows that will be returned. The read transaction
        // keeps candidate metadata and summaries on one database snapshot.
        let mut statement = transaction.prepare_cached(&format!(
            "WITH page AS MATERIALIZED (
               SELECT d.id FROM documents d
               WHERE {}
                 AND (?3 IS NULL OR instr(cortana_lower(title),cortana_lower(?3))>0
                      OR instr(cortana_lower(source),cortana_lower(?3))>0
                      OR instr(cortana_lower(source_id),cortana_lower(?3))>0)
                 AND (?4 IS NULL OR updated_at<?4 OR (updated_at=?4 AND id<?5))
               ORDER BY updated_at DESC,id DESC
               LIMIT ?6
             )
             SELECT d.id,d.updated_at,d.acl_json
             FROM page JOIN documents d ON d.id=page.id
             ORDER BY d.updated_at DESC,d.id DESC",
            document_scope_filter(project, source)
        ))?;
        let page_size = limit.clamp(1, 100);
        let mut scan_cursor = cursor.cloned();
        let mut candidates = Vec::with_capacity(page_size.saturating_add(1));
        loop {
            let scan_limit = page_size.saturating_mul(4).max(64);
            let rows = statement
                .query_map(
                    params![
                        project,
                        source,
                        query,
                        scan_cursor.as_ref().map(|value| value.updated_at.as_str()),
                        scan_cursor.as_ref().map(|value| value.id.as_str()),
                        i64::try_from(scan_limit).unwrap_or(400),
                    ],
                    |row| {
                        let acl_json = row.get::<_, String>(2)?;
                        let acl =
                            serde_json::from_str::<Vec<String>>(&acl_json).map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    2,
                                    Type::Text,
                                    Box::new(error),
                                )
                            })?;
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, acl))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let scanned = rows.len();
            for candidate in rows {
                scan_cursor = Some(DocumentCursor {
                    updated_at: candidate.1.clone(),
                    id: candidate.0.clone(),
                });
                if acl_allows(&candidate.2, principal_acl) {
                    candidates.push(candidate);
                    if candidates.len() > page_size {
                        break;
                    }
                }
            }
            if candidates.len() > page_size || scanned < scan_limit {
                break;
            }
        }
        drop(statement);

        let has_more = candidates.len() > page_size;
        candidates.truncate(page_size);
        let placeholders = vec!["?"; candidates.len()].join(",");
        let summary_sql = format!(
            "SELECT d.id,d.source,d.source_id,d.title,d.uri,d.updated_at,d.project,d.acl_json,
                    d.content_hash,
                    (SELECT COUNT(*) FROM chunks c WHERE c.document_id=d.id),
                    CASE WHEN length(d.content)>0 THEN length(d.content)
                         ELSE COALESCE((SELECT SUM(length(c.content)) FROM chunks c
                                        WHERE c.document_id=d.id),0) END
             FROM documents d
             WHERE d.id IN ({placeholders})
             ORDER BY d.updated_at DESC,d.id DESC"
        );
        let mut documents = Vec::new();
        if !candidates.is_empty() {
            let mut summary_statement = transaction.prepare(&summary_sql)?;
            let rows = summary_statement
                .query_map(
                    params_from_iter(candidates.iter().map(|(id, _, _)| id.as_str())),
                    |row| {
                        let acl_json = row.get::<_, String>(7)?;
                        let acl =
                            serde_json::from_str::<Vec<String>>(&acl_json).map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    7,
                                    Type::Text,
                                    Box::new(error),
                                )
                            })?;
                        let content_revision = row.get::<_, String>(8)?;
                        let chunk_count =
                            usize::try_from(row.get::<_, i64>(9)?).unwrap_or(usize::MAX);
                        let content_chars =
                            usize::try_from(row.get::<_, i64>(10)?).unwrap_or(usize::MAX);
                        Ok(DocumentSummary {
                            id: row.get(0)?,
                            source: row.get(1)?,
                            source_id: row.get(2)?,
                            title: row.get(3)?,
                            uri: row.get(4)?,
                            updated_at: row.get(5)?,
                            project: row.get(6)?,
                            chunk_count,
                            content_chars,
                            acl,
                            content_revision,
                        })
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            documents = rows;
        }
        transaction.commit()?;
        Ok(DocumentPage {
            documents,
            has_more,
        })
    }

    pub fn document_summary_scoped(
        &self,
        id: &str,
        principal_acl: &[String],
    ) -> Result<Option<DocumentSummary>> {
        let connection = self.reader();
        let record = connection
            .query_row(
                "SELECT d.id,d.source,d.source_id,d.title,d.uri,d.updated_at,d.project,
                        d.acl_json,d.content_hash,
                        (SELECT COUNT(*) FROM chunks c WHERE c.document_id=d.id),
                        CASE WHEN length(d.content)>0 THEN length(d.content)
                             ELSE COALESCE((SELECT SUM(length(c.content))
                                            FROM chunks c WHERE c.document_id=d.id),0) END
                 FROM documents d WHERE d.id=?1",
                [id],
                |row| {
                    let Some(acl) = readable_acl(row.get_ref(7)?.as_str()?, id) else {
                        return Ok(None);
                    };
                    Ok(Some(DocumentSummary {
                        id: row.get(0)?,
                        source: row.get(1)?,
                        source_id: row.get(2)?,
                        title: row.get(3)?,
                        uri: row.get(4)?,
                        updated_at: row.get(5)?,
                        project: row.get(6)?,
                        chunk_count: usize::try_from(row.get::<_, i64>(9)?).unwrap_or(usize::MAX),
                        content_chars: usize::try_from(row.get::<_, i64>(10)?)
                            .unwrap_or(usize::MAX),
                        acl,
                        content_revision: row.get(8)?,
                    }))
                },
            )
            .optional()?
            .flatten();
        Ok(record.filter(|document| acl_allows(&document.acl, principal_acl)))
    }

    pub fn graph_document_links_scoped(
        &self,
        document_ids: &[String],
        principal_acl: &[String],
        limit: usize,
    ) -> Result<Vec<DocumentGraphLink>> {
        if document_ids.is_empty() {
            return Ok(Vec::new());
        }
        let connection = self.reader();
        let document_ids_json = serde_json::to_string(document_ids)?;
        let scan_limit = limit.clamp(1, 400).saturating_mul(4);
        let mut statement = connection.prepare_cached(
            "WITH page_documents(id) AS (
               SELECT value FROM json_each(?1) WHERE type='text'
             ), candidate_links(source_id,target_id) AS (
               -- One indexed branch per way a link can name a document. A
               -- single join with OR-ed match conditions makes SQLite scan
               -- every document in the project for each page document, and
               -- CROSS JOIN pins the page-first order the indexes need.
               SELECT source.id,target.id
               FROM page_documents page
               CROSS JOIN documents source ON source.id=page.id
               CROSS JOIN document_links link ON link.document_id=source.id
               CROSS JOIN documents target ON target.id=link.target
               WHERE target.project=source.project AND target.id<>source.id
               UNION
               SELECT source.id,target.id
               FROM page_documents page
               CROSS JOIN documents source ON source.id=page.id
               CROSS JOIN document_links link ON link.document_id=source.id
               CROSS JOIN documents target
                 ON target.source=source.source AND target.source_id=link.target
               WHERE target.project=source.project AND target.id<>source.id
               UNION
               SELECT source.id,target.id
               FROM page_documents page
               CROSS JOIN documents source ON source.id=page.id
               CROSS JOIN document_links link ON link.document_id=source.id
               CROSS JOIN documents target ON target.uri=link.target
               WHERE target.project=source.project AND target.id<>source.id
               UNION
               SELECT source.id,target.id
               FROM page_documents page
               CROSS JOIN documents target ON target.id=page.id
               CROSS JOIN document_links link ON link.target=target.id
               CROSS JOIN documents source ON source.id=link.document_id
               WHERE source.project=target.project AND source.id<>target.id
               UNION
               SELECT source.id,target.id
               FROM page_documents page
               CROSS JOIN documents target ON target.id=page.id
               CROSS JOIN document_links link ON link.target=target.source_id
               CROSS JOIN documents source ON source.id=link.document_id
               WHERE source.source=target.source
                 AND source.project=target.project AND source.id<>target.id
               UNION
               SELECT source.id,target.id
               FROM page_documents page
               CROSS JOIN documents target ON target.id=page.id
               CROSS JOIN document_links link ON link.target=target.uri
               CROSS JOIN documents source ON source.id=link.document_id
               WHERE source.project=target.project AND source.id<>target.id
             )
             SELECT source.id,source.source,source.source_id,source.title,source.uri,
                    source.updated_at,source.project,source.acl_json,source.content_hash,
                    target.id,target.source,target.source_id,target.title,target.uri,
                    target.updated_at,target.project,target.acl_json,target.content_hash
             FROM candidate_links candidate
             JOIN documents source ON source.id=candidate.source_id
             JOIN documents target ON target.id=candidate.target_id
             ORDER BY source.updated_at DESC,source.id DESC,target.updated_at DESC,target.id DESC
             LIMIT ?2",
        )?;
        let rows = statement
            .query_map(
                params![
                    document_ids_json,
                    i64::try_from(scan_limit).unwrap_or(1_600)
                ],
                |row| {
                    let source_acl_json = row.get::<_, String>(7)?;
                    let target_acl_json = row.get::<_, String>(16)?;
                    let source_acl = serde_json::from_str::<Vec<String>>(&source_acl_json)
                        .map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                7,
                                Type::Text,
                                Box::new(error),
                            )
                        })?;
                    let target_acl = serde_json::from_str::<Vec<String>>(&target_acl_json)
                        .map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                16,
                                Type::Text,
                                Box::new(error),
                            )
                        })?;
                    Ok(DocumentGraphLink {
                        source: DocumentSummary {
                            id: row.get(0)?,
                            source: row.get(1)?,
                            source_id: row.get(2)?,
                            title: row.get(3)?,
                            uri: row.get(4)?,
                            updated_at: row.get(5)?,
                            project: row.get(6)?,
                            chunk_count: 0,
                            content_chars: 0,
                            acl: source_acl,
                            content_revision: row.get(8)?,
                        },
                        target: DocumentSummary {
                            id: row.get(9)?,
                            source: row.get(10)?,
                            source_id: row.get(11)?,
                            title: row.get(12)?,
                            uri: row.get(13)?,
                            updated_at: row.get(14)?,
                            project: row.get(15)?,
                            chunk_count: 0,
                            content_chars: 0,
                            acl: target_acl,
                            content_revision: row.get(17)?,
                        },
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .filter(|link| {
                acl_allows(&link.source.acl, principal_acl)
                    && acl_allows(&link.target.acl, principal_acl)
            })
            .take(limit.clamp(1, 400))
            .collect())
    }

    pub fn graph_document_metadata_scoped(
        &self,
        document_ids: &[String],
        principal_acl: &[String],
    ) -> Result<Vec<DocumentGraphMetadata>> {
        if document_ids.is_empty() {
            return Ok(Vec::new());
        }
        let connection = self.reader();
        let document_ids_json = serde_json::to_string(document_ids)?;
        let mut statement = connection.prepare_cached(
            "WITH page_documents(id) AS (
               SELECT value FROM json_each(?1) WHERE type='text'
             )
             SELECT d.id,d.acl_json,
                    CASE
                      WHEN json_type(d.metadata_json,'$.thread_id')='text'
                        AND length(json_extract(d.metadata_json,'$.thread_id'))<=256
                        THEN json_extract(d.metadata_json,'$.thread_id')
                      WHEN json_type(d.metadata_json,'$.conversation_id')='text'
                        AND length(json_extract(d.metadata_json,'$.conversation_id'))<=256
                        THEN json_extract(d.metadata_json,'$.conversation_id')
                      WHEN json_type(d.metadata_json,'$.series_id')='text'
                        AND length(json_extract(d.metadata_json,'$.series_id'))<=256
                        THEN json_extract(d.metadata_json,'$.series_id')
                    END,
                    CASE WHEN json_type(d.metadata_json,'$.author')='text'
                               AND length(json_extract(d.metadata_json,'$.author'))<=256
                         THEN json_extract(d.metadata_json,'$.author') END,
                    COALESCE((SELECT json_group_array(value)
                              FROM json_each(d.metadata_json,'$.authors')
                              WHERE json_type(d.metadata_json,'$.authors')='array'
                                AND type='text' AND CAST(key AS INTEGER)<16
                                AND length(value)<=256),'[]'),
                    COALESCE((SELECT json_group_array(value)
                              FROM json_each(d.metadata_json,'$.entities')
                              WHERE json_type(d.metadata_json,'$.entities')='array'
                                AND type='text' AND CAST(key AS INTEGER)<32
                                AND length(value)<=256),'[]')
             FROM page_documents page JOIN documents d ON d.id=page.id
             ORDER BY d.updated_at DESC,d.id DESC",
        )?;
        let rows = statement
            .query_map([document_ids_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut metadata = Vec::with_capacity(rows.len());
        for (document_id, acl_json, thread_key, author, authors_json, entities_json) in rows {
            let acl = serde_json::from_str::<Vec<String>>(&acl_json)?;
            if !acl_allows(&acl, principal_acl) {
                continue;
            }
            let mut authors = serde_json::from_str::<Vec<String>>(&authors_json)?;
            if let Some(author) = author {
                authors.push(author);
            }
            authors.retain(|value| safe_graph_metadata_value(value));
            authors.sort();
            authors.dedup();
            let mut entities = serde_json::from_str::<Vec<String>>(&entities_json)?;
            entities.retain(|value| safe_graph_metadata_value(value));
            entities.sort();
            entities.dedup();
            metadata.push(DocumentGraphMetadata {
                document_id,
                thread_key: thread_key.filter(|value| safe_graph_metadata_value(value)),
                authors,
                entities,
            });
        }
        Ok(metadata)
    }

    pub fn document_scoped(
        &self,
        id: &str,
        principal_acl: &[String],
        max_content_bytes: usize,
    ) -> Result<Option<DocumentDetail>> {
        let reader = self.reader();
        // The record, its backlinks and its neighbours come from one snapshot.
        let connection = reader.unchecked_transaction()?;
        let record = connection
            .prepare_cached(
                "SELECT d.source,d.source_id,d.title,d.uri,d.updated_at,d.project,d.acl_json,
                        d.metadata_json,
                        CAST(substr(CAST(d.content AS BLOB),1,?2) AS BLOB),
                        octet_length(d.content),
                        (SELECT COUNT(c.id) FROM chunks c WHERE c.document_id=d.id),
                        COALESCE(NULLIF(length(d.content),0),
                                 (SELECT SUM(length(c.content)) FROM chunks c
                                  WHERE c.document_id=d.id),0)
                 FROM documents d WHERE d.id=?1",
            )?
            .query_row(
                params![
                    id,
                    i64::try_from(max_content_bytes.saturating_add(4)).unwrap_or(i64::MAX)
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, Option<Vec<u8>>>(8)?.unwrap_or_default(),
                        row.get::<_, i64>(9)?,
                        row.get::<_, i64>(10)?,
                        row.get::<_, i64>(11)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            source,
            source_id,
            title,
            uri,
            updated_at,
            project,
            acl_json,
            metadata_json,
            stored_content,
            stored_content_bytes,
            chunk_count,
            content_chars,
        )) = record
        else {
            return Ok(None);
        };
        let Some(acl) = readable_acl(&acl_json, id) else {
            return Ok(None);
        };
        if !acl_allows(&acl, principal_acl) {
            return Ok(None);
        }
        let metadata = serde_json::from_str(&metadata_json)?;
        let backlinks = document_backlinks(
            &connection,
            id,
            &source,
            &source_id,
            uri.as_deref(),
            &project,
            principal_acl,
        )?;
        let surrounding = surrounding_documents(&connection, id, &source, &project, principal_acl)?;
        let (content, truncated) = if stored_content.is_empty() {
            let legacy_fetch_limit = max_content_bytes.saturating_add(512);
            let mut statement = connection.prepare(
                "SELECT CAST(substr(CAST(content AS BLOB),1,?2) AS BLOB),
                        length(CAST(content AS BLOB))
                 FROM chunks WHERE document_id=?1 ORDER BY ordinal",
            )?;
            let mut rows = statement.query(params![
                id,
                i64::try_from(legacy_fetch_limit).unwrap_or(i64::MAX)
            ])?;
            reconstruct_chunk_rows(&mut rows, max_content_bytes)?
        } else {
            let truncated =
                usize::try_from(stored_content_bytes).unwrap_or(usize::MAX) > max_content_bytes;
            (
                bounded_utf8_bytes(stored_content, max_content_bytes),
                truncated,
            )
        };
        Ok(Some(DocumentDetail {
            summary: DocumentSummary {
                id: id.to_string(),
                source,
                source_id,
                title,
                uri,
                updated_at,
                project,
                chunk_count: usize::try_from(chunk_count).unwrap_or(usize::MAX),
                content_chars: usize::try_from(content_chars).unwrap_or(usize::MAX),
                acl: acl.clone(),
                content_revision: String::new(),
            },
            content,
            metadata,
            acl,
            backlinks,
            surrounding,
            truncated,
        }))
    }

    pub fn document_chunks_scoped(
        &self,
        id: &str,
        after: Option<usize>,
        focus: Option<&str>,
        principal_acl: &[String],
    ) -> Result<Option<DocumentChunkPage>> {
        const PAGE_SIZE: usize = 24;
        const CONTENT_BYTES: usize = 8192;
        let reader = self.reader();
        let connection = reader.unchecked_transaction()?;
        let Some((acl_json, revision)) = connection
            .query_row(
                "SELECT acl_json,content_hash FROM documents WHERE id=?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        if !readable_acl(&acl_json, id).is_some_and(|acl| acl_allows(&acl, principal_acl)) {
            return Ok(None);
        }
        let index_generation = embeddings::embedding_generation_id(&connection)?;
        let mut statement = connection.prepare_cached(
            "SELECT id,ordinal,CAST(substr(CAST(content AS BLOB),1,?3) AS BLOB),
                    length(CAST(content AS BLOB)),start_byte,end_byte,strategy,policy_version,
                    embedding_blob IS NOT NULL
             FROM chunks WHERE document_id=?1 AND ordinal>?2 ORDER BY ordinal LIMIT ?4",
        )?;
        let after = if let Some(focus) = focus {
            connection
                .query_row(
                    "SELECT ordinal FROM chunks WHERE id=?1 AND document_id=?2",
                    params![focus, id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .map_or(-1, |ordinal| ordinal.saturating_sub(1))
        } else {
            after.map_or(-1, |value| i64::try_from(value).unwrap_or(i64::MAX))
        };
        let mut chunks = statement
            .query_map(
                params![
                    id,
                    after,
                    (CONTENT_BYTES + 4) as i64,
                    (PAGE_SIZE + 1) as i64
                ],
                |row| {
                    Ok(DocumentChunk {
                        id: row.get(0)?,
                        ordinal: row.get(1)?,
                        content: bounded_utf8_bytes(row.get(2)?, CONTENT_BYTES),
                        truncated: row.get::<_, i64>(3)? > CONTENT_BYTES as i64,
                        start_byte: row.get(4)?,
                        end_byte: row.get(5)?,
                        strategy: row.get(6)?,
                        policy_version: row.get(7)?,
                        embedded: row.get(8)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_after = (chunks.len() > PAGE_SIZE).then(|| chunks[PAGE_SIZE - 1].ordinal);
        chunks.truncate(PAGE_SIZE);
        Ok(Some(DocumentChunkPage {
            chunks,
            index_generation,
            revision,
            next_after,
        }))
    }

    /// Load the canonical code document behind a repository-qualified source identity.
    pub fn code_document_by_source_id_scoped(
        &self,
        source_id: &str,
        project: Option<&str>,
        principal_acl: &[String],
    ) -> Result<Option<Document>> {
        self.code_document_in_source_scoped(source_id, project, None, principal_acl)
    }

    pub fn code_document_in_source_scoped(
        &self,
        source_id: &str,
        project: Option<&str>,
        source: Option<&str>,
        principal_acl: &[String],
    ) -> Result<Option<Document>> {
        let connection = self.reader();
        let branch = self.code_branch.as_ref();
        let branch_filter = CodeBranch::filter(branch, 4);
        let mut statement = connection.prepare_cached(&format!(
            "SELECT source,source_id,title,uri,updated_at,project,acl_json,metadata_json,content
             FROM documents d WHERE d.source_id=?1 AND (?2 IS NULL OR d.project=?2)
             AND (?3 IS NULL OR d.source=?3) AND {branch_filter}
             ORDER BY updated_at DESC LIMIT 8"
        ))?;
        let rows = statement.query_map(
            params![source_id, project, source, CodeBranch::name(branch)],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                ))
            },
        )?;
        for row in rows {
            let (
                source,
                source_id,
                title,
                uri,
                updated_at,
                project,
                acl_json,
                metadata_json,
                content,
            ) = row?;
            let acl: Vec<String> = serde_json::from_str(&acl_json)?;
            if !acl_allows(&acl, principal_acl) {
                continue;
            }
            return Ok(Some(Document {
                source,
                source_id,
                title,
                content,
                uri,
                updated_at: updated_at.parse()?,
                project,
                acl,
                metadata: serde_json::from_str(&metadata_json)?,
            }));
        }
        Ok(None)
    }

    pub fn all_chunks(
        &self,
        project: Option<&str>,
        source: Option<&str>,
    ) -> Result<Vec<StoredChunk>> {
        let connection = self.reader();
        self.vector_index.all_chunks(&connection, project, source)
    }

    pub fn public_acl_summary(&self) -> Result<Vec<PublicAclSummary>> {
        let connection = self.reader();
        let mut statement = connection.prepare(
            "SELECT project,COUNT(*) FROM documents
             WHERE acl_json='[]' GROUP BY project ORDER BY project",
        )?;
        statement
            .query_map([], |row| {
                Ok(PublicAclSummary {
                    project: row.get(0)?,
                    documents: usize::try_from(row.get::<_, i64>(1)?).unwrap_or(usize::MAX),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn backfill_project_acls(&self, mappings: &[(String, Vec<String>)]) -> Result<usize> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let mut changed = 0_usize;
        for (project, labels) in mappings {
            anyhow::ensure!(!labels.is_empty(), "ACL labels must not be empty");
            let labelled = transaction
                .prepare(
                    "UPDATE documents SET acl_json=?2 WHERE project=?1 AND acl_json='[]'
                     RETURNING id",
                )?
                .query_map(params![project, serde_json::to_string(labels)?], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            // Paired devices must restrict their copies too.
            for id in &labelled {
                crate::sync_engine::journal_in_transaction(&transaction, "document", id)?;
            }
            changed = changed.saturating_add(labelled.len());
        }
        if changed > 0 {
            bump_corpus_revision(&transaction)?;
        }
        transaction.commit()?;
        Ok(changed)
    }
}

pub(super) fn backfill_document_links(connection: &mut Connection) -> Result<()> {
    let indexed: Option<String> = connection
        .query_row(
            "SELECT value FROM meta WHERE key='document_links_version'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if indexed.as_deref() == Some("1") {
        return Ok(());
    }
    let transaction = connection.transaction()?;
    transaction.execute(
        "INSERT OR IGNORE INTO document_links(document_id,target)
         SELECT document_id,target FROM (
           SELECT d.id AS document_id,j.value AS target,
                  row_number() OVER (PARTITION BY d.id ORDER BY j.fullkey) AS ordinal
           FROM documents d,json_tree(d.metadata_json) j
           WHERE j.type='text' AND length(j.value) BETWEEN 1 AND 4096
             AND (
               lower(CAST(j.key AS TEXT)) IN (
                 'uri','url','link','links','ref','refs','reference','references',
                 'related','source_id','document_id','parent_uri','parent_id'
               )
               OR lower(j.path) IN (
                 '$.links','$.refs','$.references','$.related'
               )
               OR lower(j.path) LIKE '%.links'
               OR lower(j.path) LIKE '%.refs'
               OR lower(j.path) LIKE '%.references'
               OR lower(j.path) LIKE '%.related'
             )
         ) WHERE ordinal<=256",
        [],
    )?;
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES('document_links_version','1')
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [],
    )?;
    transaction.commit()?;
    Ok(())
}

fn document_backlinks(
    connection: &Connection,
    id: &str,
    source: &str,
    source_id: &str,
    uri: Option<&str>,
    project: &str,
    principal_acl: &[String],
) -> Result<Vec<DocumentReference>> {
    // Each way a link can name this document is one lookup on the link
    // target index. A single join with the two conditions OR-ed made SQLite
    // walk every document of the project and probe its links instead
    // (16k documents: 6.6 ms -> 0.3 ms per detail view).
    let mut statement = connection.prepare_cached(
        "WITH linking(id) AS (
           SELECT l.document_id FROM document_links l
           CROSS JOIN documents d ON d.id=l.document_id
           WHERE l.target=?4 AND d.source=?3
           UNION
           SELECT l.document_id FROM document_links l
           WHERE ?5 IS NOT NULL AND l.target=?5
         )
         SELECT d.id,d.source,d.source_id,d.title,d.uri,d.updated_at,d.project,d.acl_json
         FROM linking CROSS JOIN documents d ON d.id=linking.id
         WHERE d.id<>?1 AND d.project=?2
         ORDER BY d.updated_at DESC,d.id DESC
         LIMIT 200",
    )?;
    let rows = statement
        .query_map(params![id, project, source, source_id, uri], |row| {
            Ok((
                DocumentReference {
                    id: row.get(0)?,
                    source: row.get(1)?,
                    source_id: row.get(2)?,
                    title: row.get(3)?,
                    uri: row.get(4)?,
                    updated_at: row.get(5)?,
                    project: row.get(6)?,
                },
                row.get::<_, String>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut references = Vec::with_capacity(12);
    for (reference, acl_json) in rows {
        if readable_acl(&acl_json, &reference.id).is_some_and(|acl| acl_allows(&acl, principal_acl))
        {
            references.push(reference);
            if references.len() == 12 {
                break;
            }
        }
    }
    Ok(references)
}

fn surrounding_documents(
    connection: &Connection,
    id: &str,
    source: &str,
    project: &str,
    principal_acl: &[String],
) -> Result<Vec<DocumentReference>> {
    const CANDIDATES: usize = 64;
    let Some(anchor) = connection
        .query_row(
            "SELECT updated_at FROM documents WHERE id=?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(Vec::new());
    };
    // The nearest documents in time are the nearest on either side, so two
    // range scans on (project, source, updated_at) replace sorting the whole
    // source by distance. Each side is bounded by the overall candidate cap.
    let mut candidates = Vec::with_capacity(CANDIDATES * 2);
    for sql in [
        "SELECT d.id,d.source,d.source_id,d.title,d.uri,d.updated_at,d.project,d.acl_json
         FROM documents d
         WHERE d.project=?3 AND d.source=?2 AND d.updated_at>=?4 AND d.id<>?1
         ORDER BY d.updated_at ASC,d.id ASC LIMIT ?5",
        "SELECT d.id,d.source,d.source_id,d.title,d.uri,d.updated_at,d.project,d.acl_json
         FROM documents d
         WHERE d.project=?3 AND d.source=?2 AND d.updated_at<=?4 AND d.id<>?1
         ORDER BY d.updated_at DESC,d.id DESC LIMIT ?5",
    ] {
        let mut statement = connection.prepare_cached(sql)?;
        let rows = statement.query_map(
            params![id, source, project, anchor, CANDIDATES as i64],
            |row| {
                Ok((
                    DocumentReference {
                        id: row.get(0)?,
                        source: row.get(1)?,
                        source_id: row.get(2)?,
                        title: row.get(3)?,
                        uri: row.get(4)?,
                        updated_at: row.get(5)?,
                        project: row.get(6)?,
                    },
                    row.get::<_, String>(7)?,
                ))
            },
        )?;
        for row in rows {
            candidates.push(row?);
        }
    }
    // Documents stamped exactly at the anchor time come back from both scans.
    let mut seen = HashSet::new();
    candidates.retain(|(reference, _)| seen.insert(reference.id.clone()));
    let anchor_time = DateTime::parse_from_rfc3339(&anchor).ok();
    let distance = |updated_at: &str| -> i64 {
        match (anchor_time, DateTime::parse_from_rfc3339(updated_at)) {
            (Some(anchor), Ok(time)) => (time - anchor)
                .num_milliseconds()
                .unsigned_abs()
                .try_into()
                .unwrap_or(i64::MAX),
            _ => i64::MAX,
        }
    };
    // Closest first; ties newest first, as the previous single query did.
    candidates.sort_by(|(left, _), (right, _)| {
        distance(&left.updated_at)
            .cmp(&distance(&right.updated_at))
            .then_with(|| right.updated_at.cmp(&left.updated_at))
            .then_with(|| right.id.cmp(&left.id))
    });
    candidates.truncate(CANDIDATES);
    let mut references = Vec::with_capacity(8);
    for (reference, acl_json) in candidates {
        if readable_acl(&acl_json, &reference.id).is_some_and(|acl| acl_allows(&acl, principal_acl))
        {
            references.push(reference);
            if references.len() == 8 {
                break;
            }
        }
    }
    Ok(references)
}

/// Remove the FTS rows of one document's chunks.
pub(crate) fn delete_document_chunk_fts(connection: &Connection, document_id: &str) -> Result<()> {
    delete_documents_chunk_fts(connection, std::slice::from_ref(&document_id))
}

/// Remove the FTS rows of several documents' chunks, in ascending rowid
/// order.
///
/// Every `chunks_fts` row is stored under its chunk's rowid, so this is one
/// rowid lookup per chunk. Matching on the UNINDEXED `chunk_id` column instead
/// scans the whole FTS corpus for every replaced document. The implicit
/// `chunks` rowid is stable: the table has a primary-key index, and SQLite's
/// VACUUM and VACUUM INTO keep the rowids of indexed tables.
///
/// The `chunk_id` guard never matches a row an older binary stored under a
/// different rowid, so a mis-keyed index loses no other chunk's row.
///
/// FTS5 buffers a transaction's index changes in memory only while their
/// rowids ascend; a change below the last rowid written flushes the buffer
/// as a new on-disk segment. Deleting document by document in arbitrary
/// order wrote one small segment per document, and the merges that follow
/// made each removed chunk cost 40-80 us instead of 7 us.
pub(crate) fn delete_documents_chunk_fts<S: AsRef<str>>(
    connection: &Connection,
    document_ids: &[S],
) -> Result<()> {
    let mut pending = PendingChunkFtsDeletes::default();
    for document_id in document_ids {
        pending.collect(connection, document_id.as_ref())?;
    }
    pending.flush(connection)
}

/// The FTS rows of chunks a transaction is about to delete, removed later
/// in one ascending-rowid pass (see [`delete_documents_chunk_fts`]).
///
/// A sync bundle replaces or deletes its documents one entry at a time, in
/// the peer's journal order; collecting across the whole bundle and
/// flushing before commit writes one FTS segment instead of one per
/// document. Collect each document before its chunks are deleted, and
/// flush before anything in the transaction reads `chunks_fts` or inserts
/// chunks (a new chunk could reuse a deleted rowid). The `chunk_id` guard
/// keeps a flush from removing any other chunk's row.
#[derive(Default)]
pub(crate) struct PendingChunkFtsDeletes(Vec<(i64, String)>);

impl PendingChunkFtsDeletes {
    pub(crate) fn collect(&mut self, connection: &Connection, document_id: &str) -> Result<()> {
        let mut statement =
            connection.prepare_cached("SELECT rowid,id FROM chunks WHERE document_id=?1")?;
        let mut rows = statement.query([document_id])?;
        while let Some(row) = rows.next()? {
            self.0
                .push((row.get::<_, i64>(0)?, row.get::<_, String>(1)?));
        }
        Ok(())
    }

    pub(crate) fn flush(&mut self, connection: &Connection) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        self.0.sort_unstable_by_key(|(rowid, _)| *rowid);
        let mut delete =
            connection.prepare_cached("DELETE FROM chunks_fts WHERE rowid=?1 AND chunk_id=?2")?;
        for (rowid, chunk_id) in self.0.drain(..) {
            delete.execute(params![rowid, chunk_id])?;
        }
        Ok(())
    }
}

/// Index the chunk row this connection inserted last under the same rowid:
/// its FTS row and its quantized vector. `OR REPLACE` overwrites an orphaned
/// row that a damaged index might still hold for a reused rowid instead of
/// failing the ingest.
fn index_inserted_chunk(
    vector_index: &dyn VectorIndex,
    connection: &Connection,
    document_id: &str,
    chunk_id: &str,
    title: &str,
    content: &str,
    embedding: &[f32],
) -> Result<()> {
    let rowid = connection.last_insert_rowid();
    connection
        .prepare_cached(
            "INSERT OR REPLACE INTO chunks_fts(rowid,chunk_id,title,content)
             VALUES(?1,?2,?3,?4)",
        )?
        .execute(params![rowid, chunk_id, title, content])?;
    vector_index.put(connection, rowid, document_id, embedding)
}

/// Insert one ordinal-keyed chunk (`{document_id}:{ordinal}`) and its FTS row.
fn insert_ordinal_chunk(
    vector_index: &dyn VectorIndex,
    connection: &Connection,
    document_id: &str,
    ordinal: usize,
    title: &str,
    content: &str,
    embedding: &[f32],
) -> Result<()> {
    let chunk_id = format!("{document_id}:{ordinal}");
    vector_index.insert_ordinal(
        connection,
        &chunk_id,
        document_id,
        ordinal,
        content,
        embedding,
    )?;
    index_inserted_chunk(
        vector_index,
        connection,
        document_id,
        &chunk_id,
        title,
        content,
        embedding,
    )
}

/// The stored facts every "is this document unchanged?" check reads. Body
/// presence uses `octet_length`, which SQLite answers from the record header
/// without loading the body.
pub(super) struct StoredDocumentState {
    hash: String,
    has_content: bool,
    has_chunks: bool,
    chunk_policy: Option<String>,
    /// Whether `acl_json` is a JSON array; a damaged ACL is rewritten by
    /// the next upsert even when the content hash still matches.
    acl_readable: bool,
    code_index: Option<StoredCodeIndex>,
}

impl StoredDocumentState {
    pub(super) fn load(connection: &Connection, id: &str) -> Result<Option<Self>> {
        Ok(connection
            .prepare_cached(
                "SELECT d.content_hash,octet_length(d.content)>0,
                        EXISTS(SELECT 1 FROM chunks WHERE document_id=d.id),
                        (SELECT c.policy_version FROM chunks c
                         WHERE c.document_id=d.id ORDER BY c.ordinal LIMIT 1),
                        ci.document_id IS NOT NULL,ci.parser_version,ci.cache_key,
                        CASE WHEN json_valid(d.acl_json)
                             THEN json_type(d.acl_json) IS 'array' ELSE 0 END,
                        CASE WHEN json_valid(ci.output_json)
                             THEN json_type(ci.output_json,'$.symbols') IS 'array'
                                  AND json_type(ci.output_json,'$.relations') IS 'array'
                             ELSE 0 END
                 FROM documents d LEFT JOIN code_indexes ci ON ci.document_id=d.id
                 WHERE d.id=?1",
            )?
            .query_row([id], |row| {
                Ok(Self {
                    hash: row.get(0)?,
                    has_content: row.get(1)?,
                    has_chunks: row.get(2)?,
                    chunk_policy: row.get(3)?,
                    acl_readable: row.get(7)?,
                    code_index: if row.get::<_, bool>(4)? {
                        Some(StoredCodeIndex {
                            parser_version: row.get(5)?,
                            cache_key: row.get(6)?,
                            readable: row.get(8)?,
                        })
                    } else {
                        None
                    },
                })
            })
            .optional()?)
    }

    /// Same canonical hash, a stored body, a readable ACL, and a current
    /// code projection.
    fn is_current(&self, hash: &str, document: &Document) -> bool {
        self.hash == hash
            && self.has_content
            && self.acl_readable
            && code_index_current(document, self.code_index.as_ref())
    }
}

impl Store {
    /// Remove previously indexed records whose stored filesystem identity now
    /// matches the default sensitive-path denylist. The query is scoped to one
    /// exact source and workspace and never reads paths from the filesystem.
    pub fn delete_sensitive_source_documents(&self, source: &str, project: &str) -> Result<usize> {
        anyhow::ensure!(
            !source.is_empty() && !project.is_empty(),
            "sensitive document cleanup needs an exact source and workspace"
        );
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let candidates = {
            let mut statement = transaction.prepare(
                "SELECT id,source_id,metadata_json FROM documents WHERE source=?1 AND project=?2",
            )?;
            statement
                .query_map(params![source, project], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let ids = candidates
            .into_iter()
            .filter_map(|(id, source_id, metadata_json)| {
                let metadata = serde_json::from_str(&metadata_json).unwrap_or_default();
                (crate::connectors::metadata_has_sensitive_filesystem_root(&metadata)
                    || crate::connectors::source_id_has_sensitive_path(&source_id, &metadata))
                .then_some(id)
            })
            .collect::<Vec<_>>();
        if ids.is_empty() {
            transaction.commit()?;
            return Ok(0);
        }
        delete_documents_chunk_fts(&transaction, &ids)?;
        for id in &ids {
            Self::release_tenant_bytes(&transaction, id)?;
            transaction.execute("DELETE FROM documents WHERE id=?1", [id])?;
            crate::sync_engine::journal_in_transaction(&transaction, "document", id)?;
        }
        transaction.execute("DELETE FROM query_cache", [])?;
        transaction.execute("DELETE FROM embedding_cache", [])?;
        bump_corpus_revision(&transaction)?;
        transaction.commit()?;
        self.vector_cache.invalidate();
        Ok(ids.len())
    }
}

impl Store {
    /// Whether the stored copy of this document still holds a secret, as one
    /// indexed before the scan (or before it knew the pattern) does. A copy
    /// stored after redaction does not.
    pub fn stored_copy_holds_secret(&self, source: &str, source_id: &str) -> Result<bool> {
        let stored: Option<(String, Option<String>, String, String)> = self
            .reader()
            .query_row(
                "SELECT title,uri,content,metadata_json FROM documents
                 WHERE source=?1 AND source_id=?2",
                params![source, source_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((title, uri, content, metadata_json)) = stored else {
            return Ok(false);
        };
        let Ok(metadata) = serde_json::from_str(&metadata_json) else {
            return Ok(true);
        };
        let mut document = Document {
            source: source.into(),
            source_id: source_id.into(),
            title,
            content,
            uri,
            updated_at: Utc::now(),
            project: String::new(),
            acl: Vec::new(),
            metadata,
        };
        Ok(crate::secret_scanning::redact_document(&mut document).findings > 0)
    }

    /// Remove prior records excluded by a secret scan and flush derived
    /// caches that could retain the pre-scan text or its vectors.
    pub fn apply_secret_scan_cleanup(
        &self,
        identities: &[(String, String, String)],
    ) -> Result<usize> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let mut ids = Vec::with_capacity(identities.len());
        for (source, _project, source_id) in identities {
            let id = transaction
                .prepare_cached(
                    "SELECT id FROM documents
                     WHERE source=?1 AND source_id=?2",
                )?
                .query_row(params![source, source_id], |row| row.get::<_, String>(0))
                .optional()?;
            if let Some(id) = id {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        if !ids.is_empty() {
            delete_documents_chunk_fts(&transaction, &ids)?;
            for id in &ids {
                Self::release_tenant_bytes(&transaction, id)?;
                transaction.execute("DELETE FROM documents WHERE id=?1", [id])?;
                crate::sync_engine::journal_in_transaction(&transaction, "document", id)?;
            }
            transaction.execute("DELETE FROM query_cache", [])?;
            transaction.execute("DELETE FROM embedding_cache", [])?;
            bump_corpus_revision(&transaction)?;
        }
        transaction.commit()?;
        self.vector_cache.invalidate();
        Ok(ids.len())
    }
}
