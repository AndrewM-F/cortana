use super::*;

impl Store {
    /// Whether a schema migration has already been applied (idempotent gate).
    pub fn migration_applied(&self, id: &str) -> Result<bool> {
        let Some(raw) = self.meta_get("migrations.ledger")? else {
            return Ok(false);
        };
        let ledger: Vec<serde_json::Value> =
            serde_json::from_str(&raw).context("migration ledger is not valid JSON")?;
        Ok(ledger
            .iter()
            .any(|entry| entry.get("id").and_then(Value::as_str) == Some(id)))
    }

    /// Record an applied schema migration in the observable ledger.
    ///
    /// Maintenance-gated migrations are refused unless the gate is held, so
    /// the ledger cannot silently record a live-traffic migration that
    /// promised a window. The gate check and the ledger read-modify-write
    /// share one immediate writer transaction, so concurrent recorders and
    /// gate changes cannot interleave between them.
    pub fn record_migration(
        &self,
        id: &str,
        maintenance_gated: bool,
        reversible: bool,
    ) -> Result<bool> {
        let mut connection = self.writer();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ledger: Vec<serde_json::Value> =
            match meta_value(&transaction, "migrations.ledger")? {
                Some(raw) => {
                    serde_json::from_str(&raw).context("migration ledger is not valid JSON")?
                }
                None => Vec::new(),
            };
        if ledger
            .iter()
            .any(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        {
            return Ok(false);
        }
        if maintenance_gated && meta_value(&transaction, "migrations.maintenance_gate")?.is_none() {
            bail!("migration {id} is maintenance-gated; hold the gate first");
        }
        ledger.push(serde_json::json!({
            "id": id,
            "applied_at": chrono::Utc::now().to_rfc3339(),
            "maintenance_gated": maintenance_gated,
            "reversible": reversible,
        }));
        put_meta(
            &transaction,
            "migrations.ledger",
            &serde_json::to_string(&ledger)?,
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// List recorded migrations newest-first.
    pub fn list_migrations(&self) -> Result<Vec<serde_json::Value>> {
        match self.meta_get("migrations.ledger")? {
            Some(raw) => {
                let mut ledger: Vec<serde_json::Value> =
                    serde_json::from_str(&raw).context("migration ledger is not valid JSON")?;
                ledger.reverse();
                Ok(ledger)
            }
            None => Ok(Vec::new()),
        }
    }

    /// Hold the maintenance gate for explicitly gated migrations. The check
    /// and the claim are one immediate transaction: of two concurrent
    /// callers, exactly one acquires the gate.
    pub fn acquire_maintenance_gate(&self, reason: &str) -> Result<()> {
        let mut connection = self.writer();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if meta_value(&transaction, "migrations.maintenance_gate")?.is_some() {
            bail!("maintenance gate is already held");
        }
        put_meta(
            &transaction,
            "migrations.maintenance_gate",
            &serde_json::json!({ "reason": reason, "acquired_at": chrono::Utc::now().to_rfc3339() })
                .to_string(),
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Release the maintenance gate.
    pub fn release_maintenance_gate(&self) -> Result<()> {
        let connection = self.writer();
        let released = connection.execute(
            "DELETE FROM meta WHERE key = 'migrations.maintenance_gate'",
            [],
        )?;
        anyhow::ensure!(released == 1, "maintenance gate is not held");
        Ok(())
    }
}

fn meta_value(connection: &Connection, key: &str) -> Result<Option<String>> {
    Ok(connection
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

fn put_meta(connection: &Connection, key: &str, value: &str) -> Result<()> {
    connection.execute(
        "INSERT INTO meta(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// Upgrade every canonical chunk with a legacy JSON-only vector, including
/// rows written after the original blob migration was marked complete. Keep
/// conversion and schema changes atomic so an invalid row leaves the legacy
/// column available for recovery.
pub(super) fn migrate_blob_only_chunks(connection: &mut Connection) -> Result<()> {
    if !column_exists(connection, "chunks", "embedding_json")? {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !column_exists(&transaction, "chunks", "embedding_json")? {
        return Ok(());
    }
    ensure_column(&transaction, "chunks", "embedding_blob", "BLOB")?;
    let mut cursor = i64::MIN;
    loop {
        let pending = {
            let mut statement = transaction.prepare_cached(
                "SELECT rowid,CASE WHEN typeof(embedding_json)='text'
                      AND octet_length(embedding_json)<=2097152 THEN embedding_json END
                 FROM chunks
                 WHERE rowid>=?1 AND embedding_blob IS NULL ORDER BY rowid LIMIT 32",
            )?;
            statement
                .query_map([cursor], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let Some(last) = pending.last().map(|(rowid, _)| *rowid) else {
            break;
        };
        let mut update =
            transaction.prepare_cached("UPDATE chunks SET embedding_blob=?2 WHERE rowid=?1")?;
        for (rowid, json) in pending {
            let json =
                json.with_context(|| format!("invalid legacy embedding in chunks row {rowid}"))?;
            let embedding: Vec<f32> = serde_json::from_str(&json)
                .with_context(|| format!("invalid legacy embedding in chunks row {rowid}"))?;
            update.execute(params![rowid, encode_embedding(&embedding)])?;
        }
        let Some(next) = last.checked_add(1) else {
            break;
        };
        cursor = next;
    }
    transaction.execute_batch(
        "DROP TRIGGER IF EXISTS chunk_vectors_after_update;
         ALTER TABLE chunks DROP COLUMN embedding_json;",
    )?;
    transaction.commit()?;
    Ok(())
}

pub(super) fn migrate_embedding_blobs(connection: &mut Connection) -> Result<()> {
    ensure_column(connection, "embedding_cache", "embedding_blob", "BLOB")?;
    let migration_complete = connection
        .query_row(
            "SELECT value FROM meta WHERE key='embedding_blobs_schema'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .as_deref()
        == Some("1");
    if migration_complete {
        return Ok(());
    }

    {
        let rows = {
            let mut statement = connection.prepare(
                "SELECT rowid,embedding_json FROM embedding_cache
                 WHERE embedding_blob IS NULL",
            )?;
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let transaction = connection.transaction()?;
        for (rowid, json) in rows {
            let embedding: Vec<f32> = match serde_json::from_str(&json) {
                Ok(embedding) => embedding,
                Err(error) => {
                    // Embeddings in this table are a rebuildable cache. Drop
                    // only the malformed snapshot we read: another connection
                    // may have repaired the row since the SELECT above.
                    if delete_legacy_cache_embedding_if_unchanged(&transaction, rowid, &json)? > 0 {
                        tracing::warn!(
                            rowid,
                            %error,
                            "removed malformed legacy embedding cache entry"
                        );
                    }
                    continue;
                }
            };
            migrate_legacy_cache_embedding_if_unchanged(&transaction, rowid, &json, &embedding)?;
        }
        transaction.commit()?;
    }
    connection.execute(
        "INSERT INTO meta(key,value) VALUES('embedding_blobs_schema','1')
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [],
    )?;
    Ok(())
}

pub(super) fn delete_legacy_cache_embedding_if_unchanged(
    transaction: &Transaction<'_>,
    rowid: i64,
    json: &str,
) -> Result<usize> {
    Ok(transaction.execute(
        "DELETE FROM embedding_cache
         WHERE rowid=?1 AND embedding_blob IS NULL AND embedding_json=?2",
        params![rowid, json],
    )?)
}

pub(super) fn migrate_legacy_cache_embedding_if_unchanged(
    transaction: &Transaction<'_>,
    rowid: i64,
    json: &str,
    embedding: &[f32],
) -> Result<usize> {
    Ok(transaction.execute(
        "UPDATE embedding_cache SET embedding_blob=?2,embedding_json='[]'
         WHERE rowid=?1 AND embedding_blob IS NULL AND embedding_json=?3",
        params![rowid, encode_embedding(embedding), json],
    )?)
}

pub(super) fn ensure_document_content_column(connection: &Connection) -> Result<()> {
    ensure_column(
        connection,
        "documents",
        "content",
        "TEXT NOT NULL DEFAULT ''",
    )
}

/// Older native-memory databases declared `dedupe_key` globally unique.  That
/// made a generic retry key in one workspace collide with the same key in a
/// different workspace, despite the memory contract being workspace-scoped.
/// Rebuild that table once so the invariant is enforced by the correct
/// `(project, dedupe_key)` partial unique index created by `Store::open`.
pub(super) fn migrate_memory_dedupe_scope(connection: &mut Connection) -> Result<()> {
    let schema: Option<String> = connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='memories'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(schema) = schema else {
        return Ok(());
    };
    if !schema.contains("dedupe_key TEXT UNIQUE") {
        return Ok(());
    }

    let transaction = connection.transaction()?;
    transaction.execute_batch(
        "DROP INDEX IF EXISTS idx_memories_scope;
         DROP INDEX IF EXISTS idx_memories_status;
         ALTER TABLE memories RENAME TO memories_legacy;
         CREATE TABLE memories(
           id TEXT PRIMARY KEY,
           kind TEXT NOT NULL,
           content_type TEXT NOT NULL DEFAULT 'semantic',
           retention_tier TEXT NOT NULL DEFAULT 'durable',
           scope TEXT NOT NULL DEFAULT 'workspace',
           project TEXT NOT NULL,
           title TEXT NOT NULL,
           content TEXT NOT NULL,
           source TEXT NOT NULL,
           source_id TEXT NOT NULL,
           dedupe_key TEXT,
           confidence REAL NOT NULL,
           importance REAL NOT NULL,
           status TEXT NOT NULL,
           acl_json TEXT NOT NULL,
           provenance_json TEXT NOT NULL,
           observed_at TEXT NOT NULL,
           valid_from TEXT NOT NULL,
           valid_until TEXT,
           supersedes_id TEXT,
           created_at TEXT NOT NULL,
           updated_at TEXT NOT NULL);
         INSERT INTO memories(
           id,kind,content_type,retention_tier,scope,project,title,content,source,source_id,dedupe_key,
           confidence,importance,status,acl_json,provenance_json,
           observed_at,valid_from,valid_until,supersedes_id,created_at,updated_at)
         SELECT id,kind,content_type,retention_tier,scope,project,title,content,source,source_id,dedupe_key,
           confidence,importance,status,acl_json,provenance_json,
           observed_at,valid_from,valid_until,supersedes_id,created_at,updated_at
         FROM memories_legacy;
         DROP TABLE memories_legacy;",
    )?;
    transaction.commit()?;
    Ok(())
}

/// Upgrade the candidate queue independently from canonical memory. The
/// marker makes interrupted initialization safe to resume, while the creator
/// dimension prevents one principal's retry key from revealing another's.
pub(super) fn migrate_memory_candidates(connection: &mut Connection) -> Result<()> {
    ensure_column(
        connection,
        "memory_candidates",
        "created_by",
        "TEXT NOT NULL DEFAULT 'legacy-owner'",
    )?;
    let migration_complete = connection
        .query_row(
            "SELECT value FROM meta WHERE key='memory_candidates_schema'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .as_deref()
        == Some("1");
    if migration_complete {
        return Ok(());
    }

    let transaction = connection.transaction()?;
    transaction.execute_batch(
        "DROP INDEX IF EXISTS idx_memory_candidates_project_dedupe;
         CREATE UNIQUE INDEX idx_memory_candidates_project_dedupe
           ON memory_candidates(project,scope,created_by,dedupe_key)
           WHERE dedupe_key IS NOT NULL;",
    )?;
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES('memory_candidates_schema','1')
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [],
    )?;
    transaction.commit()?;
    Ok(())
}

/// Add the independent M6 memory axes without rewriting canonical meaning or
/// bumping `memory_revision`. The columns are additive so an older binary can
/// still read the legacy `kind` field while the new binary exposes the
/// separated contract. Legacy `working` rows become semantic working records;
/// all other legacy kinds become durable records of the same content type.
pub(super) fn migrate_memory_axes(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction()?;
    ensure_column(
        &transaction,
        "memories",
        "content_type",
        "TEXT NOT NULL DEFAULT 'semantic'",
    )?;
    ensure_column(
        &transaction,
        "memories",
        "retention_tier",
        "TEXT NOT NULL DEFAULT 'durable'",
    )?;
    ensure_column(
        &transaction,
        "memories",
        "scope",
        "TEXT NOT NULL DEFAULT 'workspace'",
    )?;
    let migration_complete = transaction
        .query_row(
            "SELECT value FROM meta WHERE key='memory_axes_schema'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .as_deref()
        == Some("1");
    if !migration_complete {
        transaction.execute(
            "UPDATE memories SET content_type=CASE lower(trim(kind))
               WHEN 'episodic' THEN 'episodic'
               WHEN 'procedural' THEN 'procedural'
               WHEN 'preference' THEN 'preference'
               ELSE 'semantic' END",
            [],
        )?;
        transaction.execute(
            "UPDATE memories SET retention_tier=CASE lower(trim(kind))
               WHEN 'working' THEN 'working' ELSE 'durable' END",
            [],
        )?;
        transaction.execute("UPDATE memories SET scope='workspace'", [])?;
    }
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES('memory_axes_schema','1')
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [],
    )?;
    transaction.execute(
        "CREATE INDEX IF NOT EXISTS idx_memories_axes
         ON memories(project,content_type,retention_tier,scope,status,updated_at DESC)",
        [],
    )?;
    transaction.commit()?;
    Ok(())
}

/// Re-key `chunks_fts` and `memories_fts` so each FTS row's rowid equals its
/// source row's rowid. Maintenance then deletes and updates FTS rows by rowid
/// instead of scanning the UNINDEXED `chunk_id`/`memory_id` columns, which
/// made every document replacement O(corpus). The indexed text is carried
/// over unchanged; FTS rows whose chunk or memory no longer exists are
/// dropped. The FTS tables are dropped and recreated inside one immediate
/// transaction, so a crash leaves either the old or the re-keyed index.
pub(super) fn migrate_fts_rowids(connection: &mut Connection) -> Result<()> {
    const MARKER: &str = "fts_rowids_schema";
    let complete = |connection: &Connection| -> Result<bool> {
        Ok(connection
            .query_row("SELECT value FROM meta WHERE key=?1", [MARKER], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
            .as_deref()
            == Some("1"))
    };
    // An older binary (still running during an upgrade, or after a rollback)
    // inserts FTS rows under fresh rowids. Re-key again when the newest FTS
    // row does not belong to the source row with its rowid; the probes are
    // rowid lookups, so this costs nothing on a healthy store.
    let aligned = |connection: &Connection| -> Result<bool> {
        Ok(connection.query_row(
            "SELECT (SELECT chunk_id FROM chunks_fts ORDER BY rowid DESC LIMIT 1)
                    IS (SELECT id FROM chunks
                        WHERE rowid=(SELECT max(rowid) FROM chunks_fts))
                AND (SELECT memory_id FROM memories_fts ORDER BY rowid DESC LIMIT 1)
                    IS (SELECT id FROM memories
                        WHERE rowid=(SELECT max(rowid) FROM memories_fts))",
            [],
            |row| row.get(0),
        )?)
    };
    if complete(connection)? && aligned(connection)? {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Another process may have finished the migration while this one waited.
    if complete(&transaction)? && aligned(&transaction)? {
        return Ok(());
    }
    transaction.execute_batch(
        "CREATE TEMP TABLE fts_rowid_rebuild(
           source_rowid INTEGER PRIMARY KEY, object_id TEXT, title TEXT, content TEXT);
         INSERT OR IGNORE INTO temp.fts_rowid_rebuild
           SELECT c.rowid,f.chunk_id,f.title,f.content
           FROM chunks_fts f JOIN chunks c ON c.id=f.chunk_id;
         DROP TABLE chunks_fts;
         CREATE VIRTUAL TABLE chunks_fts USING fts5(
           chunk_id UNINDEXED, title, content, tokenize='unicode61');
         INSERT INTO chunks_fts(rowid,chunk_id,title,content)
           SELECT source_rowid,object_id,title,content FROM temp.fts_rowid_rebuild;
         DELETE FROM temp.fts_rowid_rebuild;
         INSERT OR IGNORE INTO temp.fts_rowid_rebuild
           SELECT m.rowid,f.memory_id,f.title,f.content
           FROM memories_fts f JOIN memories m ON m.id=f.memory_id;
         DROP TABLE memories_fts;
         CREATE VIRTUAL TABLE memories_fts USING fts5(
           memory_id UNINDEXED, title, content, tokenize='unicode61');
         INSERT INTO memories_fts(rowid,memory_id,title,content)
           SELECT source_rowid,object_id,title,content FROM temp.fts_rowid_rebuild;
         DROP TABLE temp.fts_rowid_rebuild;",
    )?;
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES(?1,'1')
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [MARKER],
    )?;
    transaction.commit()?;
    Ok(())
}

/// Create and backfill `chunk_vectors`, the narrow table the vector scan
/// reads: one int8-quantized vector per chunk (about 400 bytes against the
/// 4 KiB page each wide `chunks` row occupies), keyed by the chunk's rowid
/// and carrying its document's rowid for the ACL decision.
///
/// Write paths insert a chunk's vector row next to its FTS row. Plain-SQL
/// triggers cover what every writer, older binaries included, can do to an
/// existing chunk: a re-embedded chunk's row turns pending (`quantized IS
/// NULL`, found through a partial index) and a deleted chunk's row goes,
/// also under a document's cascading delete. An insert trigger would cover
/// older binaries' inserts too, but SQLite then journals every chunk insert
/// statement (16k-document ingest: 12.0 -> 14.9 s), so those are caught
/// here instead: an older binary appends chunks above the highest rowid
/// that has a vector row. The scan rescores pending rows exactly; opening
/// the store fills them and any missing rows.
///
/// The first backfill runs in one immediate transaction and is recorded in
/// `meta`; reopening a current store costs two rowid lookups and an index
/// probe.
pub(super) fn migrate_chunk_vectors(connection: &mut Connection) -> Result<()> {
    const MARKER: &str = "chunk_vectors_schema";
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS chunk_vectors(
           chunk_rowid INTEGER PRIMARY KEY,
           document_rowid INTEGER,
           quantized BLOB);
         CREATE INDEX IF NOT EXISTS idx_chunk_vectors_pending
           ON chunk_vectors(chunk_rowid) WHERE quantized IS NULL;
         CREATE INDEX IF NOT EXISTS idx_chunk_vectors_document
           ON chunk_vectors(document_rowid);
         CREATE TRIGGER IF NOT EXISTS chunk_vectors_after_update
         AFTER UPDATE OF document_id,embedding_blob ON chunks
         BEGIN
           INSERT OR REPLACE INTO chunk_vectors(chunk_rowid,document_rowid,quantized)
           VALUES(new.rowid,(SELECT rowid FROM documents WHERE id=new.document_id),NULL);
         END;
         CREATE TRIGGER IF NOT EXISTS chunk_vectors_after_delete AFTER DELETE ON chunks
         BEGIN
           DELETE FROM chunk_vectors WHERE chunk_rowid=old.rowid;
         END;",
    )?;
    let complete = |connection: &Connection| -> Result<bool> {
        Ok(connection
            .query_row("SELECT value FROM meta WHERE key=?1", [MARKER], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
            .as_deref()
            == Some("1"))
    };
    let current = |connection: &Connection| -> Result<bool> {
        Ok(super::chunk_vectors_aligned(connection)?
            && !connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM chunk_vectors WHERE quantized IS NULL)",
                [],
                |row| row.get::<_, bool>(0),
            )?)
    };
    if complete(connection)? && current(connection)? {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if complete(&transaction)? {
        // Rows for chunks an older binary inserted.
        transaction.execute(
            "INSERT INTO chunk_vectors(chunk_rowid,document_rowid,quantized)
             SELECT c.rowid,d.rowid,NULL
             FROM chunks c LEFT JOIN documents d ON d.id=c.document_id
             WHERE c.rowid>COALESCE((SELECT max(chunk_rowid) FROM chunk_vectors),0)",
            [],
        )?;
    } else {
        transaction.execute_batch(
            "DELETE FROM chunk_vectors;
             INSERT INTO chunk_vectors(chunk_rowid,document_rowid,quantized)
               SELECT c.rowid,d.rowid,NULL
               FROM chunks c LEFT JOIN documents d ON d.id=c.document_id;",
        )?;
        transaction.execute(
            "INSERT INTO meta(key,value) VALUES(?1,'1')
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [MARKER],
        )?;
    }
    super::quantize_pending_vectors(&transaction)?;
    transaction.commit()?;
    Ok(())
}

pub(super) fn ensure_column(
    connection: &Connection,
    table: &str,
    column: &str,
    declaration: &str,
) -> Result<()> {
    if !column_exists(connection, table, column)? {
        connection.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {declaration}"
        ))?;
    }
    Ok(())
}

pub(super) fn column_exists(connection: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    Ok(columns.iter().any(|existing| existing == column))
}
