//! Vector search through a remote index while metadata and ACLs stay local.
//!
//! A [`RemoteVectorSearch`] (Cloudflare Vectorize, pgvector) holds a copy of
//! each chunk's vector under an opaque remote id, in one namespace per
//! workspace (project). A semantic search asks it for the nearest remote ids,
//! then this store maps them to chunks, keeps only those that are in scope and
//! visible to the principal and rescores them exactly from their local `f32`
//! vectors, as the local scan does. The remote index never sees a document, an ACL or a query
//! other than its vector, and it can only propose candidates: an id it
//! returns for a deleted, out-of-scope or hidden chunk is dropped here.
//!
//! An error from the remote index fails the semantic search, and retrieval
//! falls back to lexical ranking with its degraded flag set.
//!
//! Remote ids are digests of chunk ids (64 hex characters, the Vectorize
//! limit), so they name no source or document. The ledger table records
//! which vectors the remote index holds under which id: a push uploads only
//! new or changed vectors and deletes the remote copies of chunks that no
//! longer exist locally, and a search maps the ids it gets back to chunks.

use super::search::{SemanticCandidate, offer_semantic_candidate, ranked_semantic_candidates};
use super::*;

/// Namespaces (projects) a store may spread over one remote index.
const MAX_REMOTE_NAMESPACES: usize = 64;

/// A remote vector index, as the store's semantic search uses it.
pub trait RemoteVectorSearch: Send + Sync {
    /// A short backend name, recorded in the ledger (`vectorize`, `pgvector`).
    fn backend(&self) -> &str;
    /// The most ids one query may ask for.
    fn max_top_k(&self) -> usize;
    /// The remote ids of the `top_k` vectors in `namespace` nearest to
    /// `vector`, best first.
    fn query(&self, namespace: &str, vector: &[f32], top_k: usize) -> Result<Vec<String>>;
}

/// One local chunk vector to copy to a remote index.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteVectorRecord {
    /// The id the remote index stores the vector under; see [`remote_id`].
    pub remote_id: String,
    pub chunk_id: String,
    pub namespace: String,
    pub vector: Vec<f32>,
    /// Changes whenever the vector or its namespace changes.
    pub fingerprint: String,
}

/// What a push must do to bring a remote index up to date.
#[derive(Debug, Default)]
pub struct RemoteVectorPlan {
    pub upserts: Vec<RemoteVectorRecord>,
    /// (namespace, remote id) of remote vectors whose chunk is gone or moved.
    pub deletes: Vec<(String, String)>,
    pub unchanged: usize,
}

/// The namespace a project's vectors live in: the project name when it is a
/// short printable name, otherwise a stable digest of it.
pub fn remote_namespace(project: &str) -> String {
    if !project.is_empty()
        && project.len() <= 48
        && project
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        project.to_owned()
    } else {
        format!("p-{}", &hex_digest(project.as_bytes())[..32])
    }
}

/// The remote id of a chunk: the hex SHA-256 of its id.
pub fn remote_id(chunk_id: &str) -> String {
    hex_digest(chunk_id.as_bytes())
}

fn fingerprint(namespace: &str, embedding: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(namespace.as_bytes());
    digest.update([0]);
    digest.update(embedding);
    let digest = digest.finalize();
    digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn ensure_ledger(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS remote_vector_ledger(
             backend TEXT NOT NULL,
             chunk_id TEXT NOT NULL,
             remote_id TEXT NOT NULL,
             namespace TEXT NOT NULL,
             fingerprint TEXT NOT NULL,
             PRIMARY KEY(backend, chunk_id)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS remote_vector_ledger_remote
             ON remote_vector_ledger(backend, remote_id);",
    )?;
    Ok(())
}

impl Store {
    /// Search through `remote` from now on, or locally again with `None`.
    pub fn configure_remote_vectors(
        &self,
        remote: Option<Arc<dyn RemoteVectorSearch>>,
    ) -> Result<()> {
        if remote.is_some() {
            ensure_ledger(&self.writer())?;
        }
        *self
            .remote_vectors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = remote;
        Ok(())
    }

    pub(super) fn remote_vector_search(&self) -> Option<Arc<dyn RemoteVectorSearch>> {
        self.remote_vectors
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The uploads and deletes that bring `backend`'s copy up to date, from
    /// the store's vectors and the ledger of what was pushed before.
    pub fn plan_remote_vector_push(&self, backend: &str) -> Result<RemoteVectorPlan> {
        {
            let writer = self.writer();
            ensure_ledger(&writer)?;
        }
        let reader = self.reader();
        let connection = reader.unchecked_transaction()?;
        let mut pushed = HashMap::<String, (String, String)>::new();
        {
            let mut statement = connection.prepare(
                "SELECT chunk_id,namespace,fingerprint FROM remote_vector_ledger WHERE backend=?1",
            )?;
            let mut rows = statement.query([backend])?;
            while let Some(row) = rows.next()? {
                pushed.insert(row.get(0)?, (row.get(1)?, row.get(2)?));
            }
        }
        let mut plan = RemoteVectorPlan::default();
        let mut statement = connection.prepare(
            "SELECT c.id,d.project,c.embedding_blob FROM chunks c
             JOIN documents d ON d.id=c.document_id
             WHERE c.embedding_blob IS NOT NULL ORDER BY c.rowid",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let chunk_id: String = row.get(0)?;
            let namespace = remote_namespace(row.get_ref(1)?.as_str()?);
            let blob = row.get_ref(2)?.as_blob()?;
            let print = fingerprint(&namespace, blob);
            match pushed.remove(&chunk_id) {
                Some((previous_namespace, previous)) if previous == print => {
                    debug_assert_eq!(previous_namespace, namespace);
                    plan.unchanged += 1;
                    continue;
                }
                Some((previous_namespace, _)) if previous_namespace != namespace => {
                    plan.deletes
                        .push((previous_namespace, remote_id(&chunk_id)));
                }
                _ => {}
            }
            plan.upserts.push(RemoteVectorRecord {
                remote_id: remote_id(&chunk_id),
                chunk_id,
                namespace,
                vector: decode_embedding(blob)?,
                fingerprint: print,
            });
        }
        plan.deletes.extend(
            pushed
                .into_iter()
                .map(|(chunk_id, (namespace, _))| (namespace, remote_id(&chunk_id))),
        );
        plan.deletes.sort();
        Ok(plan)
    }

    /// Record that `backend` now holds `upserted` and no longer holds
    /// `deleted`. Call it only after the remote writes succeeded.
    pub fn record_remote_vector_push(
        &self,
        backend: &str,
        upserted: &[RemoteVectorRecord],
        deleted: &[(String, String)],
    ) -> Result<()> {
        let mut writer = self.writer();
        ensure_ledger(&writer)?;
        let transaction = writer.transaction()?;
        {
            let mut delete = transaction.prepare_cached(
                "DELETE FROM remote_vector_ledger
                 WHERE backend=?1 AND remote_id=?2 AND namespace=?3",
            )?;
            for (namespace, remote_id) in deleted {
                delete.execute(params![backend, remote_id, namespace])?;
            }
            let mut upsert = transaction.prepare_cached(
                "INSERT INTO remote_vector_ledger(backend,chunk_id,remote_id,namespace,fingerprint)
                 VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(backend,chunk_id) DO UPDATE
                 SET remote_id=excluded.remote_id, namespace=excluded.namespace,
                     fingerprint=excluded.fingerprint",
            )?;
            for record in upserted {
                upsert.execute(params![
                    backend,
                    record.chunk_id,
                    record.remote_id,
                    record.namespace,
                    record.fingerprint
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// The semantic search through the remote index: candidates from every
    /// namespace in scope, filtered by scope and ACL here, rescored exactly.
    pub(super) fn remote_semantic_ids_scoped(
        &self,
        remote: &dyn RemoteVectorSearch,
        query_embedding: &[f32],
        project: Option<&str>,
        source: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<(String, f32)>> {
        let namespaces = match project {
            Some(project) => vec![remote_namespace(project)],
            None => {
                let reader = self.reader();
                let mut statement =
                    reader.prepare_cached("SELECT DISTINCT project FROM documents LIMIT ?1")?;
                let projects = statement
                    .query_map([MAX_REMOTE_NAMESPACES as i64 + 1], |row| {
                        row.get::<_, String>(0)
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                anyhow::ensure!(
                    projects.len() <= MAX_REMOTE_NAMESPACES,
                    "an unscoped remote vector search spans more than {MAX_REMOTE_NAMESPACES} projects"
                );
                projects
                    .iter()
                    .map(|project| remote_namespace(project))
                    .collect()
            }
        };
        let top_k = limit
            .saturating_mul(2)
            .saturating_add(64)
            .min(remote.max_top_k())
            .max(1);
        let mut remote_ids = Vec::new();
        for namespace in &namespaces {
            remote_ids.extend(remote.query(namespace, query_embedding, top_k)?);
        }
        let candidates = {
            let reader = self.reader();
            let mut lookup = reader.prepare_cached(
                "SELECT chunk_id FROM remote_vector_ledger WHERE backend=?1 AND remote_id=?2",
            )?;
            let mut candidates = Vec::with_capacity(remote_ids.len());
            for remote_id in &remote_ids {
                if let Some(chunk_id) = lookup
                    .query_row(params![remote.backend(), remote_id], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()?
                {
                    candidates.push(chunk_id);
                }
            }
            candidates
        };
        self.rescore_chunk_ids_scoped(
            query_embedding,
            &candidates,
            project,
            source,
            limit,
            principal_acl,
        )
    }

    /// The `limit` best of `chunk_ids` in scope and visible to
    /// `principal_acl`, scored exactly from their stored vectors.
    pub fn rescore_chunk_ids_scoped(
        &self,
        query_embedding: &[f32],
        chunk_ids: &[String],
        project: Option<&str>,
        source: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<(String, f32)>> {
        if limit == 0 || chunk_ids.is_empty() {
            return Ok(Vec::new());
        }
        let query_norm = embedding_norm(query_embedding);
        let reader = self.reader();
        let connection = reader.unchecked_transaction()?;
        let code_branch = self.code_branch.as_ref();
        let branch_filter = CodeBranch::filter(code_branch, 4);
        let mut lookup = connection.prepare_cached(&format!(
            "SELECT c.rowid,d.rowid,d.acl_json FROM chunks c
             JOIN documents d ON d.id=c.document_id
             WHERE c.id=?1 AND (?2 IS NULL OR d.project=?2)
               AND (?3 IS NULL OR d.source=?3) AND {branch_filter}"
        ))?;
        let mut acl_decisions = HashMap::<String, bool>::new();
        let mut rowids = Vec::new();
        let mut visible = HashSet::new();
        let mut seen = HashSet::new();
        for chunk_id in chunk_ids {
            if !seen.insert(chunk_id.as_str()) {
                continue;
            }
            let mut rows = lookup.query(params![
                chunk_id,
                project,
                source,
                CodeBranch::name(code_branch)
            ])?;
            let Some(row) = rows.next()? else {
                continue;
            };
            let acl_json = row.get_ref(2)?.as_str()?;
            let allowed = match acl_decisions.get(acl_json) {
                Some(allowed) => *allowed,
                None => {
                    let allowed = readable_acl(acl_json, chunk_id)
                        .is_some_and(|acl| acl_allows(&acl, principal_acl));
                    acl_decisions.insert(acl_json.to_owned(), allowed);
                    allowed
                }
            };
            if allowed {
                rowids.push(row.get::<_, i64>(0)?);
                visible.insert(row.get::<_, i64>(1)?);
            }
        }
        rowids.sort_unstable();
        let mut best = BinaryHeap::<Reverse<SemanticCandidate>>::with_capacity(limit);
        self.vector_index.rescore(
            &connection,
            &rowids,
            ExactQuery {
                vector: query_embedding,
                norm: query_norm,
            },
            &|document_rowid| visible.contains(&document_rowid),
            &mut |id, score| offer_semantic_candidate(&mut best, limit, id, score),
        )?;
        Ok(ranked_semantic_candidates(best))
    }
}
