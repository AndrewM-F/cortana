//! Vector storage and candidate scans use the caller's SQLite transaction.
//! The store owns document scope, ACL decisions, and final candidate ranking.

use super::*;

pub(super) struct QuantizedRow<'a> {
    pub chunk_rowid: i64,
    pub document_rowid: Option<i64>,
    pub quantized: Option<&'a [u8]>,
}

#[derive(Clone, Copy)]
pub(super) struct ExactQuery<'a> {
    pub vector: &'a [f32],
    pub norm: f32,
}

/// An adapter must apply the visibility callback before scoring exact vectors.
/// The store supplies a second visibility check when it rescores candidates
/// because approximate indexes may return stale or out-of-scope row IDs.
/// Writes use the same transaction as canonical chunks and their FTS rows.
/// A document deleted through SQLite also removes its vectors by cascade.
pub(super) trait VectorIndex: Send + Sync {
    fn aligned(&self, connection: &Connection) -> Result<bool>;

    fn stored_chunks_with_matching_content(
        &self,
        connection: &Connection,
        document_id: &str,
        chunks: &[(String, Vec<f32>)],
    ) -> Result<Option<Vec<ExistingImportChunk>>>;

    fn all_chunks(
        &self,
        connection: &Connection,
        project: Option<&str>,
        source: Option<&str>,
    ) -> Result<Vec<StoredChunk>>;

    fn insert_ordinal(
        &self,
        connection: &Connection,
        chunk_id: &str,
        document_id: &str,
        ordinal: usize,
        content: &str,
        embedding: &[f32],
    ) -> Result<()>;

    fn insert_structured(
        &self,
        connection: &Connection,
        chunk_id: &str,
        document_id: &str,
        spec: &ChunkSpec,
        embedding: &[f32],
    ) -> Result<()>;

    fn put(
        &self,
        connection: &Connection,
        chunk_rowid: i64,
        document_id: &str,
        embedding: &[f32],
    ) -> Result<()>;

    fn replace(&self, connection: &Connection, chunk_id: &str, embedding: &[f32]) -> Result<()>;

    fn delete_chunks(&self, connection: &Connection, document_id: &str) -> Result<()>;

    fn begin_rebuild(&self, connection: &Connection) -> Result<usize>;

    fn stage_rebuild(&self, connection: &Connection, vectors: &[(String, Vec<f32>)]) -> Result<()>;

    fn install_rebuild(&self, connection: &Connection) -> Result<usize>;

    fn drop_rebuild(&self, connection: &Connection) -> Result<()>;

    fn scan_quantized(
        &self,
        connection: &Connection,
        project: Option<&str>,
        source: Option<&str>,
        visit: &mut dyn FnMut(QuantizedRow<'_>) -> Result<()>,
    ) -> Result<()>;

    fn scan_exact(
        &self,
        connection: &Connection,
        project: Option<&str>,
        source: Option<&str>,
        query: ExactQuery<'_>,
        visible: &mut dyn FnMut(&str, &str) -> Result<bool>,
        visit: &mut dyn FnMut(&str, f32),
    ) -> Result<()>;

    fn rescore(
        &self,
        connection: &Connection,
        rowids: &[i64],
        query: ExactQuery<'_>,
        visible: &dyn Fn(i64) -> bool,
        visit: &mut dyn FnMut(&str, f32),
    ) -> Result<()>;
}

pub(super) struct SqliteVectorIndex;

impl VectorIndex for SqliteVectorIndex {
    fn aligned(&self, connection: &Connection) -> Result<bool> {
        Ok(connection
            .prepare_cached(
                "SELECT (SELECT max(rowid) FROM chunks) IS (SELECT max(chunk_rowid) FROM chunk_vectors)",
            )?
            .query_row([], |row| row.get(0))?)
    }

    /// Return stored chunk IDs and vectors only when the imported text still maps
    /// one-to-one to the same stored ordinals. The import format has no explicit
    /// chunk IDs, so matching text/order lets updates preserve richer stored
    /// identity and lineage metadata.
    fn stored_chunks_with_matching_content(
        &self,
        connection: &Connection,
        document_id: &str,
        chunks: &[(String, Vec<f32>)],
    ) -> Result<Option<Vec<ExistingImportChunk>>> {
        let mut statement = connection.prepare(
            "SELECT id,ordinal,content,embedding_blob,embedding_json
             FROM chunks WHERE document_id=?1 ORDER BY ordinal,id",
        )?;
        let rows = statement.query_map([document_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        let mut existing_chunks = Vec::with_capacity(chunks.len());
        for row in rows {
            let (id, ordinal, content, embedding_blob, embedding_json) = row?;
            let Some((expected_content, _)) = chunks.get(existing_chunks.len()) else {
                return Ok(None);
            };
            if ordinal != i64::try_from(existing_chunks.len()).unwrap_or(i64::MAX)
                || content != *expected_content
            {
                return Ok(None);
            }
            let stored_embedding = match embedding_blob {
                Some(blob) => match decode_embedding(&blob) {
                    Ok(embedding) => embedding,
                    Err(_) => return Ok(None),
                },
                None => match serde_json::from_str::<Vec<f32>>(&embedding_json) {
                    Ok(embedding) => embedding,
                    Err(_) => return Ok(None),
                },
            };
            existing_chunks.push(ExistingImportChunk {
                id,
                embedding: stored_embedding,
            });
        }
        if existing_chunks.len() != chunks.len() {
            return Ok(None);
        }
        Ok(Some(existing_chunks))
    }

    fn all_chunks(
        &self,
        connection: &Connection,
        project: Option<&str>,
        source: Option<&str>,
    ) -> Result<Vec<StoredChunk>> {
        let mut statement = connection.prepare(&format!(
            "SELECT c.id,d.source,d.source_id,d.title,d.uri,c.content,d.acl_json,
                    c.embedding_blob,c.embedding_json,d.updated_at,c.strategy,
                    c.parent_key,c.previous_key,c.next_key,d.metadata_json
             FROM chunks c JOIN documents d ON d.id=c.document_id
             WHERE {}",
            document_scope_filter(project, source)
        ))?;
        let rows = statement.query_map(params![project, source], row_to_chunk)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    fn insert_ordinal(
        &self,
        connection: &Connection,
        chunk_id: &str,
        document_id: &str,
        ordinal: usize,
        content: &str,
        embedding: &[f32],
    ) -> Result<()> {
        connection
            .prepare_cached(
                "INSERT INTO chunks(
                   id,document_id,ordinal,content,embedding_json,embedding_blob
                 ) VALUES(?1,?2,?3,?4,'[]',?5)",
            )?
            .execute(params![
                chunk_id,
                document_id,
                i64::try_from(ordinal).unwrap_or(i64::MAX),
                content,
                encode_embedding(embedding)
            ])?;
        Ok(())
    }

    fn insert_structured(
        &self,
        connection: &Connection,
        chunk_id: &str,
        document_id: &str,
        spec: &ChunkSpec,
        embedding: &[f32],
    ) -> Result<()> {
        connection.prepare_cached(
            "INSERT INTO chunks(
               id,document_id,ordinal,content,embedding_json,embedding_blob,
               chunk_key,strategy,parent_key,previous_key,next_key,start_byte,end_byte,policy_version
             ) VALUES(?1,?2,?3,?4,'[]',?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        )?
        .execute(params![
            chunk_id,
            document_id,
            spec.ordinal as i64,
            &spec.content,
            encode_embedding(embedding),
            &spec.key,
            spec.strategy.as_str(),
            &spec.parent_key,
            spec.previous_key.as_deref(),
            spec.next_key.as_deref(),
            spec.start_byte as i64,
            spec.end_byte as i64,
            spec.policy_version,
        ])?;
        Ok(())
    }

    fn put(
        &self,
        connection: &Connection,
        chunk_rowid: i64,
        document_id: &str,
        embedding: &[f32],
    ) -> Result<()> {
        connection
            .prepare_cached(
                "INSERT OR REPLACE INTO chunk_vectors(chunk_rowid,document_rowid,quantized)
                 VALUES(?1,(SELECT rowid FROM documents WHERE id=?2),?3)",
            )?
            .execute(params![
                chunk_rowid,
                document_id,
                quantize_embedding(embedding)
            ])?;
        Ok(())
    }

    fn replace(&self, connection: &Connection, chunk_id: &str, embedding: &[f32]) -> Result<()> {
        connection.execute(
            "UPDATE chunks SET embedding_json='[]',embedding_blob=?2 WHERE id=?1",
            params![chunk_id, encode_embedding(embedding)],
        )?;
        connection
            .prepare_cached(
                "UPDATE chunk_vectors SET quantized=?2
                 WHERE chunk_rowid=(SELECT rowid FROM chunks WHERE id=?1)",
            )?
            .execute(params![chunk_id, quantize_embedding(embedding)])?;
        Ok(())
    }

    fn delete_chunks(&self, connection: &Connection, document_id: &str) -> Result<()> {
        // The chunk delete trigger removes both the exact and quantized
        // representations in the same transaction as the caller's changes.
        connection
            .prepare_cached("DELETE FROM chunks WHERE document_id=?1")?
            .execute([document_id])?;
        Ok(())
    }

    fn begin_rebuild(&self, connection: &Connection) -> Result<usize> {
        let chunks: i64 =
            connection.query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))?;
        connection.execute(
            "CREATE TABLE IF NOT EXISTS embedding_rebuild(
               chunk_id TEXT PRIMARY KEY,
               embedding_blob BLOB NOT NULL
             )",
            [],
        )?;
        connection.execute("DELETE FROM embedding_rebuild", [])?;
        Ok(usize::try_from(chunks).unwrap_or(usize::MAX))
    }

    fn stage_rebuild(&self, connection: &Connection, vectors: &[(String, Vec<f32>)]) -> Result<()> {
        for (chunk_id, embedding) in vectors {
            anyhow::ensure!(
                !embedding.is_empty(),
                "embedding rebuild produced an empty vector"
            );
            let exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM chunks WHERE id=?1)",
                [chunk_id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(exists, "embedding rebuild referenced an unknown chunk");
            connection.execute(
                "INSERT INTO embedding_rebuild(chunk_id,embedding_blob) VALUES(?1,?2)
                 ON CONFLICT(chunk_id) DO UPDATE SET embedding_blob=excluded.embedding_blob",
                params![chunk_id, encode_embedding(embedding)],
            )?;
        }
        Ok(())
    }

    fn install_rebuild(&self, connection: &Connection) -> Result<usize> {
        let total: i64 =
            connection.query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))?;
        // Match by chunk identity. Deleted chunks may leave staged rows
        // behind, so equal row counts would not prove complete coverage.
        let unstaged: i64 = connection.query_row(
            "SELECT COUNT(*) FROM chunks c
             WHERE NOT EXISTS(SELECT 1 FROM embedding_rebuild r WHERE r.chunk_id=c.id)",
            [],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            unstaged == 0,
            "embedding rebuild is incomplete: {unstaged} of {total} chunks are not staged"
        );
        let changed = connection.execute(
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
        Ok(usize::try_from(total).unwrap_or(usize::MAX))
    }

    fn drop_rebuild(&self, connection: &Connection) -> Result<()> {
        connection.execute("DROP TABLE IF EXISTS embedding_rebuild", [])?;
        Ok(())
    }

    fn scan_quantized(
        &self,
        connection: &Connection,
        project: Option<&str>,
        source: Option<&str>,
        visit: &mut dyn FnMut(QuantizedRow<'_>) -> Result<()>,
    ) -> Result<()> {
        // An unscoped search reads vectors in row order. A scoped one uses
        // the covering document and vector indexes.
        let sql = if project.is_none() && source.is_none() {
            "SELECT v.chunk_rowid,v.document_rowid,v.quantized FROM chunk_vectors v
             WHERE ?1 IS NULL AND ?2 IS NULL"
                .to_owned()
        } else {
            format!(
                "SELECT v.chunk_rowid,v.document_rowid,v.quantized
                 FROM documents d
                 CROSS JOIN chunk_vectors v ON v.document_rowid=d.rowid
                 WHERE {}",
                document_scope_filter(project, source)
            )
        };
        let mut statement = connection.prepare_cached(&sql)?;
        let mut rows = statement.query(params![project, source])?;
        while let Some(row) = rows.next()? {
            visit(QuantizedRow {
                chunk_rowid: row.get(0)?,
                document_rowid: row.get(1)?,
                quantized: match row.get_ref(2)? {
                    ValueRef::Blob(blob) => Some(blob),
                    _ => None,
                },
            })?;
        }
        Ok(())
    }

    fn scan_exact(
        &self,
        connection: &Connection,
        project: Option<&str>,
        source: Option<&str>,
        query: ExactQuery<'_>,
        visible: &mut dyn FnMut(&str, &str) -> Result<bool>,
        visit: &mut dyn FnMut(&str, f32),
    ) -> Result<()> {
        let unscoped = project.is_none() && source.is_none();
        let sql = if unscoped {
            "SELECT c.id,c.embedding_blob,c.embedding_json,c.document_id FROM chunks c".to_owned()
        } else {
            format!(
                "SELECT c.id,c.embedding_blob,c.embedding_json,d.acl_json
                 FROM chunks c JOIN documents d ON d.id=c.document_id
                 WHERE {}",
                document_scope_filter(project, source)
            )
        };
        let mut statement = connection.prepare_cached(&sql)?;
        let mut rows = if unscoped {
            statement.query([])?
        } else {
            statement.query(params![project, source])?
        };
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            if visible(id, row.get_ref(3)?.as_str()?)? {
                visit(id, exact_chunk_score(row, query.vector, query.norm)?);
            }
        }
        Ok(())
    }

    fn rescore(
        &self,
        connection: &Connection,
        rowids: &[i64],
        query: ExactQuery<'_>,
        visible: &dyn Fn(i64) -> bool,
        visit: &mut dyn FnMut(&str, f32),
    ) -> Result<()> {
        let mut lookup = connection.prepare_cached(
            "SELECT c.id,c.embedding_blob,c.embedding_json,d.rowid
             FROM chunks c JOIN documents d ON d.id=c.document_id
             WHERE c.rowid=?1",
        )?;
        for rowid in rowids {
            let mut rows = lookup.query([rowid])?;
            let Some(row) = rows.next()? else {
                continue;
            };
            if visible(row.get(3)?) {
                visit(
                    row.get_ref(0)?.as_str()?,
                    exact_chunk_score(row, query.vector, query.norm)?,
                );
            }
        }
        Ok(())
    }
}

fn exact_chunk_score(row: &rusqlite::Row<'_>, query: &[f32], query_norm: f32) -> Result<f32> {
    Ok(match row.get_ref(1)? {
        ValueRef::Blob(blob) => cosine_with_encoded(query, query_norm, blob).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(1, Type::Blob, error.into())
        })?,
        ValueRef::Null => {
            let embedding =
                serde_json::from_str::<Vec<f32>>(row.get_ref(2)?.as_str()?).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(2, Type::Text, Box::new(error))
                })?;
            cosine(query, &embedding)
        }
        other => {
            return Err(rusqlite::Error::InvalidColumnType(
                1,
                "embedding_blob".into(),
                other.data_type(),
            )
            .into());
        }
    })
}

/// Chunks per document rowid, in rowid order, from the integer index on
/// `chunk_vectors`. The scoped statistics used to evaluate every document's
/// ACL with nested `json_each` scans plus a correlated chunk count per
/// document (16k documents: 50 -> 17 ms). Grouping the chunk index by its
/// 64-character document ids instead read 10 MB of index for 32k documents
/// and matched them through a map of owned id strings.
pub(super) const CHUNK_COUNTS_QUERY: &str = "SELECT document_rowid,COUNT(*) FROM chunk_vectors
     GROUP BY document_rowid ORDER BY document_rowid";

/// [`CHUNK_COUNTS_QUERY`] read from `chunks` itself, joining each chunk to its
/// document; chunks without a document report a NULL rowid.
const UNALIGNED_CHUNK_COUNTS_QUERY: &str = "SELECT d.rowid,COUNT(*)
     FROM chunks c LEFT JOIN documents d ON d.id=c.document_id
     GROUP BY d.rowid ORDER BY d.rowid";

impl SqliteVectorIndex {
    pub(super) fn document_chunk_counts<'a>(
        &self,
        connection: &'a Connection,
    ) -> Result<rusqlite::Statement<'a>> {
        Ok(connection.prepare(if self.aligned(connection)? {
            CHUNK_COUNTS_QUERY
        } else {
            UNALIGNED_CHUNK_COUNTS_QUERY
        })?)
    }

    pub(super) fn scope_chunk_rowids(
        &self,
        connection: &Connection,
        project: Option<&str>,
        source: Option<&str>,
    ) -> Result<Vec<i64>> {
        let mut statement = connection.prepare_cached(&format!(
            "SELECT v.chunk_rowid FROM documents d
         CROSS JOIN chunk_vectors v ON v.document_rowid=d.rowid
         WHERE {}",
            document_scope_filter(project, source)
        ))?;
        let mut rowids = Vec::new();
        let mut rows = statement.query(params![project, source])?;
        while let Some(row) = rows.next()? {
            rowids.push(row.get::<_, i64>(0)?);
        }
        Ok(rowids)
    }
}

/// Everything that changes when the vectors or their documents change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SnapshotKey {
    corpus_revision: Option<String>,
    embedding_fingerprint: Option<String>,
    pub(super) max_chunk_rowid: Option<i64>,
    pub(super) max_vector_rowid: Option<i64>,
    max_document_rowid: Option<i64>,
    pub(super) pending_vectors: bool,
}

impl SnapshotKey {
    pub(super) fn read(connection: &Connection) -> Result<Self> {
        Ok(connection
            .prepare_cached(
                "SELECT (SELECT value FROM meta WHERE key='corpus_revision'),
                        (SELECT value FROM meta WHERE key='embedding_fingerprint'),
                        (SELECT max(rowid) FROM chunks),
                        (SELECT max(chunk_rowid) FROM chunk_vectors),
                        (SELECT max(rowid) FROM documents),
                        EXISTS(SELECT 1 FROM chunk_vectors WHERE quantized IS NULL)",
            )?
            .query_row([], |row| {
                Ok(Self {
                    corpus_revision: row.get(0)?,
                    embedding_fingerprint: row.get(1)?,
                    max_chunk_rowid: row.get(2)?,
                    max_vector_rowid: row.get(3)?,
                    max_document_rowid: row.get(4)?,
                    pending_vectors: row.get(5)?,
                })
            })?)
    }
}

/// Quantize every pending chunk vector (`quantized IS NULL`): chunks
/// re-embedded since, by this binary or an older one, or rows the open-time
/// migration backfilled. The partial index finds them without a scan.
pub(crate) fn quantize_pending_vectors(connection: &Connection) -> Result<usize> {
    let pending = {
        let mut statement = connection.prepare_cached(
            "SELECT v.chunk_rowid,c.embedding_blob,c.embedding_json
             FROM chunk_vectors v JOIN chunks c ON c.rowid=v.chunk_rowid
             WHERE v.quantized IS NULL",
        )?;
        let mut rows = statement.query([])?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next()? {
            let quantized = match row.get_ref(1)? {
                ValueRef::Blob(blob) => decode_embedding(blob)
                    .map(|embedding| quantize_embedding(&embedding))
                    .unwrap_or_default(),
                _ => serde_json::from_str::<Vec<f32>>(row.get_ref(2)?.as_str().unwrap_or(""))
                    .map(|embedding| quantize_embedding(&embedding))
                    .unwrap_or_default(),
            };
            pending.push((row.get::<_, i64>(0)?, quantized));
        }
        pending
    };
    let mut update =
        connection.prepare_cached("UPDATE chunk_vectors SET quantized=?2 WHERE chunk_rowid=?1")?;
    for (rowid, quantized) in &pending {
        update.execute(params![rowid, quantized])?;
    }
    Ok(pending.len())
}

const DOCTOR_SAMPLE_QUERY: &str = "SELECT c.id,d.source,d.source_id,d.title,d.uri,c.content,
       d.acl_json,c.embedding_blob,c.embedding_json,d.updated_at,c.strategy,c.parent_key,
       c.previous_key,c.next_key,d.metadata_json
FROM chunks c LEFT JOIN documents d ON d.id=c.document_id
ORDER BY c.rowid LIMIT ?1";

const DOCTOR_VECTOR_QUERY: &str = "SELECT typeof(embedding_blob),length(embedding_blob),
       CASE WHEN embedding_blob IS NULL OR
                 (typeof(embedding_blob)='blob' AND length(embedding_blob)<=?1)
            THEN embedding_blob END,
       typeof(embedding_json),length(CAST(embedding_json AS BLOB)),
       CASE WHEN typeof(embedding_json)='text' AND
                 length(CAST(embedding_json AS BLOB))<=?1
            THEN embedding_json END
FROM chunks ORDER BY rowid LIMIT ?2";

impl SqliteVectorIndex {
    pub(super) fn doctor_vector_query<'a>(
        &self,
        connection: &'a Connection,
    ) -> rusqlite::Result<rusqlite::Statement<'a>> {
        connection.prepare(DOCTOR_VECTOR_QUERY)
    }

    pub(super) fn doctor_chunk_query<'a>(
        &self,
        connection: &'a Connection,
    ) -> rusqlite::Result<rusqlite::CachedStatement<'a>> {
        connection.prepare_cached(DOCTOR_SAMPLE_QUERY)
    }
}
