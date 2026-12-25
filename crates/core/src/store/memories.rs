use super::*;

impl Store {
    /// Persist an explicit agent memory in the canonical SQLite store.
    ///
    /// Memory writes are idempotent when a caller supplies `dedupe_key`; this
    /// lets an agent retry a tool call without accumulating duplicate facts.
    /// Superseding is transactional so the previous memory cannot remain
    /// active after its replacement is committed.
    pub fn remember(&self, input: &MemoryInput) -> Result<MemoryRecord> {
        self.remember_scoped(input, &["*".into()], true)
    }

    /// Persist a memory while enforcing the caller's ACL inside the same
    /// transaction as dedupe and supersession.  The pre-existing record must
    /// be visible before a scoped agent can replace it or supersede it; doing
    /// this in the store avoids a check-then-write race in HTTP and MCP.
    pub fn remember_scoped(
        &self,
        input: &MemoryInput,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<MemoryRecord> {
        let axes = memory::MemoryAxes::from_legacy_kind(&input.kind)?;
        self.remember_scoped_with_axes(input, principal_acl, owner, axes)
    }

    /// Persist memory with independently selectable content, retention, and
    /// scope axes. The legacy `kind` field remains a compatibility projection
    /// (`working` for working retention, otherwise the content type).
    pub fn remember_scoped_with_axes(
        &self,
        input: &MemoryInput,
        principal_acl: &[String],
        owner: bool,
        axes: memory::MemoryAxes,
    ) -> Result<MemoryRecord> {
        anyhow::ensure!(
            axes.scope != memory::MemoryScope::OwnerGlobal || owner,
            "owner-global memory scope requires owner authorization"
        );
        anyhow::ensure!(
            matches!(
                axes.scope,
                memory::MemoryScope::Workspace | memory::MemoryScope::OwnerGlobal
            ),
            "session and principal memory scopes require an identity binding and are not yet supported"
        );
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let id = self.remember_in_transaction(&transaction, input, principal_acl, owner, axes)?;
        transaction.commit()?;
        self.memory(&id)?
            .ok_or_else(|| anyhow::anyhow!("memory disappeared after commit"))
    }

    /// Apply the canonical remember invariants inside a caller-owned
    /// transaction. Consolidation uses this helper to update the candidate,
    /// memory, FTS index, revision, and lifecycle job atomically.
    pub(super) fn remember_in_transaction(
        &self,
        transaction: &Transaction<'_>,
        input: &MemoryInput,
        principal_acl: &[String],
        owner: bool,
        axes: memory::MemoryAxes,
    ) -> Result<String> {
        let (_kind, acl, provenance_json, valid_until) = memory::validate_input(input)?;
        let now = memory::now();
        let max_active = self.memory_max_active.load(AtomicOrdering::Acquire);
        let existing: Option<ExistingMemory> = if let Some(key) = input.dedupe_key.as_deref() {
            transaction
                .query_row(
                    "SELECT id,kind,content_type,retention_tier,scope,project,title,content,
                            source,source_id,status,acl_json,confidence,importance,
                            provenance_json,valid_until,supersedes_id
                     FROM memories WHERE project=?1 AND dedupe_key=?2",
                    params![input.project, key],
                    |row| {
                        let acl_json: String = row.get(11)?;
                        let acl = serde_json::from_str(&acl_json).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                11,
                                Type::Text,
                                Box::new(error),
                            )
                        })?;
                        Ok(ExistingMemory {
                            id: row.get(0)?,
                            kind: row.get(1)?,
                            content_type: row.get(2)?,
                            retention_tier: row.get(3)?,
                            scope: row.get(4)?,
                            project: row.get(5)?,
                            title: row.get(6)?,
                            content: row.get(7)?,
                            source: row.get(8)?,
                            source_id: row.get(9)?,
                            status: row.get(10)?,
                            acl,
                            confidence: row.get(12)?,
                            importance: row.get(13)?,
                            provenance_json: row.get(14)?,
                            valid_until: row.get(15)?,
                            supersedes_id: row.get(16)?,
                        })
                    },
                )
                .optional()?
        } else {
            None
        };
        if let Some(existing) = &existing {
            anyhow::ensure!(
                existing.scope != "owner-global" || owner,
                "owner-global memory scope requires owner authorization"
            );
            anyhow::ensure!(
                owner || acl_allows(&existing.acl, principal_acl),
                "memory dedupe key is outside principal visibility"
            );
            anyhow::ensure!(
                existing.project == input.project,
                "memory dedupe key must stay within its project"
            );
            anyhow::ensure!(
                existing.status == "active",
                "memory dedupe key belongs to a retired memory; choose a new key"
            );
        }
        let id = existing
            .as_ref()
            .map(|memory| memory.id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let source_id = if input.source_id.trim().is_empty() {
            id.clone()
        } else {
            input.source_id.clone()
        };
        // A retry with the same dedupe key and identical normalized payload is
        // a true no-op. Avoiding a write keeps memory_revision stable, which in
        // turn preserves answer-cache hits for idempotent agent retries.
        if let Some(existing) = &existing
            && existing.status == "active"
            && existing.kind == axes.legacy_kind()
            && existing.content_type == axes.content_type.as_str()
            && existing.retention_tier == axes.retention_tier.as_str()
            && existing.scope == axes.scope.as_str()
            && existing.project == input.project
            && existing.title == input.title
            && existing.content == input.content
            && existing.source == input.source
            && existing.source_id == source_id
            && existing.confidence == f64::from(input.confidence)
            && existing.importance == f64::from(input.importance)
            && existing.acl == acl
            && existing.provenance_json == provenance_json
            && existing.valid_until == valid_until
            && existing.supersedes_id == input.supersedes_id
        {
            return Ok(existing.id.clone());
        }
        let at_limit = active_memories_at_least(transaction, &now, max_active)?;
        let replaces_active = existing.as_ref().is_some_and(|memory| {
            memory.status == "active"
                && memory::valid_until_is_active(memory.valid_until.as_deref(), &now)
        });
        let supersession_target: Option<(String, String, Vec<String>, Option<String>)> =
            if let Some(previous_id) = input.supersedes_id.as_deref() {
                transaction
                    .query_row(
                        "SELECT project,scope,acl_json,valid_until FROM memories
                         WHERE id=?1 AND status='active'",
                        [previous_id],
                        |row| {
                            let acl_json: String = row.get(2)?;
                            let acl = serde_json::from_str(&acl_json).map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    2,
                                    Type::Text,
                                    Box::new(error),
                                )
                            })?;
                            Ok((row.get(0)?, row.get(1)?, acl, row.get(3)?))
                        },
                    )
                    .optional()?
            } else {
                None
            };
        if let Some((previous_project, previous_scope, previous_acl, _)) = &supersession_target {
            anyhow::ensure!(
                previous_scope != "owner-global" || owner,
                "owner-global memory scope requires owner authorization"
            );
            anyhow::ensure!(
                owner || acl_allows(previous_acl, principal_acl),
                "memory supersession target is outside principal visibility"
            );
            anyhow::ensure!(
                previous_project == &input.project,
                "memory supersession target must stay within its project"
            );
        }
        if let Some(previous_id) = input.supersedes_id.as_deref() {
            anyhow::ensure!(previous_id != id, "memory cannot supersede itself");
        }
        let supersedes_active =
            supersession_target
                .as_ref()
                .is_some_and(|(_, _, _, valid_until)| {
                    memory::valid_until_is_active(valid_until.as_deref(), &now)
                });
        anyhow::ensure!(
            replaces_active || supersedes_active || !at_limit,
            "active memory limit reached ({max_active}); retract or supersede an existing memory before adding another"
        );
        if let Some(previous_id) = input.supersedes_id.as_deref() {
            let changed = transaction.execute(
                "UPDATE memories SET status='superseded',valid_until=?2,updated_at=?2
                 WHERE id=?1 AND status='active'",
                params![previous_id, now],
            )?;
            anyhow::ensure!(
                changed == 1,
                "supersedes_id does not identify an active memory"
            );
            // Paired devices retire the old fact only if its own row travels.
            crate::sync_engine::journal_in_transaction(transaction, "memory", previous_id)?;
        }
        transaction.execute(
            "INSERT INTO memories(
               id,kind,content_type,retention_tier,scope,project,title,content,source,source_id,dedupe_key,
               confidence,importance,status,acl_json,provenance_json,
               observed_at,valid_from,valid_until,supersedes_id,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'active',?14,?15,?16,?16,?17,?18,?16,?16)
             ON CONFLICT(id) DO UPDATE SET
               kind=excluded.kind,content_type=excluded.content_type,
               retention_tier=excluded.retention_tier,scope=excluded.scope,
               project=excluded.project,title=excluded.title,content=excluded.content,
               source=excluded.source,source_id=excluded.source_id,dedupe_key=excluded.dedupe_key,
               confidence=excluded.confidence,importance=excluded.importance,status='active',
               acl_json=excluded.acl_json,
               provenance_json=excluded.provenance_json,observed_at=excluded.observed_at,
               valid_from=excluded.valid_from,valid_until=excluded.valid_until,
               supersedes_id=excluded.supersedes_id,updated_at=excluded.updated_at",
            params![
                id,
                axes.legacy_kind(),
                axes.content_type.as_str(),
                axes.retention_tier.as_str(),
                axes.scope.as_str(),
                input.project,
                input.title,
                input.content,
                input.source,
                source_id,
                input.dedupe_key,
                f64::from(input.confidence),
                f64::from(input.importance),
                serde_json::to_string(&acl)?,
                provenance_json,
                now,
                valid_until,
                input.supersedes_id,
            ],
        )?;
        index_memory_fts(transaction, &id, &input.title, &input.content)?;
        crate::sync_engine::journal_in_transaction(transaction, "memory", &id)?;
        bump_memory_revision(transaction)?;
        Ok(id)
    }

    /// Recall active memories using bounded SQLite FTS and an explicit ACL.
    /// Content is never returned for retracted or superseded memories.
    pub fn recall_memories(
        &self,
        query: &str,
        project: Option<&str>,
        kind: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<MemorySearchResult>> {
        self.recall_memories_with_axes_authorized(
            query,
            project,
            kind,
            None,
            None,
            None,
            limit,
            principal_acl,
            false,
        )
    }

    pub fn recall_memories_as_owner(
        &self,
        query: &str,
        project: Option<&str>,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemorySearchResult>> {
        self.recall_memories_with_axes_authorized(
            query,
            project,
            kind,
            None,
            None,
            None,
            limit,
            &["*".into()],
            true,
        )
    }

    /// Recall memories with independent compatibility-kind, content-type,
    /// retention-tier, and scope filters.
    #[allow(clippy::too_many_arguments)]
    pub fn recall_memories_with_axes(
        &self,
        query: &str,
        project: Option<&str>,
        kind: Option<&str>,
        content_type: Option<&str>,
        retention_tier: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<MemorySearchResult>> {
        self.recall_memories_with_axes_authorized(
            query,
            project,
            kind,
            content_type,
            retention_tier,
            scope,
            limit,
            principal_acl,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recall_memories_with_axes_as_owner(
        &self,
        query: &str,
        project: Option<&str>,
        kind: Option<&str>,
        content_type: Option<&str>,
        retention_tier: Option<&str>,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemorySearchResult>> {
        self.recall_memories_with_axes_authorized(
            query,
            project,
            kind,
            content_type,
            retention_tier,
            scope,
            limit,
            &["*".into()],
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn recall_memories_with_axes_authorized(
        &self,
        query: &str,
        project: Option<&str>,
        kind: Option<&str>,
        content_type: Option<&str>,
        retention_tier: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<Vec<MemorySearchResult>> {
        let match_query = memory::fts_query(query)?;
        let fallback_query = memory::fts_query_or(query)?;
        let query_terms = memory::term_tokens(query)?;
        let result_limit = limit.clamp(1, memory::MAX_MEMORY_RECALL_LIMIT);
        let normalized_kind = kind
            .map(memory::MemoryKind::parse)
            .transpose()?
            .map(|kind| kind.as_str().to_string());
        let normalized_content_type = content_type
            .map(memory::MemoryContentType::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        let normalized_retention_tier = retention_tier
            .map(memory::MemoryRetentionTier::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        let normalized_scope = scope
            .map(memory::MemoryScope::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        if normalized_scope.as_deref() == Some("owner-global") && !owner {
            bail!("owner-global memory scope requires owner authorization");
        }
        let reader = self.reader();
        // Ranking pages and the rows they resolve read one snapshot.
        let connection = reader.unchecked_transaction()?;
        let candidate_limit = i64::try_from(result_limit * 4).unwrap_or(i64::MAX);
        let now = memory::now();
        let principal_acl_json = serde_json::to_string(principal_acl)?;
        let mut results = Vec::new();
        let mut seen = HashSet::new();
        for (index, query_variant) in [match_query, fallback_query].into_iter().enumerate() {
            if index > 0 && results.len() >= result_limit {
                break;
            }
            // Rank the FTS matches alone and resolve memories in rank order.
            // Filtering and loading every match before `ORDER BY bm25` read
            // the full row (content, provenance) of each match only to keep
            // the first few: 9.7 ms at 20k memories.
            //
            // The first read of the ranking is bounded: with a LIMIT, SQLite
            // keeps only the best rows of the bm25 sort instead of sorting
            // every match (a common term matches most memories; 20k
            // memories, 3-term OR: 13 -> 9 ms). When filtered rows or a tie
            // at the cut need more, the rest is read in one unbounded pass;
            // fixed-size pages would rescore every match per page.
            let mut ranked = connection.prepare_cached(
                "SELECT rowid,bm25(memories_fts) FROM memories_fts
                 WHERE memories_fts MATCH ?1 ORDER BY 2,1 LIMIT ?2 OFFSET ?3",
            )?;
            // The previous query's filters, applied to one ranked row; ?10
            // carries its bm25 score into column 22.
            let mut resolve = connection.prepare_cached(
                "SELECT m.id,m.kind,m.content_type,m.retention_tier,m.scope,m.project,m.title,
                        m.content,m.source,m.source_id,m.dedupe_key,m.confidence,m.importance,
                        m.status,m.acl_json,m.provenance_json,m.observed_at,m.valid_from,
                        m.valid_until,m.supersedes_id,m.created_at,m.updated_at,?10
                 FROM memories_fts
                 JOIN memories m ON m.id=memories_fts.memory_id
                 WHERE memories_fts.rowid=?1 AND m.status='active'
                   AND (?2 IS NULL OR m.project=?2)
                   AND (?3 IS NULL OR m.kind=?3)
                   AND (?4 IS NULL OR m.content_type=?4)
                   AND (?5 IS NULL OR m.retention_tier=?5)
                   AND (?6 IS NULL OR m.scope=?6)
                   AND (?7 OR m.scope<>'owner-global')
                   AND (m.valid_from<=?8 OR m.valid_from<=m.observed_at)
                   AND (m.valid_until IS NULL OR julianday(m.valid_until)>julianday(?8))
                   AND json_valid(m.acl_json)
                   AND json_type(m.acl_json)='array'
                   AND NOT EXISTS (
                     SELECT 1 FROM json_each(m.acl_json) AS memory_acl
                     WHERE memory_acl.type<>'text'
                   )
                   AND (
                     json_array_length(m.acl_json)=0
                     OR EXISTS (
                       SELECT 1 FROM json_each(?9) AS principal_acl
                       WHERE principal_acl.type='text'
                         AND (
                           principal_acl.value='*'
                           OR EXISTS (
                             SELECT 1 FROM json_each(m.acl_json) AS memory_acl
                             WHERE memory_acl.type='text'
                               AND memory_acl.value=principal_acl.value
                           )
                         )
                     )
                   )",
            )?;
            let take = usize::try_from(candidate_limit).unwrap_or(usize::MAX);
            let first_page = candidate_limit.saturating_mul(4).max(64);
            let mut candidates = Vec::<MemorySearchResult>::new();
            let (mut page, mut offset) = (first_page, 0_i64);
            'pages: loop {
                let mut ranked_rows = ranked.query(params![&query_variant, page, offset])?;
                let mut page_rows = 0_i64;
                while let Some(ranked_row) = ranked_rows.next()? {
                    page_rows += 1;
                    let rowid: i64 = ranked_row.get(0)?;
                    let score: f64 = ranked_row.get(1)?;
                    // Past the limit, keep only rows tied with the last one taken:
                    // their order depends on the tie-breakers sorted below.
                    if candidates.len() >= take
                        && candidates
                            .last()
                            .is_some_and(|last| last.lexical_score.total_cmp(&score).is_ne())
                    {
                        break 'pages;
                    }
                    if let Some(memory) = resolve
                        .query_row(
                            params![
                                rowid,
                                project,
                                normalized_kind.as_deref(),
                                normalized_content_type.as_deref(),
                                normalized_retention_tier.as_deref(),
                                normalized_scope.as_deref(),
                                owner,
                                now,
                                principal_acl_json,
                                score
                            ],
                            memory_from_row,
                        )
                        .optional()?
                    {
                        candidates.push(memory);
                    }
                }
                if page < 0 || page_rows < page {
                    break;
                }
                (page, offset) = (-1, first_page);
            }
            // The previous ORDER BY, applied to the bm25 prefix.
            candidates.sort_by(|left, right| {
                left.lexical_score
                    .total_cmp(&right.lexical_score)
                    .then_with(|| right.memory.importance.total_cmp(&left.memory.importance))
                    .then_with(|| right.memory.confidence.total_cmp(&left.memory.confidence))
                    .then_with(|| right.memory.updated_at.cmp(&left.memory.updated_at))
            });
            candidates.truncate(take);
            let rows = candidates.into_iter().map(Ok::<_, rusqlite::Error>);
            for row in rows {
                let mut memory = row?;
                if acl_allows(&memory.memory.acl, principal_acl)
                    && seen.insert(memory.memory.id.clone())
                {
                    memory.relevance_score =
                        memory_relevance_score(&memory, index == 0, &query_terms, &now);
                    results.push(memory);
                    if results.len() >= usize::try_from(candidate_limit).unwrap_or(usize::MAX) {
                        break;
                    }
                }
            }
        }
        results.sort_by(|left, right| {
            right
                .relevance_score
                .partial_cmp(&left.relevance_score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| right.memory.updated_at.cmp(&left.memory.updated_at))
                .then_with(|| left.memory.id.cmp(&right.memory.id))
        });
        results.truncate(result_limit);
        Ok(results)
    }

    pub fn memory(&self, id: &str) -> Result<Option<MemoryRecord>> {
        let connection = self.reader();
        connection
            .query_row(
                "SELECT id,kind,content_type,retention_tier,scope,project,title,content,
                        source,source_id,dedupe_key,confidence,importance,status,acl_json,
                        provenance_json,observed_at,valid_from,valid_until,supersedes_id,
                        created_at,updated_at
                 FROM memories WHERE id=?1",
                [id],
                memory_record_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Authoritative lookup of the memory a `(project, dedupe_key)` write
    /// produced, used to reconcile an ambiguous proposal write.
    pub fn memory_by_dedupe_key(
        &self,
        project: &str,
        dedupe_key: &str,
    ) -> Result<Option<MemoryRecord>> {
        let connection = self.reader();
        connection
            .query_row(
                "SELECT id,kind,content_type,retention_tier,scope,project,title,content,
                        source,source_id,dedupe_key,confidence,importance,status,acl_json,
                        provenance_json,observed_at,valid_from,valid_until,supersedes_id,
                        created_at,updated_at
                 FROM memories WHERE project=?1 AND dedupe_key=?2",
                params![project, dedupe_key],
                memory_record_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Redact memory content while retaining a tombstone for auditability.
    /// A replaced memory can be forgotten too, and the text also goes from the
    /// candidate it was approved from and from versions kept for sync review.
    pub fn forget_memory(&self, id: &str) -> Result<bool> {
        self.forget_memory_scoped(id, &["*".into()], true)
    }

    /// Redact a memory only when the caller can still see it.  The ACL check
    /// and tombstone update share one write transaction so a concurrent
    /// replacement cannot turn a previously authorized read into an
    /// unauthorized mutation.
    pub fn forget_memory_scoped(
        &self,
        id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<bool> {
        let now = memory::now();
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let access: Option<(String, String)> = transaction
            .query_row(
                "SELECT scope,acl_json FROM memories
                 WHERE id=?1 AND status IN ('active','superseded')",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((scope, acl_json)) = access else {
            transaction.commit()?;
            return Ok(false);
        };
        anyhow::ensure!(
            scope != "owner-global" || owner,
            "owner-global memory scope requires owner authorization"
        );
        let acl: Vec<String> = serde_json::from_str(&acl_json)?;
        anyhow::ensure!(
            owner || acl_allows(&acl, principal_acl),
            "memory ACL denied"
        );
        let changed = transaction.execute(
            "UPDATE memories SET status='retracted',content='',provenance_json='{}',
             valid_until=COALESCE(valid_until,?2),updated_at=?2
             WHERE id=?1 AND status IN ('active','superseded')",
            params![id, now],
        )?;
        if changed == 1 {
            delete_memory_fts(&transaction, id)?;
            redact_memory_candidates(&transaction, id)?;
            redact_memory_conflicts(&transaction, id)?;
            purge_memory_fts_words(&transaction)?;
            crate::sync_engine::journal_in_transaction(&transaction, "memory", id)?;
            bump_memory_revision(&transaction)?;
        }
        transaction.commit()?;
        Ok(changed == 1)
    }

    pub fn memory_stats(&self) -> Result<MemoryStats> {
        let connection = lock_recovering(&self.memory_stats_connection, "store memory stats");
        let now = memory::now();
        let (active, expired, retracted, superseded): (i64, i64, i64, i64) = connection.query_row(
            "SELECT
                   COALESCE(SUM(CASE WHEN status='active'
                     AND (valid_until IS NULL OR julianday(valid_until)>julianday(?1)) THEN 1 ELSE 0 END),0),
                   COALESCE(SUM(CASE WHEN status='active'
                     AND valid_until IS NOT NULL AND julianday(valid_until)<=julianday(?1) THEN 1 ELSE 0 END),0),
                   COALESCE(SUM(CASE WHEN status='retracted' THEN 1 ELSE 0 END),0),
                   COALESCE(SUM(CASE WHEN status='superseded' THEN 1 ELSE 0 END),0)
                 FROM memories",
            [now.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let mut stats = MemoryStats {
            active,
            expired,
            retracted,
            superseded,
            total: 0,
        };
        stats.total = stats.active + stats.expired + stats.retracted + stats.superseded;
        Ok(stats)
    }

    /// Answer-cache safety guard for wall-clock memory expiry. Responses that
    /// can include a currently visible, time-bounded memory must not survive
    /// past `valid_until`, which does not itself perform a database write.
    pub fn has_visible_future_memory_expiry(
        &self,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<bool> {
        let connection = self.reader();
        let now = memory::now();
        let principal_acl_json = serde_json::to_string(principal_acl)?;
        connection
            .query_row(
                "SELECT EXISTS(
                   SELECT 1 FROM memories
                   WHERE status='active'
                     AND valid_until IS NOT NULL
                     AND julianday(valid_until)>julianday(?1)
                     AND (?2 OR scope<>'owner-global')
                     AND (?2 OR (json_valid(acl_json) AND (
                       json_array_length(acl_json)=0 OR EXISTS(
                         SELECT 1 FROM json_each(?3) principal_acl
                         WHERE principal_acl.value='*' OR EXISTS(
                           SELECT 1 FROM json_each(acl_json) memory_acl
                           WHERE memory_acl.value=principal_acl.value)))))
                 )",
                params![now, owner, principal_acl_json],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Return lifecycle counts visible to a scoped principal.  Status metrics
    /// must not reveal the existence of another workspace's memories even
    /// though they contain no record content.
    pub fn memory_stats_scoped(&self, principal_acl: &[String]) -> Result<MemoryStats> {
        let connection = lock_recovering(&self.memory_stats_connection, "store memory stats");
        let now = memory::now();
        // Group the lifecycle counts by distinct ACL and decide each ACL
        // once in Rust, like every other ACL check. Evaluating the ACL with
        // nested `json_each` scans for every memory took 16 ms at 20k
        // memories. An ACL that does not parse as a string array stays
        // hidden, as it did in SQL.
        let mut statement = connection.prepare_cached(
            "SELECT acl_json,
                    COALESCE(SUM(CASE WHEN status='active'
                      AND (valid_until IS NULL OR julianday(valid_until)>julianday(?1)) THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN status='active'
                      AND valid_until IS NOT NULL AND julianday(valid_until)<=julianday(?1) THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN status='retracted' THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN status='superseded' THEN 1 ELSE 0 END),0)
             FROM memories
             WHERE scope<>'owner-global'
             GROUP BY acl_json",
        )?;
        let mut rows = statement.query([now.as_str()])?;
        let (mut active, mut expired, mut retracted, mut superseded) = (0_i64, 0_i64, 0_i64, 0_i64);
        while let Some(row) = rows.next()? {
            let visible = row
                .get_ref(0)?
                .as_str()
                .ok()
                .and_then(|acl_json| serde_json::from_str::<Vec<String>>(acl_json).ok())
                .is_some_and(|acl| acl_allows(&acl, principal_acl));
            if visible {
                active += row.get::<_, i64>(1)?;
                expired += row.get::<_, i64>(2)?;
                retracted += row.get::<_, i64>(3)?;
                superseded += row.get::<_, i64>(4)?;
            }
        }
        Ok(MemoryStats {
            active,
            expired,
            retracted,
            superseded,
            total: active + expired + retracted + superseded,
        })
    }

    /// Export bounded memory records visible to the supplied ACL.  Tombstones
    /// are retained with their redacted content so a restore can preserve
    /// deletion history without exposing an out-of-scope record.
    pub fn export_memories(
        &self,
        project: Option<&str>,
        kind: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<MemoryRecord>> {
        self.export_memories_with_axes_authorized(
            project,
            kind,
            None,
            None,
            None,
            limit,
            principal_acl,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn export_memories_with_axes(
        &self,
        project: Option<&str>,
        kind: Option<&str>,
        content_type: Option<&str>,
        retention_tier: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_acl: &[String],
    ) -> Result<Vec<MemoryRecord>> {
        self.export_memories_with_axes_authorized(
            project,
            kind,
            content_type,
            retention_tier,
            scope,
            limit,
            principal_acl,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn export_memories_with_axes_as_owner(
        &self,
        project: Option<&str>,
        kind: Option<&str>,
        content_type: Option<&str>,
        retention_tier: Option<&str>,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        self.export_memories_with_axes_authorized(
            project,
            kind,
            content_type,
            retention_tier,
            scope,
            limit,
            &["*".into()],
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn export_memories_with_axes_authorized(
        &self,
        project: Option<&str>,
        kind: Option<&str>,
        content_type: Option<&str>,
        retention_tier: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<Vec<MemoryRecord>> {
        let normalized_kind = kind
            .map(memory::MemoryKind::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        let normalized_content_type = content_type
            .map(memory::MemoryContentType::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        let normalized_retention_tier = retention_tier
            .map(memory::MemoryRetentionTier::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        let normalized_scope = scope
            .map(memory::MemoryScope::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        if normalized_scope.as_deref() == Some("owner-global") && !owner {
            bail!("owner-global memory scope requires owner authorization");
        }
        let limit = limit.clamp(1, memory::MAX_MEMORY_EXPORT_LIMIT);
        let connection = self.reader();
        let principal_acl_json = serde_json::to_string(principal_acl)?;
        let mut statement = connection.prepare_cached(
            "SELECT id,kind,content_type,retention_tier,scope,project,title,content,
                    source,source_id,dedupe_key,confidence,importance,status,acl_json,
                    provenance_json,observed_at,valid_from,valid_until,supersedes_id,
                    created_at,updated_at
             FROM memories
               WHERE (?1 IS NULL OR project=?1)
               AND (?2 IS NULL OR kind=?2)
               AND (?3 IS NULL OR content_type=?3)
               AND (?4 IS NULL OR retention_tier=?4)
               AND (?5 IS NULL OR scope=?5)
               AND (?6 OR scope<>'owner-global')
               AND json_valid(acl_json)
               AND json_type(acl_json)='array'
               AND NOT EXISTS (
                 SELECT 1 FROM json_each(acl_json) AS memory_acl
                 WHERE memory_acl.type<>'text'
               )
                   AND (
                 json_array_length(acl_json)=0
                 OR EXISTS (
                       SELECT 1 FROM json_each(?7) AS principal_acl
                   WHERE principal_acl.type='text'
                     AND (
                       principal_acl.value='*'
                       OR EXISTS (
                         SELECT 1 FROM json_each(acl_json) AS memory_acl
                         WHERE memory_acl.type='text'
                           AND memory_acl.value=principal_acl.value
                       )
                     )
                 )
               )
             ORDER BY updated_at DESC,id DESC
             LIMIT ?8",
        )?;
        let rows = statement.query_map(
            params![
                project,
                normalized_kind,
                normalized_content_type,
                normalized_retention_tier,
                normalized_scope,
                owner,
                principal_acl_json,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            memory_record_from_row,
        )?;
        let mut records = Vec::new();
        for row in rows {
            let record = row?;
            if acl_allows(&record.acl, principal_acl) {
                records.push(record);
                if records.len() >= limit {
                    break;
                }
            }
        }
        Ok(records)
    }
}

fn memory_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemorySearchResult> {
    Ok(MemorySearchResult {
        memory: memory_record_from_row(row)?,
        lexical_score: row.get(22)?,
        relevance_score: 0.0,
    })
}

/// Rank explicit memories without a second provider call. FTS5 remains the
/// candidate generator; this bounded score prevents a highly-important but
/// weak one-term match from displacing a precise, fresh memory. Exact
/// all-term matches receive a small mode bonus over the natural-language OR
/// fallback, while confidence and importance remain visible tie-breakers.
fn memory_relevance_score(
    result: &MemorySearchResult,
    exact_match: bool,
    query_terms: &[String],
    now: &str,
) -> f64 {
    let haystack = format!("{} {}", result.memory.title, result.memory.content).to_lowercase();
    let matched = query_terms
        .iter()
        .filter(|term| {
            let term = term.to_lowercase();
            memory_contains_prefix_token(&haystack, &term)
                || memory_contains_prefix_token(&haystack, &memory::joined_term(&term))
        })
        .count();
    let coverage = if query_terms.is_empty() {
        0.0
    } else {
        matched as f64 / query_terms.len() as f64
    };
    // SQLite's bm25 score is lower-is-better and normally negative for a
    // match. Clamp malformed/legacy values so the public score stays [0, 1].
    let lexical = (-result.lexical_score).max(0.0);
    let lexical = (lexical / (1.0 + lexical)).clamp(0.0, 1.0);
    let salience = (0.6 * f64::from(result.memory.importance)
        + 0.4 * f64::from(result.memory.confidence))
    .clamp(0.0, 1.0);
    let freshness = memory_freshness_score(&result.memory.updated_at, now);
    let mode_bonus = if exact_match { 1.0 } else { 0.8 };
    ((0.55 * coverage) + (0.25 * lexical) + (0.12 * salience) + (0.08 * freshness)) * mode_bonus
}

/// Whether `haystack` holds the words of `term` in a row, the last one as a
/// prefix: the FTS5 phrase-prefix match the recall query uses.
pub(super) fn memory_contains_prefix_token(haystack: &str, term: &str) -> bool {
    fn words(value: &str) -> Vec<&str> {
        value
            .split(|character: char| !character.is_alphanumeric() && character != '_')
            .filter(|token| !token.is_empty())
            .collect()
    }
    let term = words(term);
    let Some((last, leading)) = term.split_last() else {
        return false;
    };
    words(haystack).windows(term.len()).any(|window| {
        window[..leading.len()] == *leading && window[leading.len()].starts_with(last)
    })
}

fn memory_freshness_score(updated_at: &str, now: &str) -> f64 {
    let Ok(updated_at) = DateTime::parse_from_rfc3339(updated_at) else {
        return 0.0;
    };
    let Ok(now) = DateTime::parse_from_rfc3339(now) else {
        return 0.0;
    };
    let age_days = (now.with_timezone(&Utc) - updated_at.with_timezone(&Utc))
        .num_seconds()
        .max(0) as f64
        / 86_400.0;
    (1.0 + age_days / 30.0).recip()
}

fn memory_record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let acl_json: String = row.get(14)?;
    let provenance_json: String = row.get(15)?;
    Ok(MemoryRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        content_type: row.get(2)?,
        retention_tier: row.get(3)?,
        scope: row.get(4)?,
        project: row.get(5)?,
        title: row.get(6)?,
        content: row.get(7)?,
        source: row.get(8)?,
        source_id: row.get(9)?,
        dedupe_key: row.get(10)?,
        confidence: row.get(11)?,
        importance: row.get(12)?,
        status: row.get(13)?,
        acl: serde_json::from_str(&acl_json).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(14, Type::Text, Box::new(error))
        })?,
        provenance: serde_json::from_str(&provenance_json).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(15, Type::Text, Box::new(error))
        })?,
        observed_at: row.get(16)?,
        valid_from: row.get(17)?,
        valid_until: row.get(18)?,
        supersedes_id: row.get(19)?,
        created_at: row.get(20)?,
        updated_at: row.get(21)?,
    })
}

/// Whether at least `ceiling` memories are active (status `active` and not
/// past `valid_until`) at `now`.
///
/// Every remember and consolidation checks the active-memory ceiling. An
/// exact count evaluates `julianday(valid_until)` on every active row, so
/// each write cost O(active memories): 4.9 ms per remember at 20k memories.
/// The status index alone bounds the count from above, and only a store
/// within reach of the ceiling pays for the exact count, which stops at the
/// ceiling.
pub(super) fn active_memories_at_least(
    connection: &Connection,
    now: &str,
    ceiling: usize,
) -> Result<bool> {
    let ceiling = i64::try_from(ceiling).unwrap_or(i64::MAX);
    let status_active: i64 = connection
        .prepare_cached("SELECT COUNT(*) FROM memories WHERE status='active'")?
        .query_row([], |row| row.get(0))?;
    if status_active < ceiling {
        return Ok(false);
    }
    let active: i64 = connection
        .prepare_cached(
            "SELECT COUNT(*) FROM (
               SELECT 1 FROM memories
               WHERE status='active'
                 AND (valid_until IS NULL OR julianday(valid_until)>julianday(?1))
               LIMIT ?2)",
        )?
        .query_row(params![now, ceiling], |row| row.get(0))?;
    Ok(active >= ceiling)
}

/// Drop the text of the candidates a forgotten memory was approved from. The
/// review decisions stay on record.
pub(crate) fn redact_memory_candidates(connection: &Connection, memory_id: &str) -> Result<()> {
    connection.execute(
        "UPDATE memory_candidates SET content='',provenance_json='{}',updated_at=?2
         WHERE status='accepted' AND content<>'' AND id IN (
           SELECT candidate_id FROM memory_consolidation_jobs WHERE memory_id=?1)",
        params![memory_id, memory::now()],
    )?;
    Ok(())
}

/// Drop the versions of a forgotten memory that sync kept for review, and
/// close those reviews: either answer would bring the text back or do nothing.
pub(crate) fn redact_memory_conflicts(connection: &Connection, memory_id: &str) -> Result<()> {
    connection.execute(
        "UPDATE sync_conflicts
         SET payload_json='null',local_payload_json=NULL,resolved_at=COALESCE(resolved_at,?2)
         WHERE object_kind='memory' AND object_id=?1",
        params![memory_id, memory::now()],
    )?;
    Ok(())
}

/// Remove one memory's FTS row. `memories_fts` rows are stored under their
/// memory's rowid, so this is a rowid lookup rather than a scan of the
/// UNINDEXED `memory_id` column. `memories` keeps a primary-key index, so its
/// implicit rowid survives VACUUM and upserts (`ON CONFLICT DO UPDATE`).
pub(crate) fn delete_memory_fts(connection: &Connection, memory_id: &str) -> Result<()> {
    connection
        .prepare_cached(
            "DELETE FROM memories_fts WHERE rowid=(SELECT rowid FROM memories WHERE id=?1) AND memory_id=?1",
        )?
        .execute([memory_id])?;
    Ok(())
}

/// Rewrite the memory search index without what was deleted from it. FTS5
/// only marks a deleted row, so the words of a forgotten memory would stay in
/// the index until some later merge reaches them.
pub(crate) fn purge_memory_fts_words(connection: &Connection) -> Result<()> {
    connection.execute(
        "INSERT INTO memories_fts(memories_fts) VALUES('optimize')",
        [],
    )?;
    Ok(())
}

/// Write (or replace) one stored memory's FTS row under the memory's rowid.
pub(crate) fn index_memory_fts(
    connection: &Connection,
    memory_id: &str,
    title: &str,
    content: &str,
) -> Result<()> {
    connection
        .prepare_cached(
            "INSERT OR REPLACE INTO memories_fts(rowid,memory_id,title,content)
             SELECT rowid,id,?2,?3 FROM memories WHERE id=?1",
        )?
        .execute(params![memory_id, title, content])?;
    Ok(())
}
