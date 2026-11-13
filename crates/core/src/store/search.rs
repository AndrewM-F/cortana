use super::*;

impl Store {
    #[cfg(test)]
    pub fn semantic_ids(
        &self,
        query_embedding: &[f32],
        project: Option<&str>,
        source: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, f32)>> {
        self.semantic_ids_scoped(query_embedding, project, source, limit, &["*".into()])
    }

    /// The `limit` chunks in scope most similar to `query_embedding`, best
    /// first, ties by id.
    ///
    /// A brute-force scan over every chunk in scope, in two steps. The scan
    /// reads `chunk_vectors`, int8 vectors about a tenth the size of the
    /// `chunks` rows (each of which fills a 4 KiB page), and keeps the
    /// `2 * limit + 64` best approximate scores plus every row tied with the
    /// last of them. Those candidates are then rescored exactly from their
    /// stored `f32` vectors and ranked as the exact scan ranks them. On the
    /// 16k-document benchmark the exact top 80 needed at most the 87 best
    /// approximate candidates; this keeps 224. Rows without a quantized
    /// vector (written by an older binary, or not quantizable) are always
    /// rescored. With the vector cache configured, the scan reads the same
    /// rows from memory (see `vector_cache`).
    pub fn semantic_ids_scoped(
        &self,
        query_embedding: &[f32],
        project: Option<&str>,
        source: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<(String, f32)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let query_norm = embedding_norm(query_embedding);
        if !query_norm.is_normal() {
            // Zero or non-finite: every score is equal or NaN, and the exact
            // ranking falls back to ids, which the prefilter cannot know.
            return self.semantic_ids_exact_scoped(
                query_embedding,
                project,
                source,
                limit,
                principal_acl,
            );
        }
        let reader = self.reader();
        // The ACL preload, the scan and the rescoring read one snapshot.
        let connection = reader.unchecked_transaction()?;
        if !chunk_vectors_aligned(&connection)? {
            // Another process appended chunks without vector rows; they are
            // filled in when the store is next opened.
            drop(connection);
            drop(reader);
            return self.semantic_ids_exact_scoped(
                query_embedding,
                project,
                source,
                limit,
                principal_acl,
            );
        }
        let keep = limit.saturating_mul(2).saturating_add(64);
        let mut prefilter = ApproximateTopK::new(keep);
        let mut rescore_always = Vec::new();
        let cached = if self.vector_cache.enabled() {
            self.vector_cache.snapshot(&connection)?
        } else {
            None
        };
        let visibility = if let Some(snapshot) = cached {
            let visible = snapshot.visibility(project, source, principal_acl);
            snapshot.scan(
                query_embedding,
                query_norm,
                project.is_some() || source.is_some(),
                &visible,
                |score, chunk_rowid| prefilter.offer(score, chunk_rowid),
                |chunk_rowid| rescore_always.push(chunk_rowid),
            );
            Visibility::Cached { snapshot, visible }
        } else {
            // Visibility of every document in scope, by rowid, from the covering
            // scope index. Each distinct ACL is parsed once.
            let mut acl_decisions = HashMap::<String, Option<bool>>::new();
            let mut visible = HashMap::<i64, bool>::new();
            {
                let mut statement = connection.prepare_cached(&format!(
                    "SELECT d.rowid,d.acl_json,d.id FROM documents d WHERE {}",
                    document_scope_filter(project, source)
                ))?;
                let mut rows = statement.query(params![project, source])?;
                while let Some(row) = rows.next()? {
                    let acl_json = row.get_ref(1)?.as_str()?;
                    let decision = match acl_decisions.get(acl_json) {
                        Some(decision) => *decision,
                        None => {
                            let decision = serde_json::from_str::<Vec<String>>(acl_json)
                                .ok()
                                .map(|acl| acl_allows(&acl, principal_acl));
                            acl_decisions.insert(acl_json.to_owned(), decision);
                            decision
                        }
                    };
                    if decision.is_none() {
                        tracing::warn!(
                            document_id = row.get_ref(2)?.as_str()?,
                            "skipping the chunks of a document with an unreadable ACL in a vector search"
                        );
                    }
                    visible.insert(row.get(0)?, decision == Some(true));
                }
            }
            // An unscoped search reads `chunk_vectors` in order; a scoped one
            // walks the documents in scope and their vector rowids through the
            // covering indexes, then looks each vector up by rowid.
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
            {
                let mut statement = connection.prepare_cached(&sql)?;
                let mut rows = statement.query(params![project, source])?;
                // A document's chunks are stored together, so most rows reuse
                // the previous row's decision.
                let mut last_document: Option<(i64, bool)> = None;
                while let Some(row) = rows.next()? {
                    let chunk_rowid: i64 = row.get(0)?;
                    let Some(document_rowid) = row.get::<_, Option<i64>>(1)? else {
                        rescore_always.push(chunk_rowid);
                        continue;
                    };
                    let allowed = match last_document {
                        Some((rowid, allowed)) if rowid == document_rowid => allowed,
                        _ => {
                            let allowed = visible.get(&document_rowid).copied().unwrap_or(false);
                            last_document = Some((document_rowid, allowed));
                            allowed
                        }
                    };
                    if !allowed {
                        continue;
                    }
                    match row.get_ref(2)? {
                        ValueRef::Blob(quantized) if quantized.len() == query_embedding.len() => {
                            prefilter.offer(
                                cosine_with_quantized(query_embedding, query_norm, quantized),
                                chunk_rowid,
                            );
                        }
                        // Pending, unquantizable, or of another dimension (which
                        // scores zero, tied with every other such row).
                        _ => rescore_always.push(chunk_rowid),
                    }
                }
            }
            Visibility::Scanned(visible)
        };
        let mut candidates = prefilter.into_rowids();
        candidates.extend(rescore_always);
        candidates.sort_unstable();
        candidates.dedup();

        // Rescore exactly. The document is re-read through the chunk, so a
        // stale document rowid in `chunk_vectors` can only drop a row, never
        // show one the principal may not see.
        let mut lookup = connection.prepare_cached(
            "SELECT c.id,c.embedding_blob,c.embedding_json,d.rowid
             FROM chunks c JOIN documents d ON d.id=c.document_id
             WHERE c.rowid=?1",
        )?;
        let mut best = BinaryHeap::<Reverse<SemanticCandidate>>::with_capacity(limit);
        for chunk_rowid in candidates {
            let mut rows = lookup.query([chunk_rowid])?;
            let Some(row) = rows.next()? else {
                continue;
            };
            if !visibility.allows(row.get(3)?) {
                continue;
            }
            let score = exact_chunk_score(row, query_embedding, query_norm)?;
            offer_semantic_candidate(&mut best, limit, row.get_ref(0)?.as_str()?, score);
        }
        Ok(ranked_semantic_candidates(best))
    }

    /// The exact vector scan: every chunk in scope, scored from its stored
    /// `f32` vector. [`Store::semantic_ids_scoped`] returns the same ranking
    /// from the quantized prefilter; this full scan is its fallback and the
    /// reference the tests and the benchmark compare it with.
    #[doc(hidden)]
    pub fn semantic_ids_exact_scoped(
        &self,
        query_embedding: &[f32],
        project: Option<&str>,
        source: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<(String, f32)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        // This is a brute-force scan over every chunk in scope, so keep the
        // per-row work minimal: decide each distinct ACL once, skip rows the
        // principal cannot see before decoding their vectors, score blobs in
        // place without allocating a `Vec<f32>`, and allocate a row's id only
        // when it enters the top-`limit` heap.
        let query_norm = embedding_norm(query_embedding);
        let reader = self.reader();
        // The ACL preload and the chunk scan read one snapshot.
        let connection = reader.unchecked_transaction()?;
        let mut acl_decisions = HashMap::<String, Option<bool>>::new();
        // `None` marks an ACL that does not parse; that document's chunks
        // are skipped with a warning.
        let mut decide = |acl_json: &str| -> Option<bool> {
            if let Some(decision) = acl_decisions.get(acl_json) {
                return *decision;
            }
            let decision = serde_json::from_str::<Vec<String>>(acl_json)
                .ok()
                .map(|acl| acl_allows(&acl, principal_acl));
            acl_decisions.insert(acl_json.to_owned(), decision);
            decision
        };
        // Without a scope filter, read every document's ACL in one pass over
        // the covering scope index, then scan `chunks` alone. Joining each
        // chunk to its document cost a primary-key lookup per document
        // (3 us each, half of a 16k-document scan); the in-memory map costs
        // one hash lookup per document. A scoped scan keeps the join, which
        // the planner drives from that same index.
        let unscoped = project.is_none() && source.is_none();
        let mut documents = HashMap::<String, Option<bool>>::new();
        let sql = if unscoped {
            let mut statement = connection.prepare_cached(DOCUMENT_ACLS_QUERY)?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let decision = decide(row.get_ref(1)?.as_str()?);
                documents.insert(row.get_ref(0)?.as_str()?.to_owned(), decision);
            }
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
        // The previous row's document and its decision: a document's chunks
        // are stored together, so most rows skip the hash lookup.
        let mut last_document: Option<(String, Option<bool>)> = None;
        let mut best = BinaryHeap::<Reverse<SemanticCandidate>>::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let decision = if unscoped {
                let document_id = row.get_ref(3)?.as_str()?;
                match &last_document {
                    Some((id, decision)) if id == document_id => *decision,
                    _ => {
                        // A chunk without its document is dropped, as by a join.
                        let decision = documents.get(document_id).copied().unwrap_or(Some(false));
                        last_document = Some((document_id.to_owned(), decision));
                        decision
                    }
                }
            } else {
                decide(row.get_ref(3)?.as_str()?)
            };
            match decision {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    warn_unreadable_chunk_acl(row.get_ref(0)?.as_str()?);
                    continue;
                }
            }
            let score = exact_chunk_score(row, query_embedding, query_norm)?;
            offer_semantic_candidate(&mut best, limit, row.get_ref(0)?.as_str()?, score);
        }
        Ok(ranked_semantic_candidates(best))
    }

    #[cfg(test)]
    pub fn chunks_by_ids(&self, ids: &[String]) -> Result<Vec<StoredChunk>> {
        self.chunks_by_ids_scoped(ids, &["*".into()])
    }

    pub fn chunks_by_ids_scoped(
        &self,
        ids: &[String],
        principal_acl: &[String],
    ) -> Result<Vec<StoredChunk>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = std::iter::repeat_n("?", ids.len())
            .collect::<Vec<_>>()
            .join(",");
        // Ranking candidates are already scored; their vectors are never read,
        // so do not fetch or decode them (`embedding` stays empty).
        let sql = format!(
            "SELECT c.id,d.source,d.source_id,d.title,d.uri,c.content,d.acl_json,
                    NULL,NULL,d.updated_at,c.strategy,
                    c.parent_key,c.previous_key,c.next_key,d.metadata_json
             FROM chunks c JOIN documents d ON d.id=c.document_id
             WHERE c.id IN ({placeholders})"
        );
        let connection = self.reader();
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(ids), row_to_chunk_without_embedding)?;
        rows.filter_map(|row| match row {
            Ok(chunk) if acl_allows(&chunk.acl, principal_acl) => Some(Ok(chunk)),
            Ok(_) => None,
            // Column 6 is the document ACL: hide that chunk, keep the rest.
            Err(rusqlite::Error::FromSqlConversionFailure(6, _, error)) => {
                tracing::warn!(%error, "skipping a chunk whose document ACL is unreadable");
                None
            }
            Err(error) => Some(Err(error)),
        })
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    pub fn neighboring_content_scoped(
        &self,
        ids: &[String],
        radius: usize,
        max_content_bytes: usize,
        principal_acl: &[String],
    ) -> Result<HashMap<String, String>> {
        if ids.is_empty() || max_content_bytes == 0 {
            return Ok(HashMap::new());
        }
        let radius = radius.min(4);
        let maximum = max_content_bytes.min(64 * 1024);
        let placeholders = std::iter::repeat_n("?", ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT seed.id,n.content,d.acl_json
             FROM chunks seed
             JOIN chunks n ON n.document_id=seed.document_id
             JOIN documents d ON d.id=seed.document_id
             WHERE seed.id IN ({placeholders})
               AND n.ordinal BETWEEN seed.ordinal-{radius} AND seed.ordinal+{radius}
             ORDER BY seed.id,n.ordinal"
        );
        let connection = self.reader();
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(ids), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut expanded = HashMap::<String, String>::new();
        let mut complete = HashSet::<String>::new();
        for row in rows {
            let (seed_id, content, acl_json) = row?;
            if complete.contains(&seed_id) {
                continue;
            }
            if !readable_acl(&acl_json, &seed_id).is_some_and(|acl| acl_allows(&acl, principal_acl))
            {
                complete.insert(seed_id);
                continue;
            }
            let value = expanded.entry(seed_id.clone()).or_default();
            append_reconstructed_chunk(value, &content);
            if value.len() > maximum {
                value.truncate(previous_char_boundary(value, maximum));
                complete.insert(seed_id);
            }
        }
        Ok(expanded)
    }

    #[cfg(test)]
    pub fn lexical_ids(
        &self,
        query: &str,
        project: Option<&str>,
        source: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        self.lexical_ids_scoped(query, project, source, limit, &["*".into()])
    }

    /// Chunk ids matching `query` in FTS rank order (bm25, then rowid),
    /// in scope and visible to `principal_acl`, at most `limit`.
    ///
    /// The query runs as a sequence of searches (every term, the first term
    /// with each other term, any term); each contributes the visible rows
    /// among its first `8 * limit` in-scope matches until `limit` ids are
    /// found.
    ///
    /// FTS5 computes bm25 for every row it ranks and has no top-k pruning,
    /// so that is the cost to cut: a scoped search ranks only the rows in
    /// scope (a rowid set read from the scope index, tested by a SQL function
    /// before bm25 runs) and stops the sort at the candidate limit, where it
    /// used to rank and sort every match and drop the out-of-scope rows
    /// afterwards. Every ranked row is still resolved through its chunk id,
    /// so the result is the one the unfiltered ranking gives.
    pub fn lexical_ids_scoped(
        &self,
        query: &str,
        project: Option<&str>,
        source: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<String>> {
        let terms = lexical_query_terms(query);
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let disjunction = terms.join(" OR ");
        let mut searches = Vec::new();
        if terms.len() > 1 {
            if terms.len() > 2 {
                searches.push(terms.join(" AND "));
            }
            for right in 1..terms.len().min(12) {
                searches.push(format!("{} AND {}", terms[0], terms[right]));
            }
        }
        searches.push(disjunction);
        let reader = self.reader();
        // The scope set, the rankings and the rows they resolve read one
        // snapshot, so a continued ranking picks up exactly where the
        // bounded one stopped.
        let connection = reader.unchecked_transaction()?;
        let scoped = project.is_some() || source.is_some();
        let scope = if scoped {
            lexical_scope_rowids(&connection, project, source)?
        } else {
            None
        };
        let scope_guard = scope.map(LexicalScopeGuard::install);
        // Rank the FTS matches first and resolve chunk, scope and ACL only
        // for the rows taken in rank order. Joining before `ORDER BY bm25`
        // made SQLite look up the chunk and document of every match (a
        // common term matches most of the corpus) only to keep the top few.
        // A ranking is bounded by the candidate limit when every row it
        // returns is in scope: always without a scope, and with the scope
        // set otherwise. Without the set (an index written by an older
        // binary) every match is ranked and filtered here, as before.
        let candidate_limit = limit.saturating_mul(8).max(limit);
        let bounded = !scoped || scope_guard.is_some();
        let mut ranked = connection.prepare_cached(if scoped && bounded {
            "SELECT rowid FROM chunks_fts
             WHERE chunks_fts MATCH ?1 AND cortana_lexical_scope(rowid)
             ORDER BY bm25(chunks_fts),rowid LIMIT ?2 OFFSET ?3"
        } else {
            "SELECT rowid FROM chunks_fts WHERE chunks_fts MATCH ?1
             ORDER BY bm25(chunks_fts),rowid LIMIT ?2 OFFSET ?3"
        })?;
        // The same chunk-id join as before, applied to one ranked row.
        let mut resolve = connection.prepare_cached(
            "SELECT c.id,d.acl_json FROM chunks_fts f
             JOIN chunks c ON c.id=f.chunk_id
             JOIN documents d ON d.id=c.document_id
             WHERE f.rowid=?1
               AND (?2 IS NULL OR d.project=?2)
               AND (?3 IS NULL OR d.source=?3)",
        )?;
        let mut acl_decisions = HashMap::<String, bool>::new();
        let mut allowed = Vec::new();
        let mut seen = HashSet::new();
        let first_page = if bounded {
            i64::try_from(candidate_limit).unwrap_or(i64::MAX)
        } else {
            -1
        };
        for safe_query in searches {
            let mut taken = 0_usize;
            let mut fetched = 0_i64;
            let mut page = first_page;
            // A bounded ranking holds only rows in scope, but a row can still
            // fail to resolve (an FTS row without its chunk); when that
            // leaves the page short, the rest of the ranking is read once,
            // unbounded, from where the page ended.
            'ranking: loop {
                let mut rows = ranked.query(params![safe_query, page, fetched])?;
                let mut page_rows = 0_i64;
                while taken < candidate_limit {
                    let Some(row) = rows.next()? else {
                        break;
                    };
                    page_rows += 1;
                    let rowid: i64 = row.get(0)?;
                    let Some((id, acl_allowed)) = resolve
                        .query_row(params![rowid, project, source], |row| {
                            let acl_json = row.get_ref(1)?.as_str()?;
                            let acl_allowed = match acl_decisions.get(acl_json) {
                                Some(allowed) => *allowed,
                                None => {
                                    let allowed = readable_acl(acl_json, row.get_ref(0)?.as_str()?)
                                        .is_some_and(|acl| acl_allows(&acl, principal_acl));
                                    acl_decisions.insert(acl_json.to_owned(), allowed);
                                    allowed
                                }
                            };
                            Ok((row.get::<_, String>(0)?, acl_allowed))
                        })
                        .optional()?
                    else {
                        continue;
                    };
                    taken += 1;
                    if acl_allowed && seen.insert(id.clone()) {
                        allowed.push(id);
                        if allowed.len() == limit {
                            return Ok(allowed);
                        }
                    }
                }
                fetched += page_rows;
                if page < 0 || taken >= candidate_limit || page_rows < page {
                    break 'ranking;
                }
                page = -1;
            }
        }
        Ok(allowed)
    }
}

/// The rowids of the chunks whose documents are in scope, for
/// `cortana_lexical_scope`, or `None` when the FTS index or `chunk_vectors`
/// may not be keyed by chunk rowid: an older binary wrote to the store since
/// it was opened.
fn lexical_scope_rowids(
    connection: &Connection,
    project: Option<&str>,
    source: Option<&str>,
) -> Result<Option<RowidSet>> {
    if !chunk_vectors_aligned(connection)? || !chunk_fts_aligned(connection)? {
        return Ok(None);
    }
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
    Ok(Some(RowidSet::new(rowids)))
}

/// Whether the newest FTS row belongs to the chunk with its rowid, as the
/// store's own writes keep it. The open-time migration re-keys an index an
/// older binary wrote; until then, rows are matched by chunk id only.
fn chunk_fts_aligned(connection: &Connection) -> Result<bool> {
    Ok(connection
        .prepare_cached(
            "SELECT (SELECT chunk_id FROM chunks_fts ORDER BY rowid DESC LIMIT 1)
                    IS (SELECT id FROM chunks WHERE rowid=(SELECT max(rowid) FROM chunks_fts))",
        )?
        .query_row([], |row| row.get(0))?)
}

/// A set of rowids, as a bitmap when they are small enough.
pub(super) enum RowidSet {
    Bits(Vec<u64>),
    Sparse(HashSet<i64>),
}

impl RowidSet {
    /// Bitmaps up to 2 MiB (16M rowids); larger or negative rowids hash.
    const MAX_BITMAP_ROWID: i64 = 1 << 24;

    fn new(rowids: Vec<i64>) -> Self {
        let max = rowids.iter().copied().max().unwrap_or(0);
        let min = rowids.iter().copied().min().unwrap_or(0);
        if min < 0 || max >= Self::MAX_BITMAP_ROWID {
            return Self::Sparse(rowids.into_iter().collect());
        }
        let mut bits = vec![0_u64; (max as usize >> 6) + 1];
        for rowid in rowids {
            bits[rowid as usize >> 6] |= 1 << (rowid & 63);
        }
        Self::Bits(bits)
    }

    fn contains(&self, rowid: i64) -> bool {
        match self {
            Self::Bits(bits) => usize::try_from(rowid).is_ok_and(|rowid| {
                bits.get(rowid >> 6)
                    .is_some_and(|word| word & (1 << (rowid & 63)) != 0)
            }),
            Self::Sparse(rowids) => rowids.contains(&rowid),
        }
    }
}

thread_local! {
    /// The scope `cortana_lexical_scope` tests against. SQLite calls the
    /// function on the thread that steps the statement, which is the thread
    /// that installed the scope.
    static LEXICAL_SCOPE: std::cell::RefCell<Option<RowidSet>> =
        const { std::cell::RefCell::new(None) };
}

/// Installs a lexical scope for this thread and removes it when dropped,
/// on every return and unwind path.
struct LexicalScopeGuard;

impl LexicalScopeGuard {
    fn install(scope: RowidSet) -> Self {
        LEXICAL_SCOPE.with(|slot| *slot.borrow_mut() = Some(scope));
        Self
    }
}

impl Drop for LexicalScopeGuard {
    fn drop(&mut self) {
        LEXICAL_SCOPE.with(|slot| slot.borrow_mut().take());
    }
}

/// Register `cortana_lexical_scope(rowid)` on a reader: true when the rowid
/// is in the scope this thread installed. It fails the statement when no
/// scope is installed, so it can never silently match nothing.
pub(super) fn register_lexical_scope_function(connection: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    connection.create_scalar_function(
        "cortana_lexical_scope",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DIRECTONLY,
        |context| {
            let rowid = context.get::<i64>(0)?;
            LEXICAL_SCOPE.with(|slot| match &*slot.borrow() {
                Some(scope) => Ok(scope.contains(rowid)),
                None => Err(rusqlite::Error::UserFunctionError(
                    "no lexical scope is installed on this thread".into(),
                )),
            })
        },
    )?;
    Ok(())
}

/// The exact cosine score of a row whose columns 1 and 2 are a chunk's
/// `embedding_blob` and `embedding_json`.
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

/// Keep `(id, score)` if it belongs in the best `limit` seen so far. The
/// id is allocated only when the row is kept.
fn offer_semantic_candidate(
    best: &mut BinaryHeap<Reverse<SemanticCandidate>>,
    limit: usize,
    id: &str,
    score: f32,
) {
    if best.len() < limit {
        best.push(Reverse(SemanticCandidate {
            id: id.to_owned(),
            score,
        }));
    } else if best.peek().is_some_and(|current| {
        // Better than the worst kept candidate: a higher score, or an equal
        // score with a smaller id (the final ranking order).
        score
            .total_cmp(&current.0.score)
            .then_with(|| current.0.id.as_str().cmp(id))
            .is_gt()
    }) {
        best.pop();
        best.push(Reverse(SemanticCandidate {
            id: id.to_owned(),
            score,
        }));
    }
}

/// Best first; equal scores by id.
fn ranked_semantic_candidates(best: BinaryHeap<Reverse<SemanticCandidate>>) -> Vec<(String, f32)> {
    let mut ranked = best
        .into_iter()
        .map(|Reverse(candidate)| (candidate.id, candidate.score))
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
    });
    ranked
}

fn warn_unreadable_chunk_acl(chunk_id: &str) {
    tracing::warn!(
        chunk_id,
        "skipping a chunk whose document ACL is unreadable in a vector search"
    );
}

/// The best `keep` approximate scores of a scan, plus every row tied with
/// the worst of them: rows with bit-identical vectors score identically, and
/// the exact ranking orders such ties by chunk id, which the scan does not
/// read. Keeping the whole tie lets the exact rescoring choose among them.
struct ApproximateTopK {
    keep: usize,
    best: BinaryHeap<Reverse<(OrderedScore, i64)>>,
    /// Rows that scored no better than the worst kept row when they were
    /// offered or evicted; those still tied with it at the end are kept.
    ties: Vec<(f32, i64)>,
}

#[derive(Clone, Copy, PartialEq)]
struct OrderedScore(f32);

impl Eq for OrderedScore {}

impl PartialOrd for OrderedScore {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedScore {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl ApproximateTopK {
    fn new(keep: usize) -> Self {
        Self {
            keep: keep.max(1),
            best: BinaryHeap::with_capacity(keep.max(1)),
            ties: Vec::new(),
        }
    }

    fn worst(&self) -> Option<f32> {
        self.best.peek().map(|Reverse((score, _))| score.0)
    }

    fn offer(&mut self, score: f32, rowid: i64) {
        if self.best.len() < self.keep {
            self.best.push(Reverse((OrderedScore(score), rowid)));
            return;
        }
        let worst = self.worst().expect("a full heap has a worst row");
        match score.total_cmp(&worst) {
            Ordering::Less => {}
            Ordering::Equal => self.ties.push((score, rowid)),
            Ordering::Greater => {
                if let Some(Reverse((evicted, evicted_rowid))) = self.best.pop() {
                    self.ties.push((evicted.0, evicted_rowid));
                }
                self.best.push(Reverse((OrderedScore(score), rowid)));
                // The worst kept score only rises; drop ties below it now
                // and then so the list stays bounded by the true ties.
                if self.ties.len() > self.keep.saturating_mul(4) {
                    let worst = self.worst().expect("a full heap has a worst row");
                    self.ties.retain(|(tied, _)| tied.total_cmp(&worst).is_ge());
                }
            }
        }
    }

    fn into_rowids(self) -> Vec<i64> {
        let worst = self.worst();
        let mut rowids = self
            .best
            .into_iter()
            .map(|Reverse((_, rowid))| rowid)
            .collect::<Vec<_>>();
        if let Some(worst) = worst {
            rowids.extend(
                self.ties
                    .into_iter()
                    .filter(|(score, _)| score.total_cmp(&worst).is_eq())
                    .map(|(_, rowid)| rowid),
            );
        }
        rowids
    }
}

/// Which documents a vector search may return, by rowid.
enum Visibility {
    Scanned(HashMap<i64, bool>),
    Cached {
        snapshot: Arc<vector_cache::VectorSnapshot>,
        visible: Vec<bool>,
    },
}

impl Visibility {
    fn allows(&self, document_rowid: i64) -> bool {
        match self {
            Self::Scanned(visible) => visible.get(&document_rowid).copied().unwrap_or(false),
            Self::Cached { snapshot, visible } => {
                snapshot.document_visible(visible, document_rowid)
            }
        }
    }
}

struct SemanticCandidate {
    id: String,
    score: f32,
}

impl PartialEq for SemanticCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.score.to_bits() == other.score.to_bits() && self.id == other.id
    }
}

impl Eq for SemanticCandidate {}

impl PartialOrd for SemanticCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Ordered from worst to best in the final ranking (score descending, then
/// id ascending), so the min-heap's top is the candidate to evict.
impl Ord for SemanticCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| other.id.cmp(&self.id))
    }
}
