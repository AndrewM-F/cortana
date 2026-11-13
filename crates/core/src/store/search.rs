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
        // This is a brute-force scan over every chunk in scope, so keep the
        // per-row work minimal: decide each distinct ACL once, skip rows the
        // principal cannot see before decoding their vectors, score blobs in
        // place without allocating a `Vec<f32>`, and allocate a row's id only
        // when it enters the top-`limit` heap.
        let query_norm = embedding_norm(query_embedding);
        let connection = self.reader();
        let sql = format!(
            "SELECT c.id,c.embedding_blob,c.embedding_json,d.acl_json
             FROM chunks c JOIN documents d ON d.id=c.document_id
             WHERE {}",
            document_scope_filter(project, source)
        );
        let mut statement = connection.prepare_cached(&sql)?;
        let mut rows = statement.query(params![project, source])?;
        let mut acl_decisions = HashMap::<String, bool>::new();
        let mut best = BinaryHeap::<Reverse<SemanticCandidate>>::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let acl_json = row.get_ref(3)?.as_str()?;
            let allowed = match acl_decisions.get(acl_json) {
                Some(allowed) => *allowed,
                None => {
                    let acl = serde_json::from_str::<Vec<String>>(acl_json).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(error))
                    })?;
                    let allowed = acl_allows(&acl, principal_acl);
                    acl_decisions.insert(acl_json.to_owned(), allowed);
                    allowed
                }
            };
            if !allowed {
                continue;
            }
            let score = match row.get_ref(1)? {
                ValueRef::Blob(blob) => cosine_with_encoded(query_embedding, query_norm, blob)
                    .map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(1, Type::Blob, error.into())
                    })?,
                ValueRef::Null => {
                    let embedding = serde_json::from_str::<Vec<f32>>(row.get_ref(2)?.as_str()?)
                        .map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                2,
                                Type::Text,
                                Box::new(error),
                            )
                        })?;
                    cosine(query_embedding, &embedding)
                }
                other => {
                    return Err(rusqlite::Error::InvalidColumnType(
                        1,
                        "embedding_blob".into(),
                        other.data_type(),
                    )
                    .into());
                }
            };
            let id = row.get_ref(0)?.as_str()?;
            if best.len() < limit {
                best.push(Reverse(SemanticCandidate {
                    id: id.to_owned(),
                    score,
                }));
            } else if best.peek().is_some_and(|current| {
                // Better than the worst kept candidate: a higher score, or an
                // equal score with a smaller id (the final ranking order).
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
        Ok(ranked)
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
            let acl = serde_json::from_str::<Vec<String>>(&acl_json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(2, Type::Text, Box::new(error))
            })?;
            if !acl_allows(&acl, principal_acl) {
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

    pub fn lexical_ids_scoped(
        &self,
        query: &str,
        project: Option<&str>,
        source: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<String>> {
        let connection = self.reader();
        let terms = lexical_query_terms(query);
        if terms.is_empty() {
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
        let mut statement = connection.prepare_cached(
            "SELECT f.chunk_id,d.acl_json FROM chunks_fts f
             JOIN chunks c ON c.id=f.chunk_id
             JOIN documents d ON d.id=c.document_id
             WHERE chunks_fts MATCH ?1
               AND (?2 IS NULL OR d.project=?2)
               AND (?3 IS NULL OR d.source=?3)
             ORDER BY bm25(chunks_fts) LIMIT ?4",
        )?;
        let candidate_limit = limit.saturating_mul(8).max(limit);
        let mut allowed = Vec::new();
        let mut seen = HashSet::new();
        for safe_query in searches {
            let rows = statement.query_map(
                params![safe_query, project, source, candidate_limit as i64],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?;
            for row in rows {
                let (id, acl) = row?;
                let acl: Vec<String> = serde_json::from_str(&acl)?;
                if acl_allows(&acl, principal_acl) && seen.insert(id.clone()) {
                    allowed.push(id);
                    if allowed.len() == limit {
                        return Ok(allowed);
                    }
                }
            }
        }
        Ok(allowed)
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
