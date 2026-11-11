use super::*;

impl Store {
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
        let connection = self.connection.lock().expect("store lock poisoned");
        let mut statement = connection.prepare(
            "SELECT c.id,c.embedding_blob,c.embedding_json,d.acl_json
             FROM chunks c JOIN documents d ON d.id=c.document_id
             WHERE (?1 IS NULL OR d.project=?1) AND (?2 IS NULL OR d.source=?2)",
        )?;
        let rows = statement.query_map(params![project, source], |row| {
            let id = row.get::<_, String>(0)?;
            let blob = row.get::<_, Option<Vec<u8>>>(1)?;
            let json = row.get::<_, String>(2)?;
            let acl = serde_json::from_str::<Vec<String>>(&row.get::<_, String>(3)?).map_err(
                |error| rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(error)),
            )?;
            let embedding = blob.map_or_else(
                || {
                    serde_json::from_str(&json).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(2, Type::Text, Box::new(error))
                    })
                },
                |blob| {
                    decode_embedding(&blob).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(1, Type::Blob, error.into())
                    })
                },
            )?;
            Ok((id, cosine(query_embedding, &embedding), acl))
        })?;
        let mut best = BinaryHeap::<Reverse<SemanticCandidate>>::with_capacity(limit);
        for row in rows {
            let (id, score, acl) = row?;
            if !acl_allows(&acl, principal_acl) {
                continue;
            }
            let candidate = SemanticCandidate { id, score };
            if best.len() < limit {
                best.push(Reverse(candidate));
            } else if best.peek().is_some_and(|current| candidate > current.0) {
                best.pop();
                best.push(Reverse(candidate));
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
        let sql = format!(
            "SELECT c.id,d.source,d.source_id,d.title,d.uri,c.content,d.acl_json,
                    c.embedding_blob,c.embedding_json,d.updated_at,c.strategy,
                    c.parent_key,c.previous_key,c.next_key,d.metadata_json
             FROM chunks c JOIN documents d ON d.id=c.document_id
             WHERE c.id IN ({placeholders})"
        );
        let connection = self.connection.lock().expect("store lock poisoned");
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(ids), row_to_chunk)?;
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
        let connection = self.connection.lock().expect("store lock poisoned");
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
        let connection = self.connection.lock().expect("store lock poisoned");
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
        let mut statement = connection.prepare(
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

impl Ord for SemanticCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| self.id.cmp(&other.id))
    }
}
