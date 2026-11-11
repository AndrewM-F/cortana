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
    /// promised a window.
    pub fn record_migration(
        &self,
        id: &str,
        maintenance_gated: bool,
        reversible: bool,
    ) -> Result<bool> {
        if self.migration_applied(id)? {
            return Ok(false);
        }
        if maintenance_gated && self.meta_get("migrations.maintenance_gate")?.is_none() {
            bail!("migration {id} is maintenance-gated; hold the gate first");
        }
        let mut ledger: Vec<serde_json::Value> = match self.meta_get("migrations.ledger")? {
            Some(raw) => {
                serde_json::from_str(&raw).context("migration ledger is not valid JSON")?
            }
            None => Vec::new(),
        };
        ledger.push(serde_json::json!({
            "id": id,
            "applied_at": chrono::Utc::now().to_rfc3339(),
            "maintenance_gated": maintenance_gated,
            "reversible": reversible,
        }));
        self.meta_set("migrations.ledger", &serde_json::to_string(&ledger)?)?;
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

    /// Hold the maintenance gate for explicitly gated migrations.
    pub fn acquire_maintenance_gate(&self, reason: &str) -> Result<()> {
        if self.meta_get("migrations.maintenance_gate")?.is_some() {
            bail!("maintenance gate is already held");
        }
        self.meta_set(
            "migrations.maintenance_gate",
            &serde_json::json!({ "reason": reason, "acquired_at": chrono::Utc::now().to_rfc3339() })
                .to_string(),
        )?;
        Ok(())
    }

    /// Release the maintenance gate.
    pub fn release_maintenance_gate(&self) -> Result<()> {
        if self.meta_get("migrations.maintenance_gate")?.is_none() {
            bail!("maintenance gate is not held");
        }
        let connection = self.connection.lock().expect("store lock poisoned");
        connection.execute(
            "DELETE FROM meta WHERE key = 'migrations.maintenance_gate'",
            [],
        )?;
        Ok(())
    }
}

pub(super) fn migrate_embedding_blobs(connection: &mut Connection) -> Result<()> {
    ensure_column(connection, "chunks", "embedding_blob", "BLOB")?;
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

    for table in ["chunks", "embedding_cache"] {
        let rows = {
            let mut statement = connection.prepare(&format!(
                "SELECT rowid,embedding_json FROM {table}
                 WHERE embedding_blob IS NULL"
            ))?;
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if rows.is_empty() {
            continue;
        }
        let is_cache = table == "embedding_cache";
        let transaction = connection.transaction()?;
        for (rowid, json) in rows {
            let embedding: Vec<f32> = match serde_json::from_str(&json) {
                Ok(embedding) => embedding,
                Err(error) if is_cache => {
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
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("invalid legacy embedding in {table} row {rowid}")
                    });
                }
            };
            if is_cache {
                migrate_legacy_cache_embedding_if_unchanged(
                    &transaction,
                    rowid,
                    &json,
                    &embedding,
                )?;
            } else {
                transaction.execute(
                    "UPDATE chunks SET embedding_blob=?2,embedding_json='[]' WHERE rowid=?1",
                    params![rowid, encode_embedding(&embedding)],
                )?;
            }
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
